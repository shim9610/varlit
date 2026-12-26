//! A kill or power loss during the last append leaves that record torn in
//! one of a few shapes, and each shape must be reported as what it is - a torn
//! tail, or a record that fails its checksum - on every open route, rather
//! than as whichever field of the torn bytes happened to be read first.
//!
//! The shapes are those a crash-replay of every system call of a log step
//! produced: the head of a header write lost and its rest kept, the second
//! half of a header write lost, and a payload write that never reached the
//! disk behind a header that did.
//!
//! The formats append their log (`log_storage: linear`); the same shapes at
//! the end of a file whose log is a region are covered by
//! `log_region_torn_tail.rs`.

use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

use varlit::{Error, FormatSpec, RecoveryPolicy, VarlitBlock, VarlitWriter, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "variable")]
struct Event {
    #[varlit(field_id = 1)]
    step: u64,
    #[varlit(field_id = 2)]
    what: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "fixed")]
struct Tick {
    step: u64,
    at: u64,
}

varlit_format! {
    pub struct Log {
        magic: b"TORNLAST";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: linear;
        blocks: [Event, Tick];
    }
}

varlit_format! {
    pub struct Txn {
        magic: b"TORNTXN1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: linear;
        commit: transaction_marker(on_flush);
        blocks: [Event, Tick];
    }
}

const TICKS: u64 = 3;
const RECORD_HEADER_LEN: u64 = 32;
/// Larger than one 64 KiB chunk, so the record is stored chunked and its
/// payload starts with a chunk header an open reads.
const EVENT_BYTES: usize = 70_000;

enum Last {
    Tick,
    Event,
}

/// Writes `TICKS` ticks, then `last`, each flushed (which commits it under a
/// transaction marker) and synced. Returns where `last` starts.
fn write_file(spec: FormatSpec, path: &Path, last: Last) -> varlit::Result<u64> {
    let mut writer = spec.create_writer(path)?;
    for step in 0..TICKS {
        writer.push(&Tick { step, at: step })?;
        writer.flush()?;
        writer.sync()?;
    }
    let start = std::fs::metadata(path)?.len();
    match last {
        Last::Tick => writer.push(&Tick {
            step: TICKS,
            at: TICKS,
        })?,
        Last::Event => writer.push(&Event {
            step: TICKS,
            what: vec![7; EVENT_BYTES],
        })?,
    };
    writer.flush()?;
    writer.sync()?;
    drop(writer);
    Ok(start)
}

fn zero(path: &Path, at: u64, len: u64) -> std::io::Result<()> {
    let mut file = OpenOptions::new().write(true).open(path)?;
    file.seek(SeekFrom::Start(at))?;
    file.write_all(&vec![0; usize::try_from(len).expect("small range")])?;
    file.sync_all()
}

fn truncating(spec: FormatSpec) -> FormatSpec {
    spec.with_recovery_policy(RecoveryPolicy::TruncateTail)
}

/// Every open route on a copy of `path`, so one route's truncation cannot
/// hide what another reports.
struct Outcomes {
    reader: varlit::Result<usize>,
    writer: varlit::Result<usize>,
    recover: varlit::Result<usize>,
    truncate: varlit::Result<(usize, u64)>,
}

fn open_every_way(spec: FormatSpec, path: &Path) -> varlit::Result<Outcomes> {
    let dir = tempfile::tempdir()?;
    let copy = |name: &str| -> varlit::Result<std::path::PathBuf> {
        let to = dir.path().join(name);
        std::fs::copy(path, &to)?;
        Ok(to)
    };
    let reader = spec
        .open_readonly(path)
        .and_then(|file| file.record_count());
    let writer = copy("writer")
        .and_then(|at| spec.open_writer(&at))
        .and_then(|writer| writer.file().record_count());
    let recover = copy("recover")
        .and_then(|at| VarlitWriter::open_recover(spec, &at))
        .and_then(|writer| writer.file().record_count());
    let truncate = copy("truncate").and_then(|at| {
        let count = VarlitWriter::open_recover(truncating(spec), &at)?
            .file()
            .record_count()?;
        Ok((count, std::fs::metadata(&at)?.len()))
    });
    Ok(Outcomes {
        reader,
        writer,
        recover,
        truncate,
    })
}

