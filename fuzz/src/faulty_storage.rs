//! Storage that fails, forgets and loses power under the code being fuzzed.
//!
//! This module defines the C library's `write`, `pwrite64`, `pread64`,
//! `fsync`, `fdatasync` and `ftruncate64` for the binary it is part of, so it
//! belongs to a fuzz target's own binary and not to the library, where every
//! target would link it. On a thread that watches, each call can fail once
//! or several times in a row, and each file is modelled as the bytes a
//! completed barrier stored plus the changes made since. A power loss leaves
//! the stored bytes and some of those changes, in any combination and torn at
//! sector boundaries.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_int, c_long, c_void};
use std::fs::File;
use std::io::Seek;
use std::mem::ManuallyDrop;
use std::os::fd::FromRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn __errno_location() -> *mut c_int;
}

#[cfg(target_arch = "x86_64")]
mod number {
    pub const WRITE: i64 = 1;
    pub const PREAD: i64 = 17;
    pub const PWRITE: i64 = 18;
    pub const FSYNC: i64 = 74;
    pub const FDATASYNC: i64 = 75;
    pub const FTRUNCATE: i64 = 77;
}
#[cfg(target_arch = "aarch64")]
mod number {
    pub const WRITE: i64 = 64;
    pub const PREAD: i64 = 67;
    pub const PWRITE: i64 = 68;
    pub const FSYNC: i64 = 82;
    pub const FDATASYNC: i64 = 83;
    pub const FTRUNCATE: i64 = 46;
}

const EIO: c_int = 5;
const ENOSPC: c_int = 28;

/// The calls that can fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Write,
    Read,
    Sync,
    Truncate,
}

/// What happens to a run of calls.
#[derive(Clone, Copy, Debug)]
struct Fault {
    call: Call,
    /// How many calls of the kind still succeed.
    after: u32,
    /// How many fail then.
    run: u32,
    /// Whether the first of them, a write, stores half its bytes and says so.
    short: bool,
}

/// A change of a file no completed barrier covers.
#[derive(Clone, Debug)]
pub enum Change {
    Write(usize, Vec<u8>),
    Truncate(usize),
}

impl Change {
    fn apply(&self, bytes: &mut Vec<u8>) {
        match self {
            Self::Write(at, new) => {
                if bytes.len() < at + new.len() {
                    bytes.resize(at + new.len(), 0);
                }
                bytes[*at..at + new.len()].copy_from_slice(new);
            }
            Self::Truncate(len) => bytes.resize(*len, 0),
        }
    }
}

/// One file as storage holds it.
#[derive(Default)]
struct Disk {
    stored: Vec<u8>,
    pending: Vec<Change>,
}

#[derive(Default)]
struct Machine {
    files: HashMap<u64, Disk>,
    fault: Option<Fault>,
    /// Calls that failed since [`arm`].
    failed: u32,
    /// A failed barrier also drops the cached pages, so the file reads as
    /// storage has it: what some file systems do.
    drops_cache: bool,
    /// Whether a barrier dropped pages whose bytes storage never had.
    dropped: bool,
    /// The process died: nothing it still does reaches the file.
    dead: bool,
}

thread_local! {
    static MACHINE: RefCell<Option<Machine>> = const { RefCell::new(None) };
}

fn machine<T>(run: impl FnOnce(&mut Machine) -> T) -> Option<T> {
    // A thread that is ending has no machine left.
    MACHINE
        .try_with(|machine| machine.borrow_mut().as_mut().map(run))
        .ok()
        .flatten()
}

/// Watches the thread until the guard is dropped.
pub struct Watch(());

pub fn watch(drops_cache: bool) -> Watch {
    MACHINE.set(Some(Machine {
        drops_cache,
        ..Machine::default()
    }));
    Watch(())
}

impl Drop for Watch {
    fn drop(&mut self) {
        MACHINE.set(None);
    }
}

