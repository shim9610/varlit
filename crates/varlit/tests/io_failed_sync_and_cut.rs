//! A storage barrier or a truncation that fails.
//!
//! This binary defines `fsync`, `fdatasync` and `ftruncate64` itself, so the
//! standard library's calls end here, and one chosen call of a run returns
//! `EIO` without doing anything. Every such call of every operation below
//! fails once. Whatever the operation answers, the file it leaves opens
//! again, with every record a completed barrier covered before, everything
//! the operation reported as committed, and no value nothing wrote.
//!
//! A failed barrier is not a power loss: the bytes written stay in the file.
//! What storage may lose after one is the crash tests' subject.
#![cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(miri)
))]

use std::cell::Cell;
use std::ffi::{c_int, c_long};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use varlit::{Error, FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format};

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn __errno_location() -> *mut c_int;
}

#[cfg(target_arch = "x86_64")]
mod number {
    pub const FSYNC: i64 = 74;
    pub const FDATASYNC: i64 = 75;
    pub const FTRUNCATE: i64 = 77;
}
#[cfg(target_arch = "aarch64")]
mod number {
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
}

fn refused() -> bool {
    if !WATCHED.with(Cell::get) {
        return false;
    }
    let call = CALLS.with(Cell::get) + 1;
    CALLS.with(|calls| calls.set(call));
    if call != FAIL.with(Cell::get) {
        return false;
    }
    // SAFETY: the C library's per-thread errno, valid for writes.
    unsafe { *__errno_location() = EIO };
    true
}

#[unsafe(no_mangle)]
extern "C" fn fsync(fd: c_int) -> c_int {
    if refused() {
        return -1;
    }
    // SAFETY: the system call this symbol stands for, with its arguments.
    unsafe { syscall(number::FSYNC, fd) as c_int }
}

#[unsafe(no_mangle)]
extern "C" fn fdatasync(fd: c_int) -> c_int {
    if refused() {
        return -1;
    }
    // SAFETY: as in `fsync`.
    unsafe { syscall(number::FDATASYNC, fd) as c_int }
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
