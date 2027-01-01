//! Files of released versions cut short, as a crash before the upgrade
//! leaves them, are recovered by this build to what was committed.
//!
//! Each fixture of 0.12.1, 0.13.1, 0.13.7 and 0.13.8 that keeps its records
//! in the append log is cut at every length from its second-newest commit
//! to its end. What must come back is worked out from the whole file: the
//! records up to the newest commit point that lies before the cut. The tests
//! `compat_0_12_1.rs`, `compat_0_13_7.rs` and `compat_0_13_8.rs` compare the
//! records of the whole files with the values the generators wrote.

#[path = "support/published_end.rs"]
mod published_end;
#[path = "support/compat_0_12_1.rs"]
mod v0_12_1;
#[path = "support/compat_0_13_7.rs"]
mod v0_13_7;
#[path = "support/compat_0_13_8.rs"]
mod v0_13_8;

use std::path::{Path, PathBuf};

use varlit::__private::{
    COMMIT_BLOCK_ID, OPEN_DIGEST_BLOCK_ID, SEGMENT_BLOCK_ID, SYNC_BLOCK_ID, TOMBSTONE_BLOCK_ID,
};
use varlit::{
    CommitPolicy, Error, FormatSpec, MatrixKey, RecordIndexEntry, RecoveryPolicy, VarlitBlock,
    VarlitEmpty, VarlitFile,
};

fn released(directory: &str, name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(directory)
        .join(format!("{name}.varlit"));
    std::fs::read(path).expect("read the fixture")
}

/// A user's record or delete: its block and its bytes as written, before
/// compression.
type Record = (u32, Vec<u8>);

/// Every user record of the file, in order, and every entry.
fn records(file: &VarlitFile) -> varlit::Result<(Vec<Record>, Vec<RecordIndexEntry>)> {
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer)?;
    let (mut found, mut entries) = (Vec::new(), Vec::new());
    while let Some(entry) = map.advance()? {
        if is_users(&entry) {
            let mut payload = Vec::new();
            file.read_logical_payload_into(&entry, &mut payload)?;
            found.push((entry.block_id(), payload));
        }
        entries.push(entry);
    }
    Ok((found, entries))
}

/// The library's own records have ids from the top of the range; of those
/// only a delete is something the user wrote.
fn is_users(entry: &RecordIndexEntry) -> bool {
    entry.block_id() < 0xFFFF_0000 || entry.block_id() == TOMBSTONE_BLOCK_ID
}

/// What the whole file holds.
struct Whole {
    bytes: Vec<u8>,
    records: Vec<Record>,
    /// Where each commit point ends in the file, and how many of the records
    /// lie before it.
    commits: Vec<(usize, usize)>,
    /// Where each segment and digest ends. A commit writes them after its
    /// marker; they hold nothing of the user's, and recovery may keep them
    /// or cut them.
    derived: Vec<usize>,
}

impl Whole {
    /// `commit` is the block that ends a transaction, or `None` where every
    /// record is its own commit.
    fn read(spec: FormatSpec, bytes: Vec<u8>, commit: Option<u32>) -> varlit::Result<Self> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("whole");
        std::fs::write(&path, &bytes)?;
        let file = VarlitFile::open_readonly(spec, &path)?;
        let (records, entries) = records(&file)?;
        let (mut commits, mut derived) = (Vec::new(), Vec::new());
        let mut seen = 0;
        for entry in &entries {
            seen += usize::from(is_users(entry));
            let logical = entry.physical_end();
            let end = match file.anchor_layout() {
                Some(layout) => layout.physical_end(logical).expect("inside the log"),
                None => logical,
            } as usize;
            if commit.is_none_or(|id| id == entry.block_id()) {
                commits.push((end, seen));
            } else if [SEGMENT_BLOCK_ID, OPEN_DIGEST_BLOCK_ID].contains(&entry.block_id()) {
                derived.push(end);
            }
        }
        assert!(commits.len() > 3, "{} commits", commits.len());
        Ok(Self {
            bytes,
            records,
            commits,
            derived,
        })
    }

    /// The cuts to try, from the second-newest commit's end.
    fn cuts(&self) -> std::ops::Range<usize> {
        self.commits[self.commits.len() - 2].0..self.bytes.len()
    }

    /// Where the newest commit at or before `cut` ends, and what it covers.
    fn committed(&self, cut: usize) -> (usize, &[Record]) {
        let (end, count) = *self
            .commits
            .iter()
            .rfind(|(end, _)| *end <= cut)
            .expect("the cuts start at a commit");
        (end, &self.records[..count])
    }
}