fn expect_mismatch<T: std::fmt::Debug>(result: varlit::Result<T>, offset: u64, route: &str) {
    match result {
        Err(Error::ChecksumMismatch { offset: at }) if at == offset => {}
        other => panic!("{route}: expected ChecksumMismatch at {offset}, got {other:?}"),
    }
}

#[test]
fn a_lost_head_of_the_last_header_is_a_torn_tail() -> varlit::Result<()> {
    // The header's block, version, flags, sequence and length read back as
    // zeros, its checksum and the payload as written: a header no writer
    // produces, which used to pass as an empty record whose sequence collides
    // with the first one.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let start = write_file(Log::spec(), &path, Last::Tick)?;
    zero(&path, start, 24)?;

    let outcomes = open_every_way(Log::spec(), &path)?;
    assert_eq!(outcomes.reader?, TICKS as usize, "a reader stops before it");
    for (route, result) in [("writer", outcomes.writer), ("recover", outcomes.recover)] {
        match result {
            Err(Error::CorruptTail { offset }) => assert_eq!(offset, start, "{route}"),
            other => panic!("{route}: expected CorruptTail at {start}, got {other:?}"),
        }
    }
    assert_eq!(
        outcomes.truncate?,
        (TICKS as usize, start),
        "truncate_tail cuts it"
    );
    Ok(())
}

#[test]
fn a_lost_payload_of_a_chunked_last_record_is_a_checksum_mismatch() -> varlit::Result<()> {
    // The header reached the disk and the first half of the payload did not:
    // the chunk header an open reads is zeros. That is the same evidence a
    // plain record's failing checksum is, and is reported as it, not as a
    // chunk header without its magic.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let start = write_file(Log::spec(), &path, Last::Event)?;
    zero(&path, start + RECORD_HEADER_LEN, EVENT_BYTES as u64 / 2)?;

    let outcomes = open_every_way(Log::spec(), &path)?;
    expect_mismatch(outcomes.reader, start, "reader");
    expect_mismatch(outcomes.writer, start, "writer");
    expect_mismatch(outcomes.recover, start, "recover");
    expect_mismatch(outcomes.truncate, start, "truncate_tail");
    Ok(())
}

#[test]
fn a_lost_length_of_the_last_header_is_a_checksum_mismatch() -> varlit::Result<()> {
    // The header write kept its first half; the length, checksum and size
    // hint read back as zeros, and the payload was never written. The
    // chunked record of length zero this names used to be refused as a bad
    // compression header.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let start = write_file(Log::spec(), &path, Last::Event)?;
    OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(start + RECORD_HEADER_LEN)?;
    zero(&path, start + 16, 16)?;

    let outcomes = open_every_way(Log::spec(), &path)?;
    expect_mismatch(outcomes.reader, start, "reader");
    expect_mismatch(outcomes.writer, start, "writer");
    expect_mismatch(outcomes.recover, start, "recover");
    expect_mismatch(outcomes.truncate, start, "truncate_tail");
    Ok(())
}

#[test]
fn a_lost_head_of_a_header_inside_the_file_is_damage() -> varlit::Result<()> {
    // The same bytes with records after them are not a tail: the walk does
    // not stop there and hide what follows, and does not take them for a
    // record either.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let start = write_file(Log::spec(), &path, Last::Tick)?;
    let mut writer = Log::spec().open_writer(&path)?;
    writer.push(&Tick { step: 9, at: 9 })?;
    writer.sync()?;
    drop(writer);
    zero(&path, start, 24)?;

    let outcomes = open_every_way(Log::spec(), &path)?;
    expect_mismatch(outcomes.reader, start, "reader");
    expect_mismatch(outcomes.writer, start, "writer");
    expect_mismatch(outcomes.recover, start, "recover");
    expect_mismatch(outcomes.truncate, start, "truncate_tail");
    Ok(())
}

