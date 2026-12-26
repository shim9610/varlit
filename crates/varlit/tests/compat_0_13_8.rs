//! Files written by varlit 0.13.8 and 0.13.1 are read and continued by this
//! build.
//!
//! The files were written by the published crates from the declarations in
//! `support/compat_0_13_8.rs`, by the generators in
//! `fixtures/v0.13.8/README.md` and `fixtures/v0.13.1-structures/README.md`.
//! Each holds structures no other released fixture does: a stream, anchors,
//! open digests, index segments, header slots, dead records, a chunked
//! record, compressed records, a grown matrix whose last publication lies in
//! an index, a matrix sharing its ring with keyed storage, and a published
//! end older than the commits after it. Every value expected here comes from
//! the generator's functions. Every open route reads all of them, then this
//! build's writer appends to a copy, which reopens with the old values and
//! the new.

#[path = "support/compat_0_13_8.rs"]
mod formats;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use formats::{chunked, digest, grown, mixed, replaced, stream};
use varlit::__private::{OPEN_DIGEST_BLOCK_ID, SEGMENT_BLOCK_ID};
use varlit::{
    Error, FormatSpec, MatrixKey, RecordIndexEntry, VarlitBlock, VarlitEmpty, VarlitFile,
};

const V8: &str = "v0.13.8";
const V1: &str = "v0.13.1-structures";

/// The bytes the release wrote.
fn released(version: &str, name: &str) -> Vec<u8> {
    let at = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(version);
    match std::fs::read(at.join(format!("{name}.varlit"))) {
        Ok(bytes) => bytes,
        Err(_) => formats::with_holes(
            &std::fs::read(at.join(format!("{name}.holes"))).expect("read the fixture"),
        ),
    }
}

/// A file of its own holding `bytes`.
fn placed(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("write the copy");
    path
}

fn count(bytes: &[u8], magic: &[u8]) -> usize {
    bytes.windows(magic.len()).filter(|at| *at == magic).count()
}

type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;

/// The opens that read the log, or an anchor and the log after it.
const READERS: [(&str, Open); 6] = [
    ("readonly", |spec, path| {
        VarlitFile::open_readonly(spec, path)
    }),
    ("readonly scan", |spec, path| {
        VarlitFile::open_readonly_scan(spec, path)
    }),
    ("readonly with scratch", |spec, path| {
        VarlitFile::open_readonly_with_scratch(spec, path, &mut Vec::new())
    }),
    ("readonly without directory", |spec, path| {
        VarlitFile::open_readonly_without_directory(spec, path, &mut Vec::new())
    }),
    ("readonly lazy or scan", |spec, path| {
        VarlitFile::open_readonly_lazy_or_scan(spec, path)
    }),
    ("reader", |spec, path| {
        Ok(spec.open_reader(path)?.into_inner())
    }),
];

const WRITERS: [(&str, Open); 5] = [
    ("open", |spec, path| VarlitFile::open(spec, path)),
    ("scan", |spec, path| VarlitFile::open_scan(spec, path)),
    ("with scratch", |spec, path| {
        VarlitFile::open_with_scratch(spec, path, &mut Vec::new())
    }),
    ("recover", |spec, path| VarlitFile::open_recover(spec, path)),
    ("writer", |spec, path| {
        Ok(spec.open_writer(path)?.into_inner())
    }),
];

/// The open that reads the summary a commit left, and nothing else.
const LAZY: (&str, Open) = ("readonly lazy", |spec, path| {
    VarlitFile::open_readonly_lazy(spec, path)
});

/// Opens `bytes` by every route and hands the file to `check`. A read-only
/// open must leave the bytes as they are.
fn by_every_route(
    spec: FormatSpec,
    bytes: &[u8],
    readers: &[(&str, Open)],
    mut check: impl FnMut(&VarlitFile, &str) -> varlit::Result<()>,
) -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    for (route, open) in readers {
        let path = placed(&dir, "read", bytes);
        let file = open(spec, &path).unwrap_or_else(|error| panic!("{route}: {error:?}"));
        check(&file, route)?;
        file.verify_all()
            .unwrap_or_else(|error| panic!("{route}: verify_all: {error:?}"));
        drop(file);
        assert_eq!(std::fs::read(&path)?, bytes, "{route} wrote to the file");
    }
    for (route, open) in WRITERS {
        let path = placed(&dir, "written", bytes);
        let file = open(spec, &path).unwrap_or_else(|error| panic!("{route}: {error:?}"));
        check(&file, route)?;
        file.verify_all()
            .unwrap_or_else(|error| panic!("{route}: verify_all: {error:?}"));
        drop(file);
        // What a writer's open and release change is not the values.
        let file = VarlitFile::open_readonly(spec, &path)?;
        check(&file, &format!("after {route}"))?;
        file.verify_all()?;
    }
    Ok(())
}

