//! A storage barrier or a truncation that fails.
//!
//! This binary defines `fsync`, `fdatasync` and `ftruncate64` itself, so the
//! standard library's calls end here, and one chosen call of a run returns
//! `EIO` without doing anything. Every such call of every operation below
//! fails once. Whatever the operation answers, the file it leaves opens
//! again, with every record a completed barrier covered before, everything
//! the operation reported as committed, and no value nothing wrote.
//!
//! The second test also models what the storage holds. After a failed barrier
//! Linux calls the pages it could not write clean: the next barrier succeeds
//! without writing them. So a barrier here stores only what was written since
//! the last one, whether that one succeeded or not, and what an operation
//! acknowledged must be in the stored bytes.
#![cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(miri)
))]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_int, c_long, c_void};
use std::fs::File;
use std::io::Seek;
use std::mem::ManuallyDrop;
use std::os::fd::FromRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use varlit::{Error, FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format};

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn __errno_location() -> *mut c_int;
}

#[cfg(target_arch = "x86_64")]
mod number {
    pub const WRITE: i64 = 1;
    pub const PWRITE: i64 = 18;
    pub const FSYNC: i64 = 74;
    pub const FDATASYNC: i64 = 75;
    pub const FTRUNCATE: i64 = 77;
}
#[cfg(target_arch = "aarch64")]
mod number {
    pub const WRITE: i64 = 64;
    pub const PWRITE: i64 = 68;
    pub const FSYNC: i64 = 82;
    pub const FDATASYNC: i64 = 83;
    pub const FTRUNCATE: i64 = 46;
}

const EIO: c_int = 5;

thread_local! {
    /// How many barriers and truncations this thread called while watched.
    static CALLS: Cell<usize> = const { Cell::new(0) };
    /// Which of them fails; 0 for none.
    static FAIL: Cell<usize> = const { Cell::new(0) };
    static WATCHED: Cell<bool> = const { Cell::new(false) };
    /// How many barriers in a row fail from `FAIL` on.
    static RUN: Cell<usize> = const { Cell::new(1) };
    /// What storage holds of each file written while watched, by inode.
    static STORAGE: RefCell<Option<Storage>> = const { RefCell::new(None) };
}

/// The bytes barriers stored, and what was written since the last barrier.
#[derive(Default)]
struct Storage {
    files: HashMap<u64, Stored>,
    /// A failed barrier also drops the cached pages, so the file reads as
    /// storage has it: what some file systems do.
    drops_cache: bool,
}

#[derive(Default)]
struct Stored {
    bytes: Vec<u8>,
    written: Vec<(u64, u64)>,
}

/// The open file behind `fd`, without taking it over.
fn borrowed(fd: c_int) -> ManuallyDrop<File> {
    // SAFETY: the caller of the system call holds `fd` open, and the file is
    // never dropped here.
    ManuallyDrop::new(unsafe { File::from_raw_fd(fd) })
}

/// Models a write of `len` bytes at `offset`, once it is in the file.
fn wrote(fd: c_int, offset: u64, len: u64) {
    STORAGE.with_borrow_mut(|storage| {
        if let Some(storage) = storage {
            let inode = borrowed(fd).metadata().expect("metadata").ino();
            let written = &mut storage.files.entry(inode).or_default().written;
            written.push((offset, offset + len));
        }
    });
}