#[test]
fn a_lost_payload_past_the_last_marker_is_cut() -> varlit::Result<()> {
    // Under a transaction marker everything past the latest marker is
    // uncommitted: readers and writers open the committed ticks and
    // `truncate_tail` cuts the torn chunked record. This held before the
    // shapes above were fixed; it is pinned so that reporting a torn record
    // by its checksum does not turn an uncommitted one into an error.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("txn.varlit");
    let start = write_file(Txn::spec(), &path, Last::Event)?;
    // Drop the marker the sync wrote after the event: the crash came first.
    let mut len = [0; 8];
    std::io::Read::read_exact(
        &mut {
            let mut file = std::fs::File::open(&path)?;
            file.seek(SeekFrom::Start(start + 16))?;
            file
        },
        &mut len,
    )?;
    let event_end = start + RECORD_HEADER_LEN + u64::from_le_bytes(len);
    assert!(event_end < std::fs::metadata(&path)?.len());
    OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(event_end)?;
    zero(&path, start + RECORD_HEADER_LEN, EVENT_BYTES as u64 / 2)?;

    let outcomes = open_every_way(Txn::spec(), &path)?;
    let committed = outcomes.reader?;
    // Each tick and the marker that committed it.
    assert_eq!(committed, 2 * TICKS as usize, "the committed ticks open");
    assert_eq!(outcomes.writer?, committed, "writer");
    // A strict recovery refuses any tail, as it does a cut-short one.
    match outcomes.recover {
        Err(Error::CorruptTail { offset }) => assert_eq!(offset, start, "recover"),
        other => panic!("recover: expected CorruptTail at {start}, got {other:?}"),
    }
    assert_eq!(outcomes.truncate?, (committed, start), "truncate_tail");
    Ok(())
}

/// Writes `count` ticks, each its own transaction under `Txn`, and returns
/// where each starts, followed by the end of the file.
fn write_ticks(spec: FormatSpec, path: &Path, count: u64) -> varlit::Result<Vec<u64>> {
    let mut writer = spec.create_writer(path)?;
    let mut starts = Vec::new();
    for step in 0..count {
        starts.push(std::fs::metadata(path)?.len());
        writer.push(&Tick { step, at: step })?;
        writer.flush()?;
        writer.sync()?;
    }
    drop(writer);
    starts.push(std::fs::metadata(path)?.len());
    Ok(starts)
}

/// Every route refuses, and nothing is cut: no route may hide or delete the
/// records after damage that is not a tail.
fn expect_refused_everywhere(spec: FormatSpec, path: &Path) -> varlit::Result<()> {
    let len = std::fs::metadata(path)?.len();
    let outcomes = open_every_way(spec, path)?;
    assert!(outcomes.reader.is_err(), "reader: {:?}", outcomes.reader);
    assert!(outcomes.writer.is_err(), "writer: {:?}", outcomes.writer);
    assert!(outcomes.recover.is_err(), "recover: {:?}", outcomes.recover);
    assert!(
        outcomes.truncate.is_err(),
        "truncate_tail: {:?}",
        outcomes.truncate
    );
    assert_eq!(std::fs::metadata(path)?.len(), len);
    Ok(())
}

#[test]
fn a_zeroed_header_inside_committed_transactions_is_damage() -> varlit::Result<()> {
    // The second of five transactions lost its header; the three after it,
    // markers included, are intact. Past the latest marker the walk has met
    // nothing looks committed, but later markers are: cutting there deleted
    // three committed transactions on a plain writer open.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("txn.varlit");
    let starts = write_ticks(Txn::spec(), &path, 5)?;
    zero(&path, starts[1], RECORD_HEADER_LEN)?;
    expect_refused_everywhere(Txn::spec(), &path)
}

#[test]
fn a_zeroed_footer_inside_committed_transactions_is_damage() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("txn.varlit");
    let starts = write_ticks(Txn::spec(), &path, 5)?;
    // A tick's payload is two u64s; its footer follows.
    zero(&path, starts[1] + RECORD_HEADER_LEN + 16, 8)?;
    expect_refused_everywhere(Txn::spec(), &path)
}

#[test]
fn a_zeroed_transaction_inside_committed_ones_is_damage() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("txn.varlit");
    let starts = write_ticks(Txn::spec(), &path, 5)?;
    zero(&path, starts[1], starts[2] - starts[1])?;
    expect_refused_everywhere(Txn::spec(), &path)
}

