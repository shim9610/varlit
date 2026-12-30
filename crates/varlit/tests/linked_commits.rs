//! `transaction_marker(_, linked)`: stream-speed commits for native files.
//!
//! A linked marker carries the CRC of every byte since the previous marker, so
//! records need no footer and an open checks a bounded window instead of the
//! newest transaction. These tests write the crash states the protocol allows
//! (a link torn past the published end, a published end that trails an
//! acknowledged commit, an unfinished tail) and require every open to land on
//! the acknowledged prefix, and damage to durable bytes to be reported rather
//! than cut away.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use varlit::{
    AnchorPolicy, CommitPolicy, Error, RecoveryPolicy, VarlitBlock, VarlitFile, VarlitReader,
    varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    tag: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

varlit_format! {
    struct Linked {
        magic: b"LINKED01";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        recovery: truncate_tail;
        index: [scan_on_open];
        commit: transaction_marker(explicit, linked);
        blocks: [Sample];
    }
}

varlit_format! {
    struct LinkedOnFlush {
        magic: b"LINKED02";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: none;
        recovery: truncate_tail;
        index: [scan_on_open];
        commit: transaction_marker(on_flush, linked);
        blocks: [Sample];
    }
}

fn sample(tag: u64) -> Sample {
    Sample {
        tag,
        body: vec![tag as u8; 3000],
    }
}

fn tags(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out: Vec<Sample> = Vec::new();
    file.decode_blocks_into(&mut out)?;
    Ok(out.iter().map(|sample| sample.tag).collect())
}

fn reader_tags(path: &Path) -> varlit::Result<Vec<u64>> {
    tags(VarlitFile::open_readonly(Linked::spec(), path)?.as_ref())
}

/// The file's first `len` bytes: the header with its published-end slots.
fn read_prefix(path: &Path, len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    std::fs::File::open(path)
        .unwrap()
        .read_exact(&mut bytes)
        .unwrap();
    bytes
}

/// Puts back an earlier header: the published end a crash leaves behind
/// when the slot written after the last barrier never reached storage.
fn restore_prefix(path: &Path, bytes: &[u8]) {
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
}

/// Overwrites bytes inside a record's payload, as a lost page would.
fn tear(path: &Path, payload_offset: u64) {
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    f.seek(SeekFrom::Start(payload_offset + 100)).unwrap();
    let mut b = [0u8; 64];
    f.read_exact(&mut b).unwrap();
    for x in &mut b {
        *x = !*x;
    }
    f.seek(SeekFrom::Start(payload_offset + 100)).unwrap();
    f.write_all(&b).unwrap();
}

const HEADER: usize = 1024;

trait AsFile {
    fn as_ref(&self) -> &VarlitFile;
}

impl AsFile for VarlitFile {
    fn as_ref(&self) -> &VarlitFile {
        self
    }
}

#[test]
fn records_carry_no_footer() {
    let spec = Linked::spec();
    assert!(spec.commit_policy().linked());
    assert!(!spec.commit_policy().requires_record_footer());
    assert!(
        CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::Explicit)
            .requires_record_footer()
    );
}

#[test]
fn durable_commits_reach_readers_and_writers() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    for tag in 0..3 {
        file.push(&sample(tag))?;
    }
    file.commit_durable()?;
    assert_eq!(reader_tags(&path)?, [0, 1, 2]);
    // A commit without a barrier is not published: readers see the durable
    // commits only, as stream readers saw only synced data.
    for tag in 3..5 {
        file.push(&sample(tag))?;
    }
    file.commit()?;
    assert_eq!(reader_tags(&path)?, [0, 1, 2]);
    file.commit_durable()?;
    assert_eq!(reader_tags(&path)?, [0, 1, 2, 3, 4]);
    drop(file);

    let mut file = VarlitFile::open(Linked::spec(), &path)?;
    assert_eq!(tags(&file)?, [0, 1, 2, 3, 4]);
    file.push(&sample(5))?;
    file.commit_durable()?;
    drop(file);
    assert_eq!(reader_tags(&path)?, [0, 1, 2, 3, 4, 5]);
    Ok(())
}

#[test]
fn a_followed_reader_sees_each_durable_commit() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("follow.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let mut reader = VarlitReader::open(Linked::spec(), &path)?;
    assert_eq!(tags(reader.file())?, [0]);
    file.push(&sample(1))?;
    file.commit()?;
    reader.follow()?;
    assert_eq!(tags(reader.file())?, [0]);
    file.commit_durable()?;
    reader.follow()?;
    assert_eq!(tags(reader.file())?, [0, 1]);
    Ok(())
}

#[test]
fn a_writer_keeps_a_whole_unpublished_commit_and_cuts_the_tail() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tail.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    // A non-durable commit that reached the file whole, then records that
    // were never committed.
    file.push(&sample(1))?;
    file.commit()?;
    file.push(&sample(2))?;
    drop(file);
    assert_eq!(reader_tags(&path)?, [0]);
    let len_before = std::fs::metadata(&path).unwrap().len();
    let file = VarlitFile::open(Linked::spec(), &path)?;
    assert_eq!(tags(&file)?, [0, 1]);
    drop(file);
    assert!(std::fs::metadata(&path).unwrap().len() < len_before);
    assert_eq!(reader_tags(&path)?, [0, 1]);
    Ok(())
}