/// Lets `after` calls of a kind succeed and `run` fail after them.
pub fn arm(call: Call, after: u32, run: u32, short: bool) {
    machine(|machine| {
        machine.fault = Some(Fault {
            call,
            after,
            run,
            short,
        });
        machine.failed = 0;
    });
}

/// Ends the faults, and returns how many calls failed.
pub fn disarm() -> u32 {
    machine(|machine| {
        machine.fault = None;
        std::mem::take(&mut machine.failed)
    })
    .unwrap_or(0)
}

/// Puts the fault aside, for calls it is not meant for.
pub fn suspend() -> Option<Suspended> {
    machine(|machine| machine.fault.take())
        .flatten()
        .map(Suspended)
}

pub struct Suspended(Fault);

pub fn resume(fault: Option<Suspended>) {
    machine(|machine| machine.fault = fault.map(|fault| fault.0));
}

pub fn is_armed() -> bool {
    machine(|machine| machine.fault.is_some()).unwrap_or(false)
}

/// Whether a failed barrier dropped cached pages since the last answer.
pub fn dropped_pages() -> bool {
    machine(|machine| std::mem::take(&mut machine.dropped)).unwrap_or(false)
}

/// Runs `op`, which ends the process's use of its files, with nothing it
/// writes reaching them.
pub fn die(op: impl FnOnce()) {
    machine(|machine| machine.dead = true);
    op();
    machine(|machine| {
        machine.dead = false;
        machine.failed = 0;
    });
}

/// How much of what no barrier covered a power loss keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    /// The changes up to one, in order, and the first bytes of that one.
    Ordered,
    /// Any of them, whole or torn at sectors, the file's length included.
    Scattered,
}

/// Cuts the power: the file at `path` is what storage held, with part of the
/// changes after it chosen by `seed`. Every handle on it must be gone.
pub fn cut_power(path: &Path, loss: Loss, seed: u8) {
    let inode = std::fs::metadata(path).expect("the file").ino();
    let Some((mut image, pending)) = machine(|machine| {
        let disk = machine.files.entry(inode).or_default();
        (disk.stored.clone(), std::mem::take(&mut disk.pending))
    }) else {
        return;
    };
    let mut random = Random(u64::from(seed) + 1);
    match loss {
        Loss::Ordered => {
            let kept = random.below(pending.len() + 1);
            for change in &pending[..kept] {
                change.apply(&mut image);
            }
            if let Some(Change::Write(at, new)) = pending.get(kept) {
                let torn = random.below(new.len() + 1);
                Change::Write(*at, new[..torn].to_vec()).apply(&mut image);
            }
        }
        Loss::Scattered => {
            let kept = [10, 50, 90][random.below(3)];
            for change in &pending {
                match change {
                    _ if random.below(100) < kept => change.apply(&mut image),
                    Change::Write(at, new) if random.below(2) == 0 => {
                        let sector = [512, 4096][random.below(2)];
                        let mut from = *at;
                        while from < at + new.len() {
                            let to = ((from / sector + 1) * sector).min(at + new.len());
                            if random.below(3) != 0 {
                                Change::Write(from, new[from - at..to - at].to_vec())
                                    .apply(&mut image);
                            }
                            from = to;
                        }
                    }
                    // The length reached storage and the bytes did not.
                    Change::Write(at, new) if random.below(2) == 0 => {
                        let end = image.len().max(at + new.len());
                        image.resize(end, 0);
                    }
                    _ => {}
                }
            }
        }
    }
    // The model's own writes, past the watched calls.
    let watched = MACHINE.take();
    std::fs::write(path, &image).expect("write the image");
    MACHINE.set(watched);
    machine(|machine| {
        machine.files.insert(
            inode,
            Disk {
                stored: image,
                pending: Vec::new(),
            },
        );
    });
}

/// SplitMix64.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((value ^ (value >> 31)) % end as u64) as usize
    }
}