#[test]
fn a_zeroed_header_with_records_after_it_is_damage() -> varlit::Result<()> {
    // Zeros a crash leaves run to the end of the file. A zeroed header with
    // whole records after it is a lost page inside the file: readers do not
    // stop there and hide them, and `truncate_tail` does not cut them.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let starts = write_ticks(Log::spec(), &path, 5)?;
    zero(&path, starts[1], RECORD_HEADER_LEN)?;
    expect_refused_everywhere(Log::spec(), &path)
}

#[test]
fn a_length_naming_an_end_past_the_file_with_records_after_it_is_damage() -> varlit::Result<()> {
    // A record that runs past the end of the file is the last append of a
    // crash only when nothing whole follows it. One bit of the second
    // record's length makes it name an end past the file: the records after
    // it, committed ones under a marker, are not cut by any open.
    for spec in [Log::spec(), Txn::spec()] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("f.varlit");
        let starts = write_ticks(spec, &path, 5)?;
        {
            let mut file = OpenOptions::new().write(true).open(&path)?;
            // The payload length is the u64 at byte 16 of the header.
            file.seek(SeekFrom::Start(starts[1] + 16 + 2))?;
            file.write_all(&[1])?;
            file.sync_all()?;
        }
        expect_refused_everywhere(spec, &path)?;
    }
    Ok(())
}

#[test]
fn zeros_to_the_end_of_the_file_are_still_a_torn_tail() -> varlit::Result<()> {
    // The same header with nothing but zeros after it is the crash shape, and
    // is cut, under a transaction marker too. The file header of that crash is
    // the one from before the last sync: once the sync has returned, the
    // header names the transaction durable, and zeros in its place are damage.
    for spec in [Log::spec(), Txn::spec()] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("f.varlit");
        let mut writer = spec.create_writer(&path)?;
        let (mut last, mut before) = (0, Vec::new());
        for step in 0..5 {
            before = std::fs::read(&path)?;
            last = before.len() as u64;
            writer.push(&Tick { step, at: step })?;
            writer.flush()?;
            writer.sync()?;
        }
        drop(writer);
        let len = std::fs::metadata(&path)?.len();
        zero(&path, last, len - last)?;
        if spec.commit_policy().is_transaction_marker() {
            expect_refused_everywhere(spec, &path)?;
        }
        let mut torn = std::fs::read(&path)?;
        torn[..before.len()].copy_from_slice(&before);
        std::fs::write(&path, torn)?;
        let outcomes = open_every_way(spec, &path)?;
        let kept = outcomes.reader?;
        assert!(kept > 0);
        assert_eq!(outcomes.truncate?, (kept, last));
    }
    Ok(())
}

#[test]
fn a_header_of_version_zero_running_past_the_end_is_cut_short() -> varlit::Result<()> {
    // Not the lost head of a last append, whose rest ends at the end of the
    // file: a record that runs past the end, reported as one, as it was
    // before version-zero headers were recognised.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let start = write_file(Log::spec(), &path, Last::Tick)?;
    {
        let mut file = OpenOptions::new().write(true).open(&path)?;
        file.seek(SeekFrom::Start(start + 4))?;
        file.write_all(&[0, 0])?;
        file.seek(SeekFrom::Start(start + 16))?;
        file.write_all(&u64::MAX.to_le_bytes()[..7])?;
        file.sync_all()?;
    }
    let outcomes = open_every_way(Log::spec(), &path)?;
    for (route, result) in [
        ("reader", outcomes.reader),
        ("writer", outcomes.writer),
        ("recover", outcomes.recover),
    ] {
        match result {
            Err(Error::CorruptTail { offset }) => assert_eq!(offset, start, "{route}"),
            other => panic!("{route}: expected CorruptTail at {start}, got {other:?}"),
        }
    }
    assert_eq!(outcomes.truncate?, (TICKS as usize, start));
    Ok(())
}