/// Every record of the log, in order.
fn entries(file: &VarlitFile) -> varlit::Result<Vec<RecordIndexEntry>> {
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer)?;
    let mut all = Vec::new();
    while let Some(entry) = map.advance()? {
        all.push(entry);
    }
    Ok(all)
}

/// Every record of block `T`, in order.
fn blocks<T: VarlitBlock + VarlitEmpty>(file: &VarlitFile) -> varlit::Result<Vec<T>> {
    let mut scratch = Vec::new();
    entries(file)?
        .iter()
        .filter(|entry| entry.block_id() == T::ID)
        .map(|entry| {
            let mut out = T::empty();
            file.decode_block_into(entry, &mut scratch, &mut out)?;
            Ok(out)
        })
        .collect()
}

#[test]
fn the_declarations_hash_as_the_releases_hashed_them() {
    // 0.13.1 and 0.13.8 printed the same hash for each.
    for (spec, hash) in [
        (stream::spec(), 0x833b_2d48_9997_420e),
        (digest::spec(), 0x9ff9_1702_fd3b_ddfb),
        (chunked::spec(), 0x7804_414d_ad3b_9171),
        (grown::spec(), 0x03d1_fa31_a6ea_0ec3),
        (mixed::spec(), 0xc662_2f8c_22ae_0def),
        (replaced::spec(), 0x785c_3e8f_3824_4c83),
    ] {
        assert_eq!(spec.schema_hash(), hash, "{:?}", spec.magic());
        assert_eq!(spec.computed_schema_hash(), hash, "{:?}", spec.magic());
    }
    #[cfg(feature = "compression-zstd")]
    assert_eq!(formats::packed::spec().schema_hash(), 0xcb95_0b4c_80b4_8439);
}

// ---------------------------------------------------------------------------
// Stream
// ---------------------------------------------------------------------------

mod stream_file {
    #![allow(deprecated)] // reads a file of the deprecated stream handles

    use super::*;
    use stream::{Compat, Note, User};
    use varlit::{StreamOptions, VarlitStreamReader, VarlitStreamWriter};

    /// The native format `docs/migration-guide.md` tells a stream file to be
    /// converted into: the same blocks under linked commits.
    mod converted {
        ::varlit::varlit_format! {
            pub format Converted {
                magic: b"C0138CNV";
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: crc32_with_header;
                commit: transaction_marker(explicit, linked);
                blocks {
                    variable User(id = 1, key = [id]) {
                        id: u64,
                        name: Vec<u8>,
                    }
                    fixed Note(id = 2) {
                        after: u64,
                    }
                }
            }
        }
    }

    fn users(count: u64) -> Vec<User> {
        (0..count).map(stream::user).collect()
    }

    fn notes() -> Vec<u64> {
        (0..stream::USERS).filter(|id| id % 10 == 9).collect()
    }

    fn check(path: &Path, count: u64) -> varlit::Result<()> {
        let reader = VarlitStreamReader::open(stream::spec(), path, StreamOptions::default())?;
        let (mut user, mut got) = (User::empty(), Vec::new());
        let mut all = reader.blocks::<User>()?;
        while all.next_into(&mut user)? {
            got.push(user.clone());
        }
        assert_eq!(got, users(count));
        let (mut note, mut got) = (Note::empty(), Vec::new());
        let mut all = reader.blocks::<Note>()?;
        while all.next_into(&mut note)? {
            got.push(note.after);
        }
        assert_eq!(got, notes());
        let deletes = reader
            .events()?
            .filter(|event| {
                event
                    .as_ref()
                    .is_ok_and(|event| event.block_id == varlit::__private::TOMBSTONE_BLOCK_ID)
            })
            .count();
        assert_eq!(deletes, stream::DELETED.len());
        reader.verify_all()?;
        Ok(())
    }