/// The open file behind `fd`, without taking it over.
fn borrowed(fd: c_int) -> ManuallyDrop<File> {
    // SAFETY: the caller of the system call holds `fd` open, and the file is
    // never dropped here.
    ManuallyDrop::new(unsafe { File::from_raw_fd(fd) })
}

fn fail(error: c_int) {
    // SAFETY: the C library's per-thread errno, valid for writes.
    unsafe { *__errno_location() = error };
}

enum Verdict {
    Run,
    Short,
    Fail,
}

/// What a call of a kind does now.
fn judge(call: Call) -> Verdict {
    machine(|machine| {
        if machine.dead && call != Call::Read {
            machine.failed += 1;
            return Verdict::Fail;
        }
        let Some(fault) = &mut machine.fault else {
            return Verdict::Run;
        };
        if fault.call != call || fault.run == 0 {
            return Verdict::Run;
        }
        if fault.after > 0 {
            fault.after -= 1;
            return Verdict::Run;
        }
        machine.failed += 1;
        if std::mem::take(&mut fault.short) {
            return Verdict::Short;
        }
        fault.run -= 1;
        Verdict::Fail
    })
    .unwrap_or(Verdict::Run)
}

fn changed(fd: c_int, change: impl FnOnce() -> Change) {
    machine(|machine| {
        let inode = borrowed(fd).metadata().expect("metadata").ino();
        let disk = machine.files.entry(inode).or_default();
        disk.pending.push(change());
    });
}

/// Models a barrier: `stored` when it succeeds. One that fails leaves the
/// changes it was to cover clean, as Linux does: no later barrier stores
/// them, unless they are written again.
fn barrier(fd: c_int, stored: bool) {
    machine(|machine| {
        let file = borrowed(fd);
        let inode = file.metadata().expect("metadata").ino();
        let disk = machine.files.entry(inode).or_default();
        let pending = std::mem::take(&mut disk.pending);
        for change in &pending {
            // A length is metadata, which the journal keeps.
            if stored || matches!(change, Change::Truncate(_)) {
                change.apply(&mut disk.stored);
            }
        }
        if stored || !machine.drops_cache || machine.dead {
            return;
        }
        let len = file.metadata().expect("metadata").len() as usize;
        for change in &pending {
            let Change::Write(at, new) = change else {
                continue;
            };
            let end = (at + new.len()).min(len);
            if *at >= end {
                continue;
            }
            let mut old = vec![0; end - at];
            if let Some(held) = disk.stored.get(*at..) {
                let held = &held[..held.len().min(old.len())];
                old[..held.len()].copy_from_slice(held);
            }
            machine.dropped = true;
            // SAFETY: the system call on a live buffer of that length.
            let done = unsafe { syscall(number::PWRITE, fd, old.as_ptr(), old.len(), *at as i64) };
            assert_eq!(done as usize, old.len(), "drop the cached pages");
        }
    });
}

/// Runs a write of `len` bytes at `at`, which `call` makes.
///
/// # Safety
///
/// `bytes` is readable for `len` bytes.
unsafe fn writes(
    fd: c_int,
    bytes: *const c_void,
    len: usize,
    at: impl FnOnce() -> Option<u64>,
    call: impl FnOnce(usize) -> isize,
) -> isize {
    if fd <= 2 || machine(|_| ()).is_none() {
        return call(len);
    }
    // A pipe or a terminal has no position and is not storage.
    let Some(at) = at() else {
        return call(len);
    };
    let len = match judge(Call::Write) {
        Verdict::Run => len,
        Verdict::Short if len > 1 => len / 2,
        _ => {
            fail(ENOSPC);
            return -1;
        }
    };
    let done = call(len);
    if done > 0 {
        // SAFETY: the caller's promise; the call wrote that many of them.
        let new = unsafe { std::slice::from_raw_parts(bytes.cast::<u8>(), done as usize) };
        changed(fd, || Change::Write(at as usize, new.to_vec()));
    }
    done
}