#[test]
fn a_checksum_mismatch_inside_committed_transactions_is_not_cut() -> varlit::Result<()> {
    // One payload byte of the second of five transactions changed. 0.13.6 cut
    // the file back to the first marker under `truncate_tail` and on writer
    // opens that verify at open, deleting three committed transactions.
    use varlit::{IntegrityVerification, ReadLimits};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("txn.varlit");
    let starts = write_ticks(Txn::spec(), &path, 5)?;
    {
        let mut file = OpenOptions::new().write(true).open(&path)?;
        file.seek(SeekFrom::Start(starts[1] + RECORD_HEADER_LEN + 3))?;
        file.write_all(&[0x5a])?;
        file.sync_all()?;
    }
    let len = std::fs::metadata(&path)?.len();
    let verifying = Txn::spec().with_read_limits(
        ReadLimits::default().with_integrity_verification(IntegrityVerification::AtOpen),
    );
    let at = dir.path().join("writer");
    std::fs::copy(&path, &at)?;
    expect_mismatch(
        verifying.open_writer(&at).map(|_| ()),
        starts[1],
        "writer verifying at open",
    );
    assert_eq!(std::fs::metadata(&at)?.len(), len);
    for spec in [Txn::spec(), truncating(Txn::spec())] {
        let at = dir.path().join("recover");
        std::fs::copy(&path, &at)?;
        expect_mismatch(
            VarlitWriter::open_recover(spec, &at).map(|_| ()),
            starts[1],
            "recover",
        );
        assert_eq!(std::fs::metadata(&at)?.len(), len);
    }
    Ok(())
}

#[test]
fn a_lost_header_whose_payload_reached_the_disk_is_a_torn_tail() -> varlit::Result<()> {
    // The header write of the last append was lost and its payload write was
    // not: zeros, then the rest of that one record. Nothing intact follows,
    // so it is the torn last append, under every commit policy.
    for (spec, last, committed_by_marker) in [
        (Log::spec(), Last::Tick, false),
        (Log::spec(), Last::Event, false),
        (Txn::spec(), Last::Tick, true),
    ] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("f.varlit");
        let start = write_file(spec, &path, last)?;
        if committed_by_marker {
            // Drop the marker that committed it: the crash came first.
            let mut len = [0; 8];
            let mut file = std::fs::File::open(&path)?;
            file.seek(SeekFrom::Start(start + 16))?;
            std::io::Read::read_exact(&mut file, &mut len)?;
            OpenOptions::new()
                .write(true)
                .open(&path)?
                .set_len(start + RECORD_HEADER_LEN + u64::from_le_bytes(len))?;
        }
        zero(&path, start, RECORD_HEADER_LEN)?;
        let outcomes = open_every_way(spec, &path)?;
        let kept = outcomes.reader?;
        assert!(kept > 0);
        let (count, len) = outcomes.truncate?;
        assert_eq!(count, kept);
        assert!(len <= start, "the torn append is cut");
    }
    Ok(())
}

#[test]
fn a_lost_head_of_a_large_last_header_is_a_torn_tail() -> varlit::Result<()> {
    // The lost head takes the length with it, so where the record ends is not
    // known: what tells it from damage is that nothing intact follows.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let start = write_file(Log::spec(), &path, Last::Event)?;
    zero(&path, start, 24)?;
    let outcomes = open_every_way(Log::spec(), &path)?;
    assert_eq!(outcomes.reader?, TICKS as usize);
    for (route, result) in [("writer", outcomes.writer), ("recover", outcomes.recover)] {
        match result {
            Err(Error::CorruptTail { offset }) => assert_eq!(offset, start, "{route}"),
            other => panic!("{route}: expected CorruptTail at {start}, got {other:?}"),
        }
    }
    assert_eq!(outcomes.truncate?, (TICKS as usize, start));
    Ok(())
}

varlit_format! {
    pub struct Footed {
        magic: b"TORNFOOT";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        commit: record_footer;
        blocks: [Event, Tick];
    }
}

/// `Footed` with its log appended, as a 0.13 file's is: with the default
/// storage a `record_footer` log is a region, whose records are committed by
/// the publication that names them and checked against it.
fn footed() -> FormatSpec {
    Footed::spec().with_log_storage(varlit::LogStorage::Linear)
}