    /// The record the release flushed after its last sync is in the file and
    /// no reader shows it; the next writer cuts it and continues.
    #[test]
    fn a_released_stream_is_read_and_continued() -> varlit::Result<()> {
        let bytes = released(V8, stream::NAME);
        assert_eq!(count(&bytes, b"VANC"), 3, "anchors in the fixture");
        let unsynced = stream::user(stream::USERS).name;
        assert_eq!(count(&bytes, &unsynced), 1, "the unsynced record");
        let dir = tempfile::tempdir()?;
        let path = placed(&dir, "stream", &bytes);
        check(&path, stream::USERS)?;
        assert_eq!(std::fs::read(&path)?, bytes, "a reader wrote to the file");

        {
            let mut writer =
                VarlitStreamWriter::open(stream::spec(), &path, StreamOptions::default())?;
            // Enough records to pass two more anchors.
            for id in stream::USERS..2 * stream::USERS {
                writer.push_info(&stream::user(id))?;
            }
            writer.sync()?;
        }
        check(&path, 2 * stream::USERS)?;
        assert!(count(&std::fs::read(&path)?, b"VANC") >= 5);
        Ok(())
    }

    #[test]
    fn a_released_stream_is_read_by_native_handles() -> varlit::Result<()> {
        let bytes = released(V8, stream::NAME);
        let dir = tempfile::tempdir()?;
        for (route, open) in READERS {
            let path = placed(&dir, "read", &bytes);
            let file = open(stream::spec(), &path)?;
            assert_eq!(blocks::<User>(&file)?, users(stream::USERS), "{route}");
            let after: Vec<u64> = blocks::<Note>(&file)?.iter().map(|n| n.after).collect();
            assert_eq!(after, notes(), "{route}");
            file.verify_all()?;
            drop(file);
            assert_eq!(std::fs::read(&path)?, bytes, "{route} wrote to the file");
        }
        assert_eq!(Compat::spec().schema_hash(), stream::spec().schema_hash());
        Ok(())
    }