/// # Safety
///
/// As for `pwrite(2)`: `bytes` is readable for `len` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn pwrite64(fd: c_int, bytes: *const c_void, len: usize, at: i64) -> isize {
    // SAFETY: the system call this symbol stands for, with its arguments.
    let call = |len: usize| unsafe { syscall(number::PWRITE, fd, bytes, len, at) as isize };
    // SAFETY: the caller's promise.
    unsafe { writes(fd, bytes, len, || Some(at as u64), call) }
}

/// # Safety
///
/// As for `write(2)`: `bytes` is readable for `len` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn write(fd: c_int, bytes: *const c_void, len: usize) -> isize {
    // SAFETY: the system call this symbol stands for, with its arguments.
    let call = |len: usize| unsafe { syscall(number::WRITE, fd, bytes, len) as isize };
    let at = || (&*borrowed(fd)).stream_position().ok();
    // SAFETY: the caller's promise.
    unsafe { writes(fd, bytes, len, at, call) }
}

/// # Safety
///
/// As for `pread(2)`: `bytes` is writable for `len` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn pread64(fd: c_int, bytes: *mut c_void, len: usize, at: i64) -> isize {
    if !matches!(judge(Call::Read), Verdict::Run) {
        fail(EIO);
        return -1;
    }
    // SAFETY: the system call this symbol stands for, with its arguments.
    unsafe { syscall(number::PREAD, fd, bytes, len, at) as isize }
}

fn syncs(fd: c_int, number: i64) -> c_int {
    let failed = !matches!(judge(Call::Sync), Verdict::Run);
    // SAFETY: the system call `number` names, which takes a descriptor. The
    // model decides what storage holds, so the call itself is left out.
    if machine(|_| ()).is_none() {
        return unsafe { syscall(number, fd) as c_int };
    }
    barrier(fd, !failed);
    if failed {
        fail(EIO);
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn fsync(fd: c_int) -> c_int {
    syncs(fd, number::FSYNC)
}

#[unsafe(no_mangle)]
extern "C" fn fdatasync(fd: c_int) -> c_int {
    syncs(fd, number::FDATASYNC)
}

#[unsafe(no_mangle)]
extern "C" fn ftruncate64(fd: c_int, len: i64) -> c_int {
    if !matches!(judge(Call::Truncate), Verdict::Run) {
        fail(EIO);
        return -1;
    }
    // SAFETY: the system call this symbol stands for, with its arguments.
    let done = unsafe { syscall(number::FTRUNCATE, fd, len) as c_int };
    if done == 0 {
        changed(fd, || Change::Truncate(len as usize));
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::os::unix::fs::FileExt;

    #[test]
    fn a_power_loss_keeps_what_a_barrier_stored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let _watch = watch(false);
        let mut file = File::create(&path).unwrap();
        file.write_all(b"stored").unwrap();
        file.sync_all().unwrap();
        file.write_all(b" and not").unwrap();
        arm(Call::Sync, 0, 1, false);
        assert!(file.sync_all().is_err());
        assert_eq!(disarm(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"stored and not");
        // Succeeds, and stores nothing: the pages count as clean.
        file.sync_all().unwrap();
        drop(file);
        cut_power(&path, Loss::Scattered, 3);
        assert_eq!(std::fs::read(&path).unwrap(), b"stored");
    }

    #[test]
    fn a_full_disk_stores_half_and_then_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let _watch = watch(true);
        let file = File::create(&path).unwrap();
        arm(Call::Write, 1, 1, true);
        file.write_all_at(b"first", 0).unwrap();
        assert!(file.write_all_at(b"second", 5).is_err());
        assert_eq!(disarm(), 2);
        assert_eq!(std::fs::read(&path).unwrap(), b"firstsec");
        arm(Call::Sync, 0, 1, false);
        assert!(file.sync_all().is_err());
        assert!(dropped_pages());
        assert_eq!(std::fs::read(&path).unwrap(), [0; 8]);
    }
}