/// A tick's payload is two u64s; its footer follows.
const TICK_PAYLOAD_LEN: u64 = 16;
const RECORD_FOOTER_LEN: u64 = 32;

#[test]
fn a_zeroed_footer_of_the_last_record_is_a_torn_tail() -> varlit::Result<()> {
    // Under `record_footer` the footer is the record's commit: a last record
    // whose footer never reached the disk was never committed, and is cut
    // like any torn last append instead of refusing the file.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("footed.varlit");
    let starts = write_ticks(footed(), &path, 4)?;
    let last = starts[3];
    zero(
        &path,
        last + RECORD_HEADER_LEN + TICK_PAYLOAD_LEN,
        RECORD_FOOTER_LEN,
    )?;

    let outcomes = open_every_way(footed(), &path)?;
    assert_eq!(outcomes.reader?, 3, "a reader stops before it");
    for (route, result) in [("writer", outcomes.writer), ("recover", outcomes.recover)] {
        match result {
            Err(Error::CorruptTail { offset }) => assert_eq!(offset, last, "{route}"),
            other => panic!("{route}: expected CorruptTail at {last}, got {other:?}"),
        }
    }
    assert_eq!(outcomes.truncate?, (3, last), "truncate_tail cuts it");
    Ok(())
}

#[test]
fn a_zeroed_footer_with_records_after_it_is_damage() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("footed.varlit");
    let starts = write_ticks(footed(), &path, 5)?;
    zero(
        &path,
        starts[1] + RECORD_HEADER_LEN + TICK_PAYLOAD_LEN,
        RECORD_FOOTER_LEN,
    )?;
    expect_refused_everywhere(footed(), &path)
}

#[test]
fn a_written_but_invalid_last_footer_is_damage() -> varlit::Result<()> {
    // Only a footer that never reached the disk - all zeros - is a torn last
    // append. One whose bytes were written but do not decode (here an
    // unknown flag) is damage, last record or not, and nothing is cut.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("footed.varlit");
    let starts = write_ticks(footed(), &path, 4)?;
    let flags = usize::try_from(starts[3] + RECORD_HEADER_LEN + TICK_PAYLOAD_LEN + 6)
        .expect("test offset fits usize");
    let mut bytes = std::fs::read(&path)?;
    bytes[flags..flags + 2].copy_from_slice(&0x8000u16.to_le_bytes());
    std::fs::write(&path, &bytes)?;

    let outcomes = open_every_way(footed(), &path)?;
    assert!(
        matches!(outcomes.reader, Err(Error::InvalidRecordFooter { .. })),
        "reader: {:?}",
        outcomes.reader
    );
    expect_refused_everywhere(footed(), &path)
}

#[test]
fn a_record_the_limits_refuse_is_not_read_to_classify_its_damage() -> varlit::Result<()> {
    // A header whose flags no writer sets, on a 70,000-byte record: the open
    // used to read the whole payload for its checksum before any read limit
    // was consulted, so a crafted length chose how much it read. With a
    // payload limit below the record, the header's own error stands and the
    // payload is not read; without one, the mismatch is reported as before.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let start = write_file(Log::spec(), &path, Last::Event)?;
    {
        let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
        let mut flags = [0u8; 2];
        file.seek(SeekFrom::Start(start + 6))?;
        std::io::Read::read_exact(&mut file, &mut flags)?;
        flags[1] |= 0x80;
        file.seek(SeekFrom::Start(start + 6))?;
        file.write_all(&flags)?;
        file.sync_all()?;
    }

    let limited = Log::spec()
        .with_read_limits(varlit::ReadLimits::STANDARD.with_max_record_payload_len(1024));
    match limited
        .open_readonly(&path)
        .and_then(|file| file.record_count())
    {
        // The flag is the internal one, which the header check refuses.
        Err(Error::InvalidCanonicalEncoding(_)) => {}
        other => panic!("expected the header's own error, got {other:?}"),
    }
    expect_mismatch(
        Log::spec()
            .open_readonly(&path)
            .and_then(|file| file.record_count()),
        start,
        "unlimited reader",
    );
    Ok(())
}