    #[test]
    fn a_released_stream_converts_into_a_native_file() -> varlit::Result<()> {
        let bytes = released(V8, stream::NAME);
        let dir = tempfile::tempdir()?;
        let source = placed(&dir, "stream", &bytes);
        let target = dir.path().join("native");
        let report = VarlitFile::convert_from_stream(
            stream::spec(),
            &source,
            converted::Converted::spec(),
            &target,
            &mut Vec::new(),
        )?;
        let deleted = stream::DELETED.len() as u64;
        assert_eq!(
            (report.records, report.tombstones),
            (stream::USERS + notes().len() as u64, deleted)
        );
        assert_eq!(std::fs::read(&source)?, bytes, "the source changed");
        let reader = converted::Converted::spec().open_reader(&target)?;
        reader.verify_all()?;
        let live = reader.keyed_blocks::<converted::User>()?;
        assert_eq!(live.len() as u64, stream::USERS - deleted);
        let mut out = converted::User::empty();
        for id in 0..=stream::USERS {
            let kept = id < stream::USERS && !stream::DELETED.contains(&id);
            assert_eq!(live.get(&id, &mut out)?, kept, "user {id}");
            if kept {
                assert_eq!(out.name, stream::user(id).name, "user {id}");
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------

fn header_block<T: VarlitBlock + VarlitEmpty>(file: &VarlitFile) -> varlit::Result<Option<T>> {
    let mut out = T::empty();
    Ok(file.read_header_block(&mut out)?.then_some(out))
}

/// Checks the log of `digest` with `records` ticks and entries, whose region
/// holds `mark`.
fn check_digest(file: &VarlitFile, records: u64, mark: u64, route: &str) -> varlit::Result<()> {
    use digest::{Entry, Tick, Watermark};
    let ticks: Vec<u64> = blocks::<Tick>(file)?.iter().map(|tick| tick.at).collect();
    assert_eq!(ticks, (0..records).collect::<Vec<_>>(), "{route}: ticks");
    let all: Vec<Entry> = (0..records).map(digest::entry).collect();
    assert_eq!(blocks::<Entry>(file)?, all, "{route}: entries");
    assert_eq!(
        header_block::<Watermark>(file)?,
        Some(digest::watermark(mark)),
        "{route}: header region"
    );
    let dead: Vec<u64> = entries(file)?
        .iter()
        .filter(|entry| entry.block_id() == Tick::ID)
        .zip(0..)
        .filter(|(entry, _)| entry.is_dead())
        .map(|(_, at)| at)
        .collect();
    assert_eq!(dead, digest::DEAD, "{route}: dead records");
    Ok(())
}

const DIGEST_RECORDS: u64 = digest::TRANSACTIONS * digest::PER_TRANSACTION;

/// The value a key has once the records in `written` and the delete after
/// the release's own are applied.
fn newest_entries(records: u64) -> HashMap<u64, digest::Entry> {
    let mut newest = HashMap::new();
    for n in 0..DIGEST_RECORDS {
        newest.insert(n % digest::KEYS, digest::entry(n));
    }
    newest.remove(&digest::DELETED);
    for n in DIGEST_RECORDS..records {
        newest.insert(n % digest::KEYS, digest::entry(n));
    }
    newest
}

fn check_newest_entries(file: &VarlitFile, records: u64) -> varlit::Result<()> {
    let expected = newest_entries(records);
    let live = file.keyed_blocks::<digest::Entry>()?;
    assert_eq!(live.len(), expected.len());
    let mut out = digest::Entry::empty();
    for (key, entry) in &expected {
        assert!(live.get(key, &mut out)?, "key {key}");
        assert_eq!(out, *entry, "key {key}");
    }
    Ok(())
}

#[test]
fn a_log_with_digests_segments_and_anchors_is_read_and_continued() -> varlit::Result<()> {
    let bytes = released(V8, digest::NAME);
    assert!(count(&bytes, b"VANC") >= 8, "anchors in the fixture");
    let last = digest::TRANSACTIONS - 1;
    let mut readers = READERS.to_vec();
    readers.push(LAZY);
    by_every_route(digest::spec(), &bytes, &readers, |file, route| {
        let internal = |id| {
            let of_id = |entry: &&RecordIndexEntry| entry.block_id() == id;
            Ok::<_, Error>(entries(file)?.iter().filter(of_id).count() as u64)
        };
        // One of each at every commit, the delete's included.
        assert_eq!(internal(OPEN_DIGEST_BLOCK_ID)?, digest::TRANSACTIONS + 1);
        assert_eq!(internal(SEGMENT_BLOCK_ID)?, digest::TRANSACTIONS + 1);
        check_digest(file, DIGEST_RECORDS, last, route)
    })?;

    let dir = tempfile::tempdir()?;
    let path = placed(&dir, "digest", &bytes);
    check_newest_entries(
        &VarlitFile::open_readonly(digest::spec(), &path)?,
        DIGEST_RECORDS,
    )?;
    let more = 2 * DIGEST_RECORDS;
    {
        let mut writer = digest::spec().open_writer(&path)?;
        for n in DIGEST_RECORDS..more {
            writer.push(&digest::Tick { at: n })?;
            writer.push_keyed(&digest::entry(n))?;
            if n % 7 == 6 {
                writer.commit()?;
            }
        }
        writer.commit_durable()?;
        writer.write_header_block(&digest::watermark(99))?;
        writer.close()?;
    }
    let continued = std::fs::read(&path)?;
    assert!(count(&continued, b"VANC") > count(&bytes, b"VANC"));
    by_every_route(digest::spec(), &continued, &readers, |file, route| {
        check_digest(file, more, 99, route)
    })?;
    check_newest_entries(&VarlitFile::open_readonly(digest::spec(), &path)?, more)
}

fn check_chunked(file: &VarlitFile, blobs: u64, route: &str) -> varlit::Result<()> {
    use chunked::{Blob, Origin};
    let all: Vec<Blob> = (0..blobs).map(chunked::blob).collect();
    assert_eq!(blocks::<Blob>(file)?, all, "{route}");
    let chunks: Vec<u64> = entries(file)?
        .iter()
        .filter(|entry| entry.block_id() == Blob::ID)
        .zip(0..)
        .filter(|(entry, _)| entry.is_chunked())
        .map(|(_, n)| n)
        .collect();
    assert_eq!(chunks, [chunked::LONG], "{route}: chunked records");
    let station = chunked::STATION;
    assert_eq!(header_block::<Origin>(file)?, Some(Origin { station }));
    assert!(file.header_slots_sealed()?, "{route}: the seal");
    Ok(())
}

#[test]
fn a_big_endian_log_with_a_chunked_record_is_read_and_continued() -> varlit::Result<()> {
    let bytes = released(V8, chunked::NAME);
    let mut readers = READERS.to_vec();
    readers.push(LAZY);
    by_every_route(chunked::spec(), &bytes, &readers, |file, route| {
        check_chunked(file, chunked::BLOBS, route)
    })?;

    let dir = tempfile::tempdir()?;
    let path = placed(&dir, "chunked", &bytes);
    let more = chunked::BLOBS + 5;
    {
        let mut writer = chunked::spec().open_writer(&path)?;
        // The region the release sealed takes no more writes.
        let refused = writer.write_header_block(&chunked::Origin { station: 1 });
        assert!(
            matches!(refused, Err(Error::InvalidFormatSpec(_))),
            "{refused:?}"
        );
        for n in chunked::BLOBS..more {
            writer.push(&chunked::blob(n))?;
        }
        writer.commit_durable()?;
        writer.close()?;
    }
    by_every_route(
        chunked::spec(),
        &std::fs::read(&path)?,
        &readers,
        |file, route| check_chunked(file, more, route),
    )
}

#[cfg(feature = "compression-zstd")]
#[test]
fn a_compressed_log_is_read_and_continued() -> varlit::Result<()> {
    use formats::packed::{self, Mark, Text};
    let check = |file: &VarlitFile, texts: u64, route: &str| -> varlit::Result<()> {
        let all: Vec<Text> = (0..texts).map(packed::text).collect();
        assert_eq!(blocks::<Text>(file)?, all, "{route}");
        let marks: Vec<u64> = blocks::<Mark>(file)?.iter().map(|mark| mark.n).collect();
        assert_eq!(marks, (0..texts).collect::<Vec<_>>(), "{route}");
        for (entry, n) in entries(file)?
            .iter()
            .filter(|entry| entry.block_id() == Text::ID)
            .zip(0..)
        {
            assert_eq!(entry.is_chunked(), n == packed::LONG, "{route}: text {n}");
            if n < packed::TEXTS && n != packed::SHORT && n != packed::NOISE {
                let logical = packed::text(n).bytes.len() as u64;
                assert!(entry.is_compressed(), "{route}: text {n}");
                assert!(entry.payload_len() < logical, "{route}: text {n}");
            }
        }
        Ok(())
    };
    let bytes = released(V8, packed::NAME);
    by_every_route(packed::spec(), &bytes, &READERS, |file, route| {
        assert!(file.schema_manifest()?.is_some(), "{route}: manifest");
        check(file, packed::TEXTS, route)
    })?;

    let dir = tempfile::tempdir()?;
    let path = placed(&dir, "packed", &bytes);
    let more = packed::TEXTS + 4;
    {
        let mut writer = packed::spec().open_writer(&path)?;
        for n in packed::TEXTS..more {
            writer.push(&packed::text(n))?;
            writer.push(&Mark { n })?;
        }
        writer.commit_durable()?;
        writer.close()?;
    }
    by_every_route(
        packed::spec(),
        &std::fs::read(&path)?,
        &READERS,
        |file, route| check(file, more, route),
    )
}

/// 0.13.1 and 0.13.2 did not publish what they committed after
/// `replace_fixed`, so the end the header names lies before the last commits
/// (issue #197). A reader stops at the published end; a writer's open
/// publishes what the file holds, and nothing committed is lost.
#[test]
fn commits_after_a_replacement_by_0_13_1_come_back_with_a_writer() -> varlit::Result<()> {
    use replaced::{AFTER, BEFORE, Tick};
    let bytes = released(V1, replaced::NAME);
    let expected = |count: u64| -> Vec<u64> {
        (0..count)
            .map(|at| {
                if at == replaced::REPLACED {
                    replaced::VALUE
                } else {
                    at
                }
            })
            .collect()
    };
    let ticks = |file: &VarlitFile| -> varlit::Result<Vec<u64>> {
        Ok(blocks::<Tick>(file)?.iter().map(|tick| tick.at).collect())
    };
    let dir = tempfile::tempdir()?;
    for (route, open) in READERS {
        let path = placed(&dir, "read", &bytes);
        let file = open(replaced::spec(), &path)?;
        assert_eq!(ticks(&file)?, expected(BEFORE), "{route}");
        file.verify_all()?;
        drop(file);
        assert_eq!(std::fs::read(&path)?, bytes, "{route} wrote to the file");
    }
    for (route, open) in WRITERS {
        let path = placed(&dir, "written", &bytes);
        let mut file = open(replaced::spec(), &path)?;
        assert_eq!(ticks(&file)?, expected(BEFORE + AFTER), "{route}");
        file.push(&Tick { at: BEFORE + AFTER })?;
        file.commit_durable()?;
        drop(file);
        let file = VarlitFile::open_readonly(replaced::spec(), &path)?;
        assert_eq!(ticks(&file)?, expected(BEFORE + AFTER + 1), "after {route}");
        file.verify_all()?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Matrices
// ---------------------------------------------------------------------------

/// The `u16` version four bytes past the first `magic` in `bytes`.
fn version_of(bytes: &[u8], magic: &[u8; 4]) -> u16 {
    let at = bytes
        .windows(4)
        .position(|at| at == magic)
        .expect("the structure is in the file");
    u16::from_le_bytes([bytes[at + 4], bytes[at + 5]])
}

/// The versions the releases wrote, which a file keeps when this build
/// writes to it (`docs/migration-guide.md`): matrix layout 3 and a ring
/// whose frames are checked alone.
fn assert_released_versions(bytes: &[u8]) {
    assert_eq!(version_of(bytes, b"VMTA"), 3, "matrix layout");
    assert_eq!(version_of(bytes, b"VRNG"), 2, "ring");
}

/// Checks the grown matrix, whose rows in `rewritten` hold round 9.
fn check_grown(
    file: &VarlitFile,
    rewritten: &[u64],
    events: &[u64],
    route: &str,
) -> varlit::Result<()> {
    use grown::{COLS, Cell, Event, FAR, ROWS};
    let mut cell = Cell::empty();
    for row in (0..ROWS + 8).chain([FAR - 1, FAR, FAR + 1]) {
        for col in 0..COLS {
            let read = file.read_matrix_cell(MatrixKey::new(row, col), &mut cell);
            let at = format!("{route}: row {row} col {col}");
            let round = if rewritten.contains(&row) { 9 } else { 2 };
            if rewritten.contains(&row) || grown::written(row) {
                read.unwrap_or_else(|error| panic!("{at}: {error:?}"));
                assert_eq!(cell.value, grown::value(row, col, round), "{at}");
            } else {
                assert!(read.is_err(), "{at} was never committed");
            }
        }
    }
    assert!(file.is_matrix_single_committed("finished")?, "{route}");
    for channel in 0..COLS {
        assert_eq!(
            file.is_matrix_channel_committed("threshold", channel)?,
            grown::CHANNELS.contains(&channel),
            "{route}: channel {channel}"
        );
    }
    let mut aux = Vec::new();
    file.read_matrix_aux_into("note", 0, 32, &mut aux)?;
    let mut expected = vec![0; 32];
    expected[3..3 + grown::AUX.len()].copy_from_slice(&grown::AUX);
    assert_eq!(aux, expected, "{route}: aux");
    let logged: Vec<u64> = blocks::<Event>(file)?.iter().map(|at| at.scan).collect();
    assert_eq!(logged, events, "{route}: events");
    assert!(
        file.verify_matrix_metadata()?.findings.is_empty(),
        "{route}: findings"
    );
    Ok(())
}

/// The releases differ in where 0.13.1 and 0.13.2 stage the flags and aux
/// bytes of a matrix (issue #194), so both files are read.
#[test]
fn a_grown_matrix_with_an_index_is_read_and_continued() -> varlit::Result<()> {
    use grown::{COLS, Cell, Event, FAR, ROWS};
    let mut events: Vec<u64> = (0..ROWS).filter(|row| grown::written(*row)).collect();
    for version in [V1, V8] {
        let bytes = released(version, grown::NAME);
        assert_released_versions(&bytes);
        assert_eq!(count(&bytes, b"VOVF"), 1, "overflow region");
        assert!(count(&bytes, b"VIDX") >= 3, "two leaves and their parent");
        by_every_route(grown::spec(), &bytes, &READERS, |file, route| {
            check_grown(file, &[], &events, &format!("{version} {route}"))
        })?;

        // A row of the index, one never written and one past every chunk.
        let dir = tempfile::tempdir()?;
        let path = placed(&dir, "grown", &bytes);
        let rewritten = [ROWS - 1, 5, 3 * FAR];
        {
            let mut writer = grown::spec().open_writer(&path)?;
            for row in rewritten {
                for col in 0..COLS {
                    let value = grown::value(row, col, 9);
                    writer.put_matrix_cell(MatrixKey::new(row, col), &Cell { value })?;
                }
            }
            writer.push(&Event { scan: 3 * FAR })?;
            writer.sync()?;
            writer.close()?;
        }
        let continued = std::fs::read(&path)?;
        assert_released_versions(&continued);
        events.push(3 * FAR);
        by_every_route(grown::spec(), &continued, &READERS, |file, route| {
            let route = format!("{version} continued, {route}");
            check_grown(file, &rewritten, &events, &route)?;
            let mut cell = Cell::empty();
            file.read_matrix_cell(MatrixKey::new(3 * FAR, 1), &mut cell)?;
            assert_eq!(cell.value, grown::value(3 * FAR, 1, 9));
            Ok(())
        })?;
        events.pop();
    }
    Ok(())
}

fn check_mixed(file: &VarlitFile, steps: u64, route: &str) -> varlit::Result<()> {
    use mixed::{CELLS, Field, Particles, REMOVED, Step};
    let (mut field, mut list) = (Field::empty(), Particles::empty());
    for cell in 0..CELLS {
        file.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
        assert_eq!(field.rho, mixed::rho(cell, steps - 1), "{route}: {cell}");
        let found = file.get_keyed::<Particles>(&cell, &mut list)?;
        // Removed by the release; a later step writes it again.
        assert_eq!(found, cell != REMOVED || steps > mixed::STEPS, "{route}");
        if found {
            assert_eq!(list, mixed::particles(cell, steps - 1), "{route}: {cell}");
        }
    }
    let all: Vec<u64> = blocks::<Step>(file)?.iter().map(|step| step.step).collect();
    assert_eq!(all, (0..steps).collect::<Vec<_>>(), "{route}: steps");
    assert!(
        file.verify_matrix_metadata()?.findings.is_empty(),
        "{route}"
    );
    Ok(())
}

/// Every 0.13 release wrote matrix layout version 3. This build reads it and
/// keeps it, where a file it creates may have version 4.
#[test]
fn a_matrix_sharing_its_ring_with_keyed_storage_is_read_and_continued() -> varlit::Result<()> {
    let bytes = released(V1, mixed::NAME);
    assert_released_versions(&bytes);
    assert_eq!(version_of(&bytes, b"VKMT"), 7, "keyed storage");
    by_every_route(mixed::spec(), &bytes, &READERS, |file, route| {
        check_mixed(file, mixed::STEPS, route)
    })?;

    let dir = tempfile::tempdir()?;
    let path = placed(&dir, "mixed", &bytes);
    let more = mixed::STEPS + 12;
    {
        // Enough steps that the ring is put in place and reused.
        let mut writer = mixed::spec().open_writer(&path)?;
        for step in mixed::STEPS..more {
            mixed::step(&mut writer, step)?;
        }
        writer.close()?;
    }
    let continued = std::fs::read(&path)?;
    assert_released_versions(&continued);
    assert_eq!(version_of(&continued, b"VKMT"), 7, "keyed storage");
    by_every_route(mixed::spec(), &continued, &READERS, |file, route| {
        check_mixed(file, more, &format!("continued, {route}"))
    })
}

// ---------------------------------------------------------------------------
// Damage
// ---------------------------------------------------------------------------

/// Damages one payload byte of the first record of block `T` and requires
/// every writer route of a transaction log to refuse the file and leave it.
/// A bare `VCMT` marker proves everything before it, so damage there is
/// never a torn tail (`docs/durability-model.md`).
fn refuses_damage_before_a_commit<T: VarlitBlock>(
    spec: FormatSpec,
    bytes: &[u8],
) -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = placed(&dir, "whole", bytes);
    let file = VarlitFile::open_readonly(spec, &path)?;
    let first = entries(&file)?
        .into_iter()
        .find(|entry| entry.block_id() == T::ID)
        .expect("a record of the block");
    let logical = first.payload_offset();
    let at = match file.anchor_layout() {
        Some(layout) => layout.physical(logical).expect("inside the log"),
        None => logical,
    };
    drop(file);
    let mut damaged = bytes.to_vec();
    damaged[at as usize] ^= 0x10;

    let path = placed(&dir, "damaged", &damaged);
    let read = VarlitFile::open_readonly(spec, &path).and_then(|file| file.verify_all());
    assert!(
        matches!(read, Err(Error::ChecksumMismatch { .. })),
        "{read:?}"
    );
    assert_eq!(std::fs::read(&path)?, damaged, "a reader wrote");
    let recovered = VarlitFile::open_recover(spec, &path).map(drop);
    assert!(
        matches!(recovered, Err(Error::ChecksumMismatch { .. })),
        "{recovered:?}"
    );
    assert_eq!(std::fs::read(&path)?, damaged, "a refusal wrote");
    Ok(())
}

#[test]
fn damage_before_a_released_commit_is_refused_and_left() -> varlit::Result<()> {
    refuses_damage_before_a_commit::<digest::Entry>(digest::spec(), &released(V8, digest::NAME))?;
    refuses_damage_before_a_commit::<chunked::Blob>(chunked::spec(), &released(V8, chunked::NAME))?;
    #[cfg(feature = "compression-zstd")]
    refuses_damage_before_a_commit::<formats::packed::Text>(
        formats::packed::spec(),
        &released(V8, formats::packed::NAME),
    )?;
    refuses_damage_before_a_commit::<replaced::Tick>(
        replaced::spec(),
        &released(V1, replaced::NAME),
    )
}

/// An index page whose CRC32 fails is `InvalidMatrixLayout`
/// (`docs/spec.md`, Publication Indexes) and never an older value.
#[test]
fn a_damaged_index_page_is_refused_and_left() -> varlit::Result<()> {
    use grown::{COLS, Cell, ROWS};
    for version in [V1, V8] {
        let mut damaged = released(version, grown::NAME);
        let pages: Vec<usize> = damaged
            .windows(4)
            .enumerate()
            .filter(|(_, at)| *at == b"VIDX")
            .map(|(at, _)| at)
            .collect();
        for page in pages {
            damaged[page + 40] ^= 1;
        }
        let dir = tempfile::tempdir()?;
        let path = placed(&dir, "index", &damaged);
        let (mut refused, mut cell) = (0, Cell::empty());
        match VarlitFile::open_readonly(grown::spec(), &path) {
            Err(error) => {
                assert!(matches!(error, Error::InvalidMatrixLayout), "{error:?}");
                refused += 1;
            }
            Ok(file) => {
                for row in (0..ROWS).filter(|row| grown::written(*row)) {
                    for col in 0..COLS {
                        match file.read_matrix_cell(MatrixKey::new(row, col), &mut cell) {
                            Ok(()) => assert_eq!(cell.value, grown::value(row, col, 2)),
                            Err(error) => {
                                assert!(matches!(error, Error::InvalidMatrixLayout), "{error:?}");
                                refused += 1;
                            }
                        }
                    }
                }
            }
        }
        assert!(refused > 0, "{version}: no read met the damage");
        assert_eq!(std::fs::read(&path)?, damaged, "{version}: a reader wrote");
    }
    Ok(())
}

/// A matrix metadata record whose CRC32 fails is refused by every open.
#[test]
fn damaged_matrix_metadata_is_refused_and_left() -> varlit::Result<()> {
    for (spec, version, name) in [
        (grown::spec(), V1, grown::NAME),
        (grown::spec(), V8, grown::NAME),
        (mixed::spec(), V1, mixed::NAME),
    ] {
        let mut damaged = released(version, name);
        let at = damaged.windows(4).position(|at| at == b"VMTA").unwrap();
        damaged[at + 16] ^= 1;
        let dir = tempfile::tempdir()?;
        let path = placed(&dir, name, &damaged);
        for (route, open) in READERS.into_iter().chain(WRITERS) {
            let result = open(spec, &path).map(drop);
            assert!(
                matches!(result, Err(Error::InvalidMatrixLayout)),
                "{version} {name}, {route}: {result:?}"
            );
            assert_eq!(std::fs::read(&path)?, damaged, "{route} wrote");
        }
    }
    Ok(())
}