#[test]
fn a_torn_link_past_the_published_end_is_cut() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("torn.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let header = read_prefix(&path, HEADER);
    let torn = file.push_info(&sample(1))?.payload_offset;
    file.commit_durable()?;
    drop(file);
    // The crash: the slot publishing the second commit never reached
    // storage, and neither did a page of its records.
    restore_prefix(&path, &header);
    tear(&path, torn);
    assert_eq!(reader_tags(&path)?, [0]);
    let file = VarlitFile::open(Linked::spec(), &path)?;
    assert_eq!(tags(&file)?, [0]);
    Ok(())
}

#[test]
fn an_acknowledged_commit_past_a_trailing_published_end_is_kept() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trail.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let header = read_prefix(&path, HEADER);
    file.push(&sample(1))?;
    file.commit_durable()?;
    drop(file);
    // Its barrier completed; only the slot written after it was lost.
    restore_prefix(&path, &header);
    assert_eq!(reader_tags(&path)?, [0]);
    let file = VarlitFile::open(Linked::spec(), &path)?;
    assert_eq!(tags(&file)?, [0, 1]);
    drop(file);
    assert_eq!(reader_tags(&path)?, [0, 1]);
    Ok(())
}

#[test]
fn damage_to_a_durable_link_followed_by_a_later_commit_is_reported() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damage.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let header = read_prefix(&path, HEADER);
    let damaged = file.push_info(&sample(1))?.payload_offset;
    file.commit_durable()?;
    // A later commit can only start after the durable one's barrier, so the
    // durable link's bytes were on storage: a mismatch there is damage.
    file.push(&sample(2))?;
    file.commit()?;
    drop(file);
    restore_prefix(&path, &header);
    tear(&path, damaged);
    let error = VarlitFile::open(Linked::spec(), &path).unwrap_err();
    assert!(matches!(error, Error::ChecksumMismatch { .. }), "{error:?}");
    Ok(())
}

#[test]
fn a_damaged_record_length_before_later_commits_is_reported() -> varlit::Result<()> {
    // Readers of a linked file check no record checksum, so a record whose
    // length changed by a few bytes still frames, and the bytes after it are
    // read as a header that names a record past the end of the file. That is
    // the last append of a crash only when no commit follows: here two do,
    // and no open shows the first commit alone or cuts the file back to it.
    for (spec, explicit) in [(Linked::spec(), true), (LinkedOnFlush::spec(), false)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("length.vl");
        let mut file = VarlitFile::create(spec, &path)?;
        let commit = |file: &mut VarlitFile| {
            if explicit {
                file.commit_durable().map(|_| ())
            } else {
                file.sync().map(|_| ())
            }
        };
        file.push(&sample(0))?;
        commit(&mut file)?;
        let damaged = file.push_info(&sample(1))?.payload_offset;
        commit(&mut file)?;
        file.push(&sample(2))?;
        commit(&mut file)?;
        drop(file);
        assert_eq!(tags(&VarlitFile::open_readonly(spec, &path)?)?, [0, 1, 2]);
        let len = std::fs::metadata(&path).unwrap().len();
        {
            // The payload length is the u64 at byte 16 of the 32-byte header.
            let at = damaged - 32 + 16;
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let mut byte = [0u8; 1];
            file.seek(SeekFrom::Start(at)).unwrap();
            file.read_exact(&mut byte).unwrap();
            byte[0] ^= 1;
            file.seek(SeekFrom::Start(at)).unwrap();
            file.write_all(&byte).unwrap();
            file.sync_all().unwrap();
        }
        // What follows the record is its commit marker, read one byte late.
        // With checksums its length field ends in a checksum byte and names
        // an end past the file; without, it is zero and the header is refused
        // as one no writer makes.
        for error in [
            VarlitFile::open_readonly(spec, &path).unwrap_err(),
            VarlitFile::open(spec, &path).unwrap_err(),
        ] {
            if explicit {
                assert!(matches!(error, Error::ChecksumMismatch { .. }), "{error:?}");
            } else {
                assert!(
                    matches!(error, Error::InvalidCanonicalEncoding(_)),
                    "{error:?}"
                );
            }
        }
        assert_eq!(std::fs::metadata(&path).unwrap().len(), len);
    }
    Ok(())
}

#[test]
fn a_commit_larger_than_the_bound_opens_without_reading_it() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.vl");
    // Transactions past the bound exist only without a transaction limit:
    // under one, the writer commits durably before a transaction gets there.
    let spec = Linked::spec().with_transaction_limit(varlit::TransactionLimit::Unbounded);
    let mut file = VarlitFile::create(spec, &path)?;
    let records = varlit::LINKED_COMMIT_BOUND / 3000 + 200;
    for tag in 0..records {
        file.push(&sample(tag))?;
    }
    file.commit_durable()?;
    // An unfinished tail longer than the bound: a writer open checks the
    // bound and cuts the rest.
    for tag in 0..records {
        file.push(&sample(records + tag))?;
    }
    drop(file);
    let file = VarlitFile::open(spec, &path)?;
    assert_eq!(tags(&file)?.len() as u64, records);
    drop(file);
    assert_eq!(reader_tags(&path)?.len() as u64, records);
    Ok(())
}