type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;

/// Cuts the file at every length and requires each writer route in `routes`
/// to recover what was committed, continue, and reopen. Read-only opens show
/// the same records and leave the file.
fn recovers_every_cut<T: VarlitBlock>(
    spec: FormatSpec,
    whole: &Whole,
    routes: &[(&str, Open)],
    next: &T,
) -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path: PathBuf = dir.path().join("cut");
    let mut continued: Vec<Vec<u8>> = Vec::new();
    for cut in whole.cuts() {
        let torn = &whole.bytes[..cut];
        let (end, committed) = whole.committed(cut);
        std::fs::write(&path, torn)?;
        match VarlitFile::open_readonly(spec, &path) {
            Ok(file) => assert_eq!(records(&file)?.0, committed, "cut at {cut}: readonly"),
            // A reader cannot tell such a record from one still being
            // written (`docs/known-limitations.md`).
            Err(Error::CorruptTail { .. })
                if !matches!(
                    spec.commit_policy(),
                    CommitPolicy::TransactionMarker(_) | CommitPolicy::RecordFooter
                ) => {}
            Err(error) => panic!("cut at {cut}: readonly: {error:?}"),
        }
        assert_eq!(std::fs::read(&path)?, torn, "cut at {cut}: a reader wrote");

        for (route, open) in routes {
            std::fs::write(&path, torn)?;
            let mut file = open(spec, &path)
                .unwrap_or_else(|error| panic!("cut at {cut}: {route}: {error:?}"));
            assert_eq!(records(&file)?.0, committed, "cut at {cut}: {route}");
            let kept = std::fs::metadata(&path)?.len() as usize;
            assert!(
                kept == end || (end < kept && kept <= cut && whole.derived.contains(&kept)),
                "cut at {cut}: {route} kept {kept} bytes, the newest commit ends at {end}"
            );
            // What a recovery leaves is continued once: the cuts inside one
            // record leave the same bytes.
            let recovered = std::fs::read(&path)?;
            if continued.contains(&recovered) {
                continue;
            }
            continued.push(recovered);
            file.push(next)?;
            if matches!(spec.commit_policy(), CommitPolicy::TransactionMarker(_)) {
                file.commit_durable()?;
            } else {
                file.sync()?;
            }
            drop(file);

            let file = VarlitFile::open_readonly(spec, &path)?;
            let (mut after, _) = records(&file)?;
            let last = after.pop().expect("the record appended");
            assert_eq!(last.0, T::ID, "cut at {cut}: {route}");
            assert_eq!(after, committed, "cut at {cut}: {route}, continued");
            file.verify_all()?;
        }
    }
    Ok(())
}

const OPEN: (&str, Open) = ("open", |spec, path| VarlitFile::open(spec, path));
/// A recovery open cuts an incomplete record where the format asks for it;
/// a declaration may add that to files it already has.
const RECOVER: (&str, Open) = ("recover", |spec, path| {
    VarlitFile::open_recover(
        spec.with_recovery_policy(RecoveryPolicy::TruncateTail),
        path,
    )
});

macro_rules! transaction_log {
    ($test:ident, $directory:literal, $name:expr, $spec:expr, $next:expr) => {
        #[test]
        fn $test() -> varlit::Result<()> {
            let spec = $spec;
            let whole = Whole::read(spec, released($directory, $name), Some(COMMIT_BLOCK_ID))?;
            recovers_every_cut(spec, &whole, &[OPEN, RECOVER], &$next)
        }
    };
}