/// Models a barrier: `stored` when it succeeds.
fn barrier(fd: c_int, stored: bool) {
    STORAGE.with_borrow_mut(|storage| {
        let Some(storage) = storage else { return };
        let file = borrowed(fd);
        let meta = file.metadata().expect("metadata");
        let model = storage.files.entry(meta.ino()).or_default();
        let written = std::mem::take(&mut model.written);
        let len = meta.len() as usize;
        if stored {
            model.bytes.resize(len, 0);
        }
        for (start, end) in written {
            let (start, end) = (start as usize, (end as usize).min(len));
            if start >= end {
                continue;
            }
            if stored {
                file.read_exact_at(&mut model.bytes[start..end], start as u64)
                    .expect("read back");
            } else if storage.drops_cache {
                let mut old = vec![0; end - start];
                let kept = model.bytes.len().clamp(start, end);
                if let Some(bytes) = model.bytes.get(start..kept) {
                    old[..bytes.len()].copy_from_slice(bytes);
                }
                // SAFETY: the system call on a live buffer of that length.
                let done =
                    unsafe { syscall(number::PWRITE, fd, old.as_ptr(), old.len(), start as i64) };
                assert_eq!(done as usize, old.len(), "drop the cached pages");
            }
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn pwrite64(fd: c_int, bytes: *const c_void, len: usize, offset: i64) -> isize {
    // SAFETY: the system call this symbol stands for, with its arguments.
    let done = unsafe { syscall(number::PWRITE, fd, bytes, len, offset) as isize };
    if done > 0 && WATCHED.with(Cell::get) {
        wrote(fd, offset as u64, done as u64);
    }
    done
}

/// Sequential writes, which the layout writer makes.
///
/// # Safety
///
/// As for `write(2)`: `bytes` is readable for `len` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn write(fd: c_int, bytes: *const c_void, len: usize) -> isize {
    let modelled = WATCHED.with(Cell::get);
    let at = modelled.then(|| (&*borrowed(fd)).stream_position());
    // SAFETY: the system call this symbol stands for, with its arguments.
    let done = unsafe { syscall(number::WRITE, fd, bytes, len) as isize };
    // A pipe or a terminal has no position and is not storage.
    if done > 0
        && let Some(Ok(at)) = at
    {
        wrote(fd, at, done as u64);
    }
    done
}

fn refused() -> bool {
    if !WATCHED.with(Cell::get) {
        return false;
    }
    let call = CALLS.with(Cell::get) + 1;
    CALLS.with(|calls| calls.set(call));
    let fail = FAIL.with(Cell::get);
    if fail == 0 || !(fail..fail + RUN.with(Cell::get)).contains(&call) {
        return false;
    }
    // SAFETY: the C library's per-thread errno, valid for writes.
    unsafe { *__errno_location() = EIO };
    true
}

#[unsafe(no_mangle)]
extern "C" fn fsync(fd: c_int) -> c_int {
    if refused() {
        barrier(fd, false);
        // SAFETY: the C library's per-thread errno, valid for writes.
        unsafe { *__errno_location() = EIO };
        return -1;
    }
    // SAFETY: the system call this symbol stands for, with its arguments.
    let done = unsafe { syscall(number::FSYNC, fd) as c_int };
    if done == 0 && WATCHED.with(Cell::get) {
        barrier(fd, true);
    }
    done
}

#[unsafe(no_mangle)]
extern "C" fn fdatasync(fd: c_int) -> c_int {
    if refused() {
        barrier(fd, false);
        // SAFETY: the C library's per-thread errno, valid for writes.
        unsafe { *__errno_location() = EIO };
        return -1;
    }
    // SAFETY: as in `fsync`.
    let done = unsafe { syscall(number::FDATASYNC, fd) as c_int };
    if done == 0 && WATCHED.with(Cell::get) {
        barrier(fd, true);
    }
    done
}

#[unsafe(no_mangle)]
extern "C" fn ftruncate64(fd: c_int, len: i64) -> c_int {
    if refused() {
        return -1;
    }
    // SAFETY: as in `fsync`.
    unsafe { syscall(number::FTRUNCATE, fd, len) as c_int }
}

/// Runs `op` with its `fail`th barrier or truncation failing, and returns
/// how many it called.
fn watched<T>(fail: usize, op: impl FnOnce() -> T) -> (T, usize) {
    CALLS.with(|calls| calls.set(0));
    FAIL.with(|at| at.set(fail));
    WATCHED.with(|watched| watched.set(true));
    let out = op();
    WATCHED.with(|watched| watched.set(false));
    (out, CALLS.with(Cell::get))
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Row {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

fn row(id: u64) -> Row {
    Row {
        id,
        body: vec![(id * 37 % 251) as u8; 60 + id as usize],
    }
}

macro_rules! declare {
    ($name:ident, $magic:literal, $($option:tt)*) => {
        varlit_format! {
            struct $name {
                magic: $magic;
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: crc32_with_header;
                recovery: truncate_tail;
                $($option)*
                blocks: [Row];
            }
        }
    };
}
declare!(Plain, b"FSFAIL01", log_storage: linear; commit: transaction_marker(on_flush); liveness: footer_flags;);
declare!(Single, b"FSFAIL02", log_storage: linear; commit: transaction_marker(on_flush, single_barrier););
declare!(Linked, b"FSFAIL03", log_storage: linear; commit: transaction_marker(on_flush, linked););
declare!(Footer, b"FSFAIL04", log_storage: linear; commit: record_footer;);
declare!(Region, b"FSFAIL05", log_storage: region;);

fn specs() -> [(&'static str, FormatSpec); 5] {
    [
        ("plain", Plain::spec()),
        ("single", Single::spec()),
        ("linked", Linked::spec()),
        ("footer", Footer::spec()),
        ("region", Region::spec()),
    ]
}

/// What an operation claims about the rows it wrote.
struct Claim {
    /// Rows `0..acknowledged` must be there afterwards.
    acknowledged: u64,
    /// Rows `0..written` may be.
    written: u64,
}

const SYNCED: u64 = 6;

/// Commits what was pushed and makes it durable: under a transaction marker
/// `sync` alone writes none.
fn commit(file: &mut VarlitFile) -> varlit::Result<()> {
    if file.spec().commit_policy().is_transaction_marker() {
        file.commit_durable().map(drop)
    } else {
        file.sync().map(drop)
    }
}

/// A writer on the file: without a transaction marker only a recovery open
/// ends the file before a torn last record.
fn writer(spec: FormatSpec, path: &Path) -> varlit::Result<VarlitFile> {
    match VarlitFile::open(spec, path) {
        Err(Error::CorruptTail { .. }) => VarlitFile::open_recover(spec, path),
        opened => opened,
    }
}

type Op = fn(FormatSpec, &Path) -> Claim;

fn append(spec: FormatSpec, path: &Path, end: fn(&mut VarlitFile) -> varlit::Result<()>) -> Claim {
    let mut claim = Claim {
        acknowledged: SYNCED,
        written: SYNCED,
    };
    let Ok(mut file) = writer(spec, path) else {
        return claim;
    };
    for _ in 0..3 {
        for _ in 0..2 {
            if file.push(&row(claim.written)).is_err() {
                return claim;
            }
            claim.written += 1;
        }
        // A caller may ask again after a barrier that failed.
        if end(&mut file).is_ok() || end(&mut file).is_ok() {
            claim.acknowledged = claim.written;
        }
    }
    let _ = file.close();
    claim
}

const OPS: [(&str, Op); 6] = [
    ("commit", |spec, path| append(spec, path, commit)),
    ("flush and sync", |spec, path| {
        append(spec, path, |file| {
            file.flush()?;
            file.sync().map(drop)
        })
    }),
    ("open", |spec, path| {
        let _ = VarlitFile::open(spec, path);
        untouched()
    }),
    ("open_recover", |spec, path| {
        let _ = VarlitFile::open_recover(spec, path);
        untouched()
    }),
    ("defragment", |spec, path| {
        if let Ok(mut file) = writer(spec, path) {
            let _ = file.defragment();
        }
        untouched()
    }),
    ("defragment and append", |spec, path| {
        let mut claim = untouched();
        if let Ok(mut file) = writer(spec, path) {
            let _ = file.defragment();
            if file.push(&row(SYNCED)).is_ok() {
                claim.written += 1;
                if commit(&mut file).is_ok() {
                    claim.acknowledged += 1;
                }
            }
        }
        claim
    }),
];

const fn untouched() -> Claim {
    Claim {
        acknowledged: SYNCED,
        written: SYNCED,
    }
}

/// The ids a fresh open shows; every value must be the one written.
fn shown(spec: FormatSpec, path: &Path, context: &str) -> Vec<u64> {
    let file = writer(spec, path)
        .unwrap_or_else(|error| panic!("{context}: the file no longer opens: {error}"));
    file.verify_all()
        .unwrap_or_else(|error| panic!("{context}: the file does not verify: {error}"));
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer).expect("a record walk");
    map.fill().expect("a record walk");
    let (mut scratch, mut read, mut ids) = (Vec::new(), Row::empty(), Vec::new());
    for entry in map
        .entries()
        .iter()
        .filter(|entry| entry.block_id() == Row::ID)
    {
        file.decode_block_into(entry, &mut scratch, &mut read)
            .unwrap_or_else(|error| panic!("{context}: {error}"));
        assert_eq!(read, row(read.id), "{context}: a value nothing wrote");
        ids.push(read.id);
    }
    ids
}

/// A file of `SYNCED` rows under a barrier, and in the torn form a row a
/// writer died in the middle of.
fn base(spec: FormatSpec, dir: &Path, torn: bool) -> Vec<u8> {
    let path = dir.join("base");
    let mut file = VarlitFile::create(spec, &path).expect("create");
    for id in 0..SYNCED {
        file.push(&row(id)).expect("push");
    }
    commit(&mut file).expect("commit");
    if torn && !matches!(spec.log_storage(), varlit::LogStorage::Region) {
        file.push(&row(SYNCED)).expect("push");
        let bytes = std::fs::read(&path).expect("read");
        drop(file);
        return bytes[..bytes.len() - 7].to_vec();
    }
    file.close().expect("close");
    std::fs::read(&path).expect("read")
}

#[test]
fn every_failing_barrier_and_truncation_leaves_what_was_acknowledged() {
    let mut failed = 0;
    for (name, spec) in specs() {
        for torn in [false, true] {
            let dir = tempfile::tempdir().expect("a directory");
            let base = base(spec, dir.path(), torn);
            for (op_name, op) in OPS {
                let mut nth = 0;
                loop {
                    let context = format!("{name}, torn {torn}, {op_name}, call {nth}");
                    let work = tempfile::tempdir().expect("a directory");
                    let path = work.path().join("file");
                    std::fs::write(&path, &base).expect("write");
                    let (claim, calls) =
                        watched(nth, || catch_unwind(AssertUnwindSafe(|| op(spec, &path))));
                    let claim = claim.unwrap_or_else(|_| panic!("{context}: panicked"));
                    let ids = shown(spec, &path, &context);
                    assert!(
                        ids.iter().copied().eq(0..ids.len() as u64)
                            && (claim.acknowledged..=claim.written).contains(&(ids.len() as u64)),
                        "{context}: rows {ids:?}, acknowledged {}, written {}",
                        claim.acknowledged,
                        claim.written
                    );
                    if nth == 0 {
                        assert_eq!(ids.len() as u64, claim.acknowledged, "{context}");
                    } else {
                        failed += 1;
                    }
                    nth += 1;
                    if nth > calls {
                        break;
                    }
                }
            }
        }
    }
    println!("{failed} failed calls");
    assert!(failed > 100, "only {failed} calls failed");
}

/// Appends rows, asks again after a failed barrier, and starts over with a new
/// handle when the old one refuses, or, with `reopen`, instead of asking again.
fn append_and_ask_again(spec: FormatSpec, path: &Path, reopen: bool) -> Claim {
    let mut claim = untouched();
    let mut open = None;
    // A writer that ends without a barrier: what it wrote is the next one's
    // to store.
    if let Ok(mut file) = writer(spec, path) {
        let _ = file.push(&row(SYNCED)).and_then(|_| file.flush());
    }
    for _ in 0..8 {
        let mut file = match open.take() {
            Some(file) => file,
            None => {
                let Ok(file) = writer(spec, path) else {
                    continue;
                };
                // A row no barrier acknowledged may be gone.
                claim.written = rows(&file);
                assert!(claim.written >= claim.acknowledged, "an open lost rows");
                file
            }
        };
        if file.push(&row(claim.written)).is_err() {
            continue;
        }
        claim.written += 1;
        if commit(&mut file).is_ok() || (!reopen && commit(&mut file).is_ok()) {
            claim.acknowledged = claim.written;
        } else if reopen {
            continue;
        }
        open = Some(file);
    }
    claim
}

/// How many rows the log of an open handle holds.
fn rows(file: &VarlitFile) -> u64 {
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer).expect("a record walk");
    map.fill().expect("a record walk");
    let rows = map.entries().iter().filter(|e| e.block_id() == Row::ID);
    rows.count() as u64
}

#[test]
fn what_is_acknowledged_after_a_failed_barrier_is_stored() {
    let mut failed = 0;
    for (name, spec) in specs() {
        for (run, drops_cache, reopen) in [
            (1, false, false),
            (1, false, true),
            (2, false, false),
            (3, false, true),
            (1, true, false),
            (1, true, true),
            (2, true, false),
        ] {
            let dir = tempfile::tempdir().expect("a directory");
            let base = base(spec, dir.path(), false);
            let mut nth = 0;
            loop {
                let context = format!(
                    "{name}, {run} failing from call {nth}, cache dropped {drops_cache}, reopened {reopen}"
                );
                let work = tempfile::tempdir().expect("a directory");
                let path = work.path().join("file");
                std::fs::write(&path, &base).expect("write");
                let inode = std::fs::metadata(&path).expect("metadata").ino();
                let mut storage = Storage {
                    drops_cache,
                    ..Storage::default()
                };
                storage.files.entry(inode).or_default().bytes = base.clone();
                STORAGE.set(Some(storage));
                RUN.set(run);
                let (claim, calls) = watched(nth, || append_and_ask_again(spec, &path, reopen));
                RUN.set(1);
                let mut storage = STORAGE.take().expect("the model");
                // The power goes: only what a barrier stored is left.
                let stored = work.path().join("stored");
                let bytes = storage.files.remove(&inode).expect("the file").bytes;
                std::fs::write(&stored, bytes).expect("write");
                let ids = shown(spec, &stored, &context);
                assert!(
                    ids.iter().copied().eq(0..ids.len() as u64)
                        && ids.len() as u64 >= claim.acknowledged,
                    "{context}: rows {ids:?} are stored, {} were acknowledged",
                    claim.acknowledged
                );
                if nth > 0 {
                    failed += 1;
                }
                nth += 1;
                if nth > calls {
                    break;
                }
            }
        }
    }
    println!("{failed} failed calls");
    assert!(failed > 100, "only {failed} calls failed");
}

/// The other writers over the same model.
mod others {
    #![allow(deprecated, reason = "the stream writer keeps its guarantees")]

    use super::*;
    use varlit::{
        FormatSpec, KeyedStorage, LayoutFieldValue, LayoutReader, LayoutValue, LayoutWriter,
        MatrixDimensions, MatrixKey, SegmentWrite, StreamOptions, VarlitStreamReader,
        VarlitStreamWriter, VarlitWriter,
    };

    /// Step `n` writes `n` to slot `n % SLOTS`, in place or as a new record.
    const SLOTS: usize = 4;
    type Slots = [u64; SLOTS];

    trait Writes: Sized {
        fn create(path: &Path) -> Option<Self>;
        fn open(path: &Path) -> Option<Self>;
        fn put(&mut self, n: u64) -> bool;
        fn sync(&mut self) -> bool;
        /// The newest value of every slot.
        fn read(path: &Path) -> Slots;
        /// What the values of a format with checksums are checked by.
        const CHECKED: bool = true;
    }

    varlit_format! {
        format Cells {
            magic: b"FSFAIL06"; version: 1; endian: little; integrity: crc32_with_header;
            dims { row: u32, col: u32, }
            commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
            blocks { matrix Cell(id = 1, dims = [row, col], category = data) { value: u64, } }
        }
    }

    struct Matrix(VarlitWriter);
    impl Writes for Matrix {
        fn create(path: &Path) -> Option<Self> {
            let dims = MatrixDimensions::from_pairs([("row", SLOTS as u64), ("col", 1)]);
            Cells::spec()
                .create_writer_with_dims(path, dims)
                .ok()
                .map(Self)
        }
        fn open(path: &Path) -> Option<Self> {
            Cells::spec().open_writer(path).ok().map(Self)
        }
        fn put(&mut self, n: u64) -> bool {
            let key = MatrixKey::new(n % SLOTS as u64, 0);
            self.0.write_matrix_cell(key, &Cell { value: n }).is_ok()
                && self.0.commit_matrix_cell::<Cell>(key).is_ok()
        }
        fn sync(&mut self) -> bool {
            self.0.sync().is_ok()
        }
        fn read(path: &Path) -> Slots {
            let reader = Cells::spec().open_reader(path).expect("the file opens");
            reader.verify_all().expect("the file verifies");
            std::array::from_fn(|slot| {
                let mut cell = Cell::empty();
                let key = MatrixKey::new(slot as u64, 0);
                reader
                    .read_matrix_cell::<Cell>(key, &mut cell)
                    .map_or(0, |()| cell.value)
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 1, version = 1, kind = "variable", key = "id")]
    struct Entry {
        #[varlit(field_id = 1)]
        id: u64,
        #[varlit(field_id = 2)]
        value: u64,
    }
    varlit_format! { struct Keyed {
        magic: b"FSFAIL07"; version: 1; endian: little; integrity: crc32; blocks: [Entry];
    } }

    struct InPlace(VarlitFile);
    impl InPlace {
        fn spec() -> FormatSpec {
            Keyed::spec().with_keyed_storage(KeyedStorage::IN_PLACE)
        }
    }
    impl Writes for InPlace {
        fn create(path: &Path) -> Option<Self> {
            VarlitFile::create(Self::spec(), path).ok().map(Self)
        }
        fn open(path: &Path) -> Option<Self> {
            VarlitFile::open(Self::spec(), path).ok().map(Self)
        }
        fn put(&mut self, n: u64) -> bool {
            let id = n % SLOTS as u64;
            self.0.put_keyed(&Entry { id, value: n }).is_ok()
        }
        fn sync(&mut self) -> bool {
            self.0.sync().is_ok()
        }
        fn read(path: &Path) -> Slots {
            let file = VarlitFile::open_readonly(Self::spec(), path).expect("the file opens");
            file.verify_all().expect("the file verifies");
            std::array::from_fn(|slot| {
                let mut entry = Entry { id: 0, value: 0 };
                let found = file.get_keyed::<Entry>(&(slot as u64), &mut entry);
                if found.expect("a lookup") {
                    entry.value
                } else {
                    0
                }
            })
        }
    }

    struct Stream(VarlitStreamWriter);
    impl Writes for Stream {
        fn create(path: &Path) -> Option<Self> {
            VarlitStreamWriter::create(Footer::spec(), path, StreamOptions::default())
                .ok()
                .map(Self)
        }
        fn open(path: &Path) -> Option<Self> {
            VarlitStreamWriter::open(Footer::spec(), path, StreamOptions::default())
                .ok()
                .map(Self)
        }
        fn put(&mut self, n: u64) -> bool {
            self.0.push_info(&row(n)).is_ok()
        }
        fn sync(&mut self) -> bool {
            self.0.sync().is_ok()
        }
        fn read(path: &Path) -> Slots {
            let reader = VarlitStreamReader::open(Footer::spec(), path, StreamOptions::default())
                .expect("the file opens");
            let mut slots = [0; SLOTS];
            let mut blocks = reader.blocks::<Row>().expect("a walk");
            let mut read = Row::empty();
            while blocks.next_into(&mut read).expect("a record") {
                assert_eq!(read, row(read.id), "a value nothing wrote");
                slots[read.id as usize % SLOTS] = read.id;
            }
            slots
        }
    }

    varlit_format! {
        format Segments {
            magic: b"FSF8"; version: 1; endian: little; schema_hash: computed; preset: none;
            layout {
                file_header Head { bytes magic = b"FSFAIL08"; }
                segment Data repeat until_eof {
                    lead_in Lead {
                        bytes tag = b"DATA";
                        u32 kind;
                        u64 next = finalize(target = segment_end, relative_to = after_lead_in);
                        u64 raw = finalize(target = raw_region_start, relative_to = after_lead_in);
                    }
                    metadata Metadata;
                    raw_region Raw;
                }
            }
        }
    }

    struct Layout(LayoutWriter);
    impl Writes for Layout {
        const CHECKED: bool = false;
        fn create(path: &Path) -> Option<Self> {
            LayoutWriter::create(Segments::spec(), path).ok().map(Self)
        }
        fn open(path: &Path) -> Option<Self> {
            LayoutWriter::open(Segments::spec(), path).ok().map(Self)
        }
        fn put(&mut self, n: u64) -> bool {
            let kind = [LayoutFieldValue::new("kind", LayoutValue::U32(n as u32))];
            let raw = n.to_le_bytes();
            self.0
                .write_segment(SegmentWrite::new("Data", &kind, &[], b"meta", &raw))
                .is_ok()
        }
        fn sync(&mut self) -> bool {
            self.0.sync().is_ok()
        }
        fn read(path: &Path) -> Slots {
            let reader = LayoutReader::open(Segments::spec(), path).expect("the file opens");
            let mut slots = [0; SLOTS];
            let mut raw = Vec::new();
            for index in 0..reader.segment_count() {
                raw.clear();
                reader.read_raw_into(index, &mut raw).expect("raw");
                let n = u64::from_le_bytes(raw[..].try_into().expect("eight bytes"));
                slots[n as usize % SLOTS] = n;
            }
            slots
        }
    }

    #[cfg(feature = "experimental-matrix-reuse")]
    mod reuse {
        use super::*;
        use varlit::experimental_matrix::{MatrixOptions, MatrixReader, MatrixWriter};

        fn dims() -> MatrixDimensions {
            MatrixDimensions::from_pairs([("row", SLOTS as u64), ("col", 1)])
        }
        fn spec() -> FormatSpec {
            Cells::spec().with_growing_matrix_dimension("row", SLOTS as u64)
        }
        fn options() -> MatrixOptions {
            MatrixOptions {
                reuse: true,
                rows_per_chunk: 1,
                max_chunk_bytes: 4096,
                ..MatrixOptions::default()
            }
        }

        pub struct Reuse(MatrixWriter);
        impl Writes for Reuse {
            fn create(path: &Path) -> Option<Self> {
                MatrixWriter::create(spec(), path, dims(), options())
                    .ok()
                    .map(Self)
            }
            fn open(path: &Path) -> Option<Self> {
                MatrixWriter::open(spec(), path, dims(), options())
                    .ok()
                    .map(Self)
            }
            fn put(&mut self, n: u64) -> bool {
                let key = MatrixKey::new(n % SLOTS as u64, 0);
                self.0.put(key, &Cell { value: n }).is_ok()
            }
            fn sync(&mut self) -> bool {
                self.0.sync().is_ok()
            }
            fn read(path: &Path) -> Slots {
                let reader =
                    MatrixReader::open(spec(), path, dims(), options()).expect("a reader opens");
                std::array::from_fn(|slot| {
                    let mut cell = Cell::empty();
                    let key = MatrixKey::new(slot as u64, 0);
                    reader.get(key, &mut cell).map_or(0, |_| cell.value)
                })
            }
        }
    }

    /// Steps 5..=12 over a file that holds 1..=4, asking again after a failed
    /// barrier and reopening when the handle refuses. Returns the newest
    /// value of every slot that must be stored.
    fn steps<W: Writes>(path: &Path, reopen: bool) -> Slots {
        let mut acknowledged = [4, 1, 2, 3];
        let (mut put, mut open) = (acknowledged, None);
        // One round more only opens again, after a failure in the last step.
        for n in 5..=13 {
            let mut writer = match open.take() {
                Some(writer) => writer,
                None => {
                    let Some(mut writer) = W::open(path) else {
                        continue;
                    };
                    // A barrier of the new handle answers for all it shows,
                    // whoever wrote it.
                    if writer.sync() {
                        put = W::read(path);
                        assert!(
                            put.iter().zip(acknowledged).all(|(put, n)| *put >= n),
                            "an open lost values"
                        );
                        acknowledged = put;
                    }
                    writer
                }
            };
            if n == 13 {
                break;
            }
            if !writer.put(n) {
                put = acknowledged;
                continue;
            }
            put[n as usize % SLOTS] = n;
            if writer.sync() || (!reopen && writer.sync()) {
                // Only what this handle still holds is acknowledged.
                acknowledged = put;
                open = Some(writer);
            } else {
                put = acknowledged;
            }
        }
        acknowledged
    }

    fn every_failure<W: Writes>(name: &str) {
        let mut failed = 0;
        for (run, drops_cache, reopen) in [
            (1, false, false),
            (1, false, true),
            (2, false, false),
            (1, true, false),
            (1, true, true),
        ] {
            if drops_cache && !W::CHECKED {
                continue;
            }
            let mut nth = 0;
            loop {
                let context = format!(
                    "{name}, {run} failing from call {nth}, cache dropped {drops_cache}, reopened {reopen}"
                );
                let work = tempfile::tempdir().expect("a directory");
                let path = work.path().join("file");
                let mut writer = W::create(&path).expect("create");
                for n in 1..=4 {
                    assert!(writer.put(n) && writer.sync());
                }
                drop(writer);
                let mut storage = Storage {
                    drops_cache,
                    ..Storage::default()
                };
                let mut paths = HashMap::new();
                for entry in std::fs::read_dir(work.path()).expect("a listing") {
                    let entry = entry.expect("an entry").path();
                    let inode = std::fs::metadata(&entry).expect("metadata").ino();
                    let bytes = std::fs::read(&entry).expect("read");
                    storage.files.entry(inode).or_default().bytes = bytes;
                    paths.insert(inode, entry);
                }
                STORAGE.set(Some(storage));
                RUN.set(run);
                let (acknowledged, calls) = watched(nth, || steps::<W>(&path, reopen));
                RUN.set(1);
                // The power goes: only what a barrier stored is left.
                for (inode, stored) in STORAGE.take().expect("the model").files {
                    if let Some(path) = paths.get(&inode) {
                        std::fs::write(path, stored.bytes).expect("write");
                    }
                }
                let stored = catch_unwind(|| {
                    // A writer's open finishes what a crash left.
                    drop(W::open(&path).expect("the file opens"));
                    W::read(&path)
                })
                .unwrap_or_else(|_| panic!("{context}: not readable"));
                assert!(
                    stored
                        .iter()
                        .zip(acknowledged)
                        .all(|(stored, n)| *stored >= n),
                    "{context}: {stored:?} are stored, {acknowledged:?} were acknowledged"
                );
                if nth == 0 {
                    assert_eq!(stored, [12, 9, 10, 11], "{context}");
                } else {
                    failed += 1;
                }
                nth += 1;
                if nth > calls {
                    break;
                }
            }
        }
        println!("{name}: {failed} failed calls");
        assert!(failed >= 24, "{name}: only {failed} calls failed");
    }

    #[test]
    fn matrix_cells() {
        every_failure::<Matrix>("matrix");
    }
    #[test]
    fn keyed_storage() {
        every_failure::<InPlace>("keyed");
    }
    #[test]
    fn a_stream() {
        every_failure::<Stream>("stream");
    }
    #[test]
    fn layout_segments() {
        every_failure::<Layout>("layout");
    }
    #[cfg(feature = "experimental-matrix-reuse")]
    #[test]
    fn reused_pages() {
        every_failure::<reuse::Reuse>("reuse");
    }
}