#[test]
fn an_on_flush_sync_is_a_durable_commit() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flush.vl");
    let mut file = VarlitFile::create(LinkedOnFlush::spec(), &path)?;
    file.push(&sample(0))?;
    file.flush()?;
    file.push(&sample(1))?;
    file.sync()?;
    let reader = VarlitFile::open_readonly(LinkedOnFlush::spec(), &path)?;
    assert_eq!(tags(&reader)?, [0, 1]);
    drop(file);
    let file = VarlitFile::open(LinkedOnFlush::spec(), &path)?;
    assert_eq!(tags(&file)?, [0, 1]);
    Ok(())
}

/// A linked `on_flush` sync writes the marker before its barrier, so a
/// barrier that fails after it leaves a committed transaction behind. The
/// call must say so with `CommittedButDurabilityUnproven`, as
/// `commit_durable` does: a bare `Err`, followed by `NotCommitted` from the
/// retried sync, would tell the caller nothing committed, and re-pushing the
/// records would commit them twice (issue #198).
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_sync_barrier_that_fails_after_its_linked_marker_reports_the_commit() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sync-barrier.vl");
    let mut file = VarlitFile::create(LinkedOnFlush::spec(), &path)?;
    file.push(&sample(0))?;
    file.sync()?;
    file.push(&sample(1))?;

    VarlitFile::inject_commit_durability_failures(1);
    let result = file.sync();
    VarlitFile::inject_commit_durability_failures(0);
    let sequence = match result {
        Err(Error::CommittedButDurabilityUnproven { sequence, .. }) => sequence,
        other => panic!(
            "expected CommittedButDurabilityUnproven, got {:?}",
            other.map(|outcome| outcome.info().map(|info| info.sequence))
        ),
    };

    // The documented response is to retry `sync`: the writer is not
    // poisoned, the retry writes no second marker, and the commit it
    // completes is the one the error named.
    assert_eq!(file.sync()?, varlit::CommitOutcome::NotCommitted);
    let repeat = file
        .commit_durable()?
        .info()
        .expect("a commit names its marker");
    assert_eq!(repeat.sequence, sequence);
    let reader = VarlitFile::open_readonly(LinkedOnFlush::spec(), &path)?;
    assert_eq!(tags(&reader)?, [0, 1]);
    drop(file);
    let file = VarlitFile::open(LinkedOnFlush::spec(), &path)?;
    assert_eq!(tags(&file)?, [0, 1]);
    Ok(())
}

#[test]
fn options_that_walk_history_or_rewrite_hashed_bytes_are_refused() {
    let invalid = |spec: varlit::FormatSpec| {
        assert!(
            matches!(spec.validate(), Err(Error::InvalidFormatSpec(_))),
            "{spec:?}"
        );
    };
    invalid(Linked::spec().with_anchors(AnchorPolicy::NONE));
    invalid(Linked::spec().with_recovery_policy(RecoveryPolicy::MarkTail));
    invalid(
        Linked::spec().with_index_policy(
            varlit::IndexPolicy::ScanOnOpen
                .with_block_offset_chain(true)
                .with_segment_on_flush(true),
        ),
    );
    assert!(Linked::spec().validate().is_ok());
}

#[test]
fn replacement_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replace.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    assert!(matches!(
        file.replace(0, &sample(9)),
        Err(Error::InvalidFormatSpec(_))
    ));
    assert!(matches!(
        file.defragment(),
        Err(Error::InvalidFormatSpec(_))
    ));
    Ok(())
}

/// The marker's payload checks itself and its link, not the record footer
/// behind it. A marker whose footer was torn commits nothing: the writer that
/// kept it would leave a record that does not verify in the file.
#[test]
fn a_linked_marker_with_a_torn_footer_commits_nothing() -> varlit::Result<()> {
    let spec = Linked::spec();
    let spec = spec
        .with_index_policy(spec.index_policy().with_block_offset_chain(true))
        .with_computed_schema_hash();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("file");
    let mut file = VarlitFile::create(spec, &path)?;
    file.push(&sample(1))?;
    file.commit_durable()?;
    file.push(&sample(2))?;
    file.commit()?;
    drop(file);
    let mut bytes = std::fs::read(&path)?;
    let footer = bytes
        .windows(4)
        .rposition(|at| at == b"VRF1")
        .expect("the marker's footer");
    // It reads as the footer of a block's first record, and still frames.
    bytes[footer + 6..].fill(0);
    std::fs::write(&path, &bytes)?;

    let mut file = VarlitFile::open(spec, &path)?;
    assert_eq!(tags(&file)?, [1]);
    file.verify_all()?;
    file.push(&sample(3))?;
    file.commit_durable()?;
    file.verify_all()?;
    drop(file);
    assert_eq!(tags(&VarlitFile::open(spec, &path)?)?, [1, 3]);
    Ok(())
}