transaction_log!(
    a_0_12_1_transaction_log_is_recovered_at_every_cut,
    "v0.12.1",
    v0_12_1::txn::NAME,
    v0_12_1::txn::Compat::spec(),
    v0_12_1::txn::point(1_000)
);
transaction_log!(
    a_0_12_1_log_with_header_tails_is_recovered_at_every_cut,
    "v0.12.1",
    v0_12_1::header::NAME,
    v0_12_1::header::Compat::spec(),
    v0_12_1::header::point(1_000)
);
transaction_log!(
    a_0_13_7_single_barrier_log_is_recovered_at_every_cut,
    "v0.13.7",
    v0_13_7::barrier::NAME,
    v0_13_7::barrier::Compat::spec(),
    v0_13_7::barrier::entry(1_000)
);
transaction_log!(
    a_0_13_7_transaction_log_is_recovered_at_every_cut,
    "v0.13.7",
    v0_13_7::marker::NAME,
    v0_13_7::marker::Compat::spec(),
    v0_13_7::marker::entry(1_000)
);
transaction_log!(
    a_0_13_8_log_with_digests_segments_and_anchors_is_recovered_at_every_cut,
    "v0.13.8",
    v0_13_8::digest::NAME,
    v0_13_8::digest::spec(),
    v0_13_8::digest::Tick { at: 1_000 }
);
transaction_log!(
    a_0_13_8_log_with_a_chunked_record_is_recovered_at_every_cut,
    "v0.13.8",
    v0_13_8::chunked::NAME,
    v0_13_8::chunked::spec(),
    v0_13_8::chunked::blob(5)
);
#[cfg(feature = "compression-zstd")]
transaction_log!(
    a_0_13_8_compressed_log_is_recovered_at_every_cut,
    "v0.13.8",
    v0_13_8::packed::NAME,
    v0_13_8::packed::spec(),
    v0_13_8::packed::text(30)
);

/// Without a transaction marker every whole record counts. A recovery open
/// cuts the one that is not, and only a recovery open: the others refuse the
/// file and leave it.
#[test]
fn a_0_12_1_log_without_markers_is_recovered_at_every_cut() -> varlit::Result<()> {
    use v0_12_1::{checkpoint, footer, plain};
    fn check<T: VarlitBlock>(spec: FormatSpec, name: &str, next: &T) -> varlit::Result<()> {
        let whole = Whole::read(spec, released("v0.12.1", name), None)?;
        recovers_every_cut(
            spec.with_recovery_policy(RecoveryPolicy::TruncateTail),
            &whole,
            &[RECOVER],
            next,
        )?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cut");
        let strict = spec.with_recovery_policy(RecoveryPolicy::Strict);
        for cut in whole.cuts() {
            let torn = &whole.bytes[..cut];
            if whole.committed(cut).0 == cut {
                continue;
            }
            std::fs::write(&path, torn)?;
            for (route, result) in [
                ("open", VarlitFile::open(spec, &path).map(drop)),
                (
                    "strict recover",
                    VarlitFile::open_recover(strict, &path).map(drop),
                ),
            ] {
                assert!(
                    matches!(result, Err(Error::CorruptTail { .. })),
                    "{name} cut at {cut}: {route}: {result:?}"
                );
                assert_eq!(std::fs::read(&path)?, torn, "{name} {cut}: {route} wrote");
            }
        }
        Ok(())
    }
    check(plain::Compat::spec(), plain::NAME, &plain::point(1_000))?;
    check(footer::Compat::spec(), footer::NAME, &footer::point(1_000))?;
    check(
        checkpoint::Compat::spec(),
        checkpoint::NAME,
        &checkpoint::point(1_000),
    )
}