#[test]
fn a_tail_of_headers_that_only_resemble_records_is_not_searched_without_end() -> varlit::Result<()>
{
    // A lost header, then a run of headers each naming a record that reaches
    // the end of the file, none of them whole. Reading each back costs the
    // rest of the file, so the search for an intact record would cost the
    // square of the tail. It stops once reading back has cost twice the
    // bytes searched (and at least a mebibyte, which this tail's headers
    // exceed many times over); not having shown that nothing intact follows,
    // the open refuses and cuts nothing.
    const HEADERS: u64 = 2048;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let starts = write_ticks(Log::spec(), &path, 3)?;
    let damaged = starts[3];
    // Room after the last header for a payload and a footer of its own.
    let end = damaged + RECORD_HEADER_LEN * (HEADERS + 2) + RECORD_FOOTER_LEN;
    let mut tail = vec![0u8; usize::try_from(end - damaged).expect("small tail")];
    for index in 0..HEADERS {
        let at = RECORD_HEADER_LEN * (index + 1);
        let header_at = damaged + at;
        let payload_len = end - header_at - RECORD_HEADER_LEN - RECORD_FOOTER_LEN;
        let header = &mut tail[usize::try_from(at).expect("small")..][..32];
        header[..4].copy_from_slice(&4u32.to_le_bytes());
        header[4..6].copy_from_slice(&1u16.to_le_bytes());
        header[8..16].copy_from_slice(&(100 + index).to_le_bytes());
        header[16..24].copy_from_slice(&payload_len.to_le_bytes());
        header[24..28].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    }
    OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(&tail)?;
    expect_refused_everywhere(Log::spec(), &path)
}

#[test]
fn a_torn_record_whose_first_bytes_resemble_headers_is_cut_at_any_length() -> varlit::Result<()> {
    // The payload starts with small integers, and a few runs of its first
    // kilobytes read as headers of records that would fit in what reached
    // the disk. Reading those back once spent the whole search allowance of
    // a short tail, and the open refused a torn last append as damage.
    // Whatever length of the torn record reached the disk, recovery cuts it
    // and keeps the rest.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let starts = write_ticks(Log::spec(), &path, TICKS)?;
    let start = *starts.last().expect("the end of the ticks");
    let mut writer = Log::spec().open_writer(&path)?;
    writer.push(&Event {
        step: 1357,
        what: vec![0x4D; 240_064],
    })?;
    writer.flush()?;
    writer.sync()?;
    drop(writer);
    let bytes = std::fs::read(&path)?;
    let torn = dir.path().join("torn.varlit");
    let mut refused = Vec::new();
    // Every 29th length: the lengths once refused were five hundred in a
    // row, and an odd step lands on every alignment.
    for reached in (RECORD_HEADER_LEN..=6_000).step_by(29) {
        let len = usize::try_from(start + reached).expect("small file");
        std::fs::write(&torn, &bytes[..len])?;
        match VarlitWriter::open_recover(truncating(Log::spec()), &torn) {
            Ok(writer) => {
                assert_eq!(writer.file().record_count()?, TICKS as usize);
                drop(writer);
                assert_eq!(std::fs::metadata(&torn)?.len(), start, "{reached} bytes");
            }
            Err(error) => refused.push((reached, error.to_string())),
        }
    }
    assert!(
        refused.is_empty(),
        "{} lengths refused, from {:?} to {:?}",
        refused.len(),
        refused.first(),
        refused.last()
    );
    Ok(())
}