/// A stream keeps every sync whose marker is whole and cuts the rest. The
/// last sync's end is written into the header after its barrier; a crash
/// before that leaves the slot of the sync before, which is what a slot that
/// fails its checksum falls back to. With the newest end in place, a file
/// shorter than it has lost acknowledged records and is refused.
#[test]
#[allow(deprecated)] // recovers a file of the deprecated stream handles
fn a_0_13_8_stream_is_recovered_at_every_cut() -> varlit::Result<()> {
    use v0_13_8::stream::{NAME, Note, spec};
    use varlit::{StreamOptions, VarlitStreamReader, VarlitStreamWriter};
    let mut whole = Whole::read(spec(), released("v0.13.8", NAME), Some(SYNC_BLOCK_ID))?;
    let syncs = whole.commits.len();
    let (last, before) = (whole.commits[syncs - 1].0, whole.commits[syncs - 2].0);
    // The record the release flushed after its last sync.
    assert!(last < whole.bytes.len());
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cut");
    let open = |path: &Path| VarlitStreamWriter::open(spec(), path, StreamOptions::default());

    for cut in before..last {
        let torn = &whole.bytes[..cut];
        std::fs::write(&path, torn)?;
        let result = open(&path).map(drop);
        assert!(
            matches!(result, Err(Error::CorruptTail { .. })),
            "cut at {cut}: {result:?}"
        );
        assert_eq!(std::fs::read(&path)?, torn, "cut at {cut}: a refusal wrote");
    }

    let slots = published_end::slots_at(&whole.bytes).expect("a stream publishes its end");
    let end = |at: usize| u64::from_le_bytes(whole.bytes[at..at + 8].try_into().unwrap());
    let newest = if end(slots) > end(slots + 24) {
        slots
    } else {
        slots + 24
    };
    whole.bytes[newest + 20] ^= 1;
    for cut in before..=whole.bytes.len() {
        let (end, committed) = whole.committed(cut);
        std::fs::write(&path, &whole.bytes[..cut])?;
        let mut writer = open(&path).unwrap_or_else(|error| panic!("cut at {cut}: {error:?}"));
        assert_eq!(std::fs::metadata(&path)?.len(), end as u64, "cut at {cut}");
        writer.push_info(&Note { after: 1_000 })?;
        writer.sync()?;
        drop(writer);
        let reader = VarlitStreamReader::open(spec(), &path, StreamOptions::default())?;
        reader.verify_all()?;
        let (mut after, _) = records(&VarlitFile::open_readonly(spec(), &path)?)?;
        assert_eq!(after.pop().expect("the note").0, Note::ID, "cut at {cut}");
        assert_eq!(after, committed, "cut at {cut}");
    }
    Ok(())
}

/// The log records a matrix file ends in, cut short. A recovery open cuts
/// the torn one; every cell and keyed value stays, because no publication
/// depends on a log record of the append log.
#[test]
fn a_released_matrix_file_is_recovered_at_every_cut_of_its_log() -> varlit::Result<()> {
    use v0_13_7::matrix;
    use v0_13_8::mixed;
    let spec = matrix::Compat::spec();
    let whole = Whole::read(spec, released("v0.13.7", matrix::NAME), None)?;
    recovers_every_cut(spec, &whole, &[RECOVER], &matrix::Note { at: 1_000 })?;
    recovered_values(spec, &whole, |file| {
        let mut cell = matrix::Cell::empty();
        for row in (0..matrix::ROWS).filter(|row| matrix::written(*row)) {
            for col in 0..matrix::COLS {
                file.read_matrix_cell(MatrixKey::new(row, col), &mut cell)?;
                assert_eq!(cell.value, matrix::value(row, col, 1), "{row} {col}");
            }
        }
        Ok(())
    })?;

    let spec = mixed::spec();
    let holes = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/v0.13.1-structures")
        .join(format!("{}.holes", mixed::NAME));
    let bytes = v0_13_8::with_holes(&std::fs::read(holes)?);
    let whole = Whole::read(spec, bytes, None)?;
    recovers_every_cut(spec, &whole, &[RECOVER], &mixed::Step { step: 1_000 })?;
    recovered_values(spec, &whole, |file| {
        let (mut field, mut list) = (mixed::Field::empty(), mixed::Particles::empty());
        for cell in 0..mixed::CELLS {
            file.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
            assert_eq!(field.rho, mixed::rho(cell, mixed::STEPS - 1), "{cell}");
            let found = file.get_keyed(&cell, &mut list)?;
            assert_eq!(found, cell != mixed::REMOVED, "{cell}");
            if found {
                assert_eq!(list, mixed::particles(cell, mixed::STEPS - 1), "{cell}");
            }
        }
        Ok(())
    })
}