#[test]
fn a_torn_record_of_more_header_like_bytes_than_are_read_back_is_cut() -> varlit::Result<()> {
    // A payload that is one header-shaped run after another, each naming a
    // record that fits in what reached the disk: a table of small integers
    // looks like this. Reading them all back would cost many times the tail,
    // so the search stops; the bytes are the torn record's own, and it is
    // cut as the last append of a crash, as it always was.
    const UNITS: usize = 9_000;
    let mut what = Vec::with_capacity(UNITS * 32);
    for index in 0..UNITS as u64 {
        what.extend_from_slice(&4u32.to_le_bytes());
        what.extend_from_slice(&1u16.to_le_bytes());
        what.extend_from_slice(&0u16.to_le_bytes());
        what.extend_from_slice(&(1_000 + index).to_le_bytes());
        // A length that puts the next "record" on the next run but 63.
        what.extend_from_slice(&1_984u64.to_le_bytes());
        what.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        what.extend_from_slice(&0u32.to_le_bytes());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let starts = write_ticks(Log::spec(), &path, TICKS)?;
    let start = *starts.last().expect("the end of the ticks");
    let mut writer = Log::spec().open_writer(&path)?;
    writer.push(&Event { step: TICKS, what })?;
    writer.flush()?;
    writer.sync()?;
    drop(writer);
    // Most of the record reached the disk, not all of it.
    OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(start + 250_000)?;
    let outcomes = open_every_way(Log::spec(), &path)?;
    for (route, result) in [
        ("reader", outcomes.reader),
        ("writer", outcomes.writer),
        ("recover", outcomes.recover),
    ] {
        match result {
            Err(Error::CorruptTail { offset }) => assert_eq!(offset, start, "{route}"),
            other => panic!("{route}: expected CorruptTail at {start}, got {other:?}"),
        }
    }
    assert_eq!(outcomes.truncate?, (TICKS as usize, start));
    Ok(())
}

/// Rows of (millisecond timestamp, id, count), each a `u64`: an ordinary
/// table, whose bytes read as a record header every few bytes.
fn table(rows: u64) -> Vec<u8> {
    let mut what = Vec::new();
    for row in 0..rows {
        what.extend_from_slice(&(1_766_000_000_000 + row * 17).to_le_bytes());
        what.extend_from_slice(&(row + 1).to_le_bytes());
        what.extend_from_slice(&(100 + row % 900).to_le_bytes());
    }
    what
}

#[test]
fn a_lost_header_before_a_table_of_small_integers_is_a_torn_tail() -> varlit::Result<()> {
    // The header write of the last append was lost and its payload reached
    // the disk. Thousands of runs of that payload read as headers of small
    // records; each was once read back whole, which spent the search's
    // allowance, and every open refused the file as damaged. What follows
    // each of them is not a record, so none is read back.
    for rows in [100, 2_500, 10_000, 40_000] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log.varlit");
        let starts = write_ticks(Log::spec(), &path, TICKS)?;
        let start = *starts.last().expect("the end of the ticks");
        let mut writer = Log::spec().open_writer(&path)?;
        writer.push(&Event {
            step: TICKS,
            what: table(rows),
        })?;
        writer.flush()?;
        writer.sync()?;
        drop(writer);
        zero(&path, start, RECORD_HEADER_LEN)?;
        let outcomes = open_every_way(Log::spec(), &path)?;
        assert_eq!(outcomes.reader?, TICKS as usize, "{rows} rows");
        for (route, result) in [("writer", outcomes.writer), ("recover", outcomes.recover)] {
            match result {
                Err(Error::CorruptTail { offset }) => assert_eq!(offset, start, "{route}"),
                other => panic!("{rows} rows, {route}: expected CorruptTail, got {other:?}"),
            }
        }
        assert_eq!(outcomes.truncate?, (TICKS as usize, start), "{rows} rows");
    }
    Ok(())
}

#[test]
fn a_lost_header_before_a_table_with_records_after_it_is_damage() -> varlit::Result<()> {
    // The same lost header inside the file: the records after the table are
    // found past everything in it that reads as a header, and nothing is cut.
    for rows in [100, 10_000] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log.varlit");
        let starts = write_ticks(Log::spec(), &path, TICKS)?;
        let start = *starts.last().expect("the end of the ticks");
        let mut writer = Log::spec().open_writer(&path)?;
        writer.push(&Event {
            step: TICKS,
            what: table(rows),
        })?;
        for step in 0..2 {
            writer.push(&Tick { step, at: step })?;
        }
        writer.flush()?;
        writer.sync()?;
        drop(writer);
        zero(&path, start, RECORD_HEADER_LEN)?;
        expect_refused_everywhere(Log::spec(), &path)?;
    }
    Ok(())
}