/// Runs `check` on the file a recovery of each cut leaves.
fn recovered_values(
    spec: FormatSpec,
    whole: &Whole,
    check: impl Fn(&VarlitFile) -> varlit::Result<()>,
) -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cut");
    for cut in whole.cuts() {
        std::fs::write(&path, &whole.bytes[..cut])?;
        let file = RECOVER.1(spec, &path)?;
        check(&file)?;
    }
    Ok(())
}

/// `docs/durability-model.md`, Crash and reopen: in a file whose log is a
/// region, a damaged record before the length the ring header records is
/// refused on every route and nothing is cut. A file one byte shorter than
/// that length has such a record at its end. No crash leaves it (every byte
/// was under a barrier); a copy cut short does.
#[test]
fn a_published_storage_record_cut_short_is_refused() -> varlit::Result<()> {
    use v0_13_8::mixed;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("mixed");
    mixed::write(&path)?;
    let bytes = std::fs::read(&path)?;
    let recorded = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, magic)| *magic == b"VRNG")
        .map(|(at, _)| u64::from_le_bytes(bytes[at + 76..at + 84].try_into().unwrap()));
    assert_eq!(
        recorded.max(),
        Some(bytes.len() as u64),
        "the length recorded"
    );
    let torn = &bytes[..bytes.len() - 1];
    let readonly: (&str, Open) = ("readonly", |spec, path| {
        VarlitFile::open_readonly(spec, path)
    });
    for (route, open) in [readonly, OPEN, RECOVER] {
        std::fs::write(&path, torn)?;
        let result = open(mixed::spec(), &path).map(|file| file.matrix_generation());
        assert!(result.is_err(), "{route}: opened at generation {result:?}");
        assert!(std::fs::read(&path)? == torn, "{route} wrote to the file");
    }
    Ok(())
}

/// The ring of a 0.13 release does not say how long the file was when it was
/// acknowledged. Damage to the header of storage in use is told from a torn
/// append by what follows it, and no open cuts there.
#[test]
fn damage_to_a_storage_header_of_a_released_file_cuts_nothing() -> varlit::Result<()> {
    use v0_13_7::matrix;
    use v0_13_8::mixed;
    let holes = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/v0.13.1-structures")
        .join(format!("{}.holes", mixed::NAME));
    let files = [
        (matrix::Compat::spec(), released("v0.13.7", matrix::NAME)),
        (mixed::spec(), v0_13_8::with_holes(&std::fs::read(holes)?)),
    ];
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("damaged");
    for (spec, bytes) in files {
        let storage: Vec<usize> = (0..bytes.len() - 32)
            .filter(|&at| {
                bytes[at..].starts_with(&[0xF3, 0xFF, 0xFF, 0xFF])
                    && bytes[at + 5..at + 8] == [0, 0, 0xC0]
            })
            .collect();
        assert!(storage.len() > 1, "{storage:?}");
        for start in storage {
            for at in start + 8..start + 28 {
                let mut damaged = bytes.clone();
                damaged[at] ^= 0x40;
                for (route, open) in [OPEN, RECOVER] {
                    std::fs::write(&path, &damaged)?;
                    let opened = open(spec, &path).map(drop);
                    assert!(
                        std::fs::metadata(&path)?.len() >= bytes.len() as u64,
                        "{route} cut the file at byte {} of the header at {start}: {opened:?}",
                        at - start
                    );
                }
            }
        }
    }
    Ok(())
}
