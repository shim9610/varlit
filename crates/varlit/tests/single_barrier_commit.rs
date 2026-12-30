//! `transaction_marker(_, single_barrier)`: one storage barrier per durable
//! commit.
//!
//! Without the barrier between a transaction's records and its marker, storage
//! may persist the marker and lose a page of the records before it. These tests
//! reproduce exactly that on disk — the marker intact, a record of its
//! transaction damaged — and require every open route to end the file at the
//! newest transaction known durable instead of exposing the damaged one, and a
//! writer open to cut it off.
//!
//! The transaction such a test tears is ended by `commit()`, which completes
//! no barrier: once `commit_durable` or `sync` returned, the file says so and
//! the same bytes are damage (`damage_before_a_synced_marker_is_not_a_torn_transaction`).
//! What a power loss inside `commit_durable` leaves is
//! `any_part_of_a_record_lost_beside_its_marker_uncommits_the_transaction`.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use varlit::{Error, FormatSpec, IntegrityPolicy, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    tag: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

varlit_format! {
    struct Single {
        magic: b"SBARR001";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit, single_barrier);
        blocks: [Sample];
    }
}

varlit_format! {
    struct SingleTails {
        magic: b"SBARR002";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        index: [scan_on_open, block_offset_chain, header_tails];
        commit: transaction_marker(explicit, single_barrier);
        blocks: [Sample];
    }
}

fn sample(tag: u64) -> Sample {
    Sample {
        tag,
        body: vec![tag as u8; 3000],
    }
}

/// Every committed sample's tag, oldest first, through the block chain (which
/// every open route serves, including the lazy ones that keep no directory).
fn tags(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let (mut scratch, mut out, mut tags) = (
        Vec::new(),
        Sample {
            tag: 0,
            body: Vec::new(),
        },
        Vec::new(),
    );
    for entry in file.block_chain(Sample::ID)? {
        file.decode_block_into(&entry?, &mut scratch, &mut out)?;
        tags.push(out.tag);
    }
    tags.reverse();
    Ok(tags)
}

/// Writes transaction A (tags 0..3) durably, then transaction B (10..13) by
/// `commit_b`, and returns the record offsets of B's samples.
fn write_two(
    spec: FormatSpec,
    path: &Path,
    commit_b: impl FnOnce(&mut VarlitFile) -> varlit::Result<()>,
) -> varlit::Result<Vec<u64>> {
    let mut file = VarlitFile::create(spec, path)?;
    for tag in 0..3 {
        file.push(&sample(tag))?;
    }
    file.commit_durable()?;
    let mut b = Vec::new();
    for tag in 10..13 {
        b.push(file.push_info(&sample(tag))?.payload_offset);
    }
    commit_b(&mut file)?;
    drop(file);
    Ok(b)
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

#[test]
fn an_intact_single_barrier_file_reads_every_commit() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in [Single::spec(), SingleTails::spec()] {
        let path = dir.path().join(format!("intact-{:?}", spec.magic()));
        write_two(spec, &path, |f| f.commit_durable().map(|_| ()))?;
        let file = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(tags(&file)?, vec![0, 1, 2, 10, 11, 12]);
        let lazy = VarlitFile::open_readonly_lazy_or_scan(spec, &path)?;
        assert_eq!(tags(&lazy)?, vec![0, 1, 2, 10, 11, 12]);
        // The marker names what it commits.
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.windows(4).any(|w| w == b"VCM2"));
    }
    Ok(())
}

#[test]
fn a_torn_newest_transaction_is_not_committed_on_any_open_route() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in [Single::spec(), SingleTails::spec()] {
        let path = dir.path().join(format!("torn-{:?}", spec.magic()));
        let b = write_two(spec, &path, |f| f.commit().map(|_| ()))?;
        tear(&path, b[1]);
        let len_before = std::fs::metadata(&path).unwrap().len();

        let file = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(tags(&file)?, vec![0, 1, 2], "scan open");
        drop(file);
        let lazy = VarlitFile::open_readonly_lazy_or_scan(spec, &path)?;
        assert_eq!(tags(&lazy)?, vec![0, 1, 2], "lazy-or-scan open");
        drop(lazy);
        // A read-only open never changes the file.
        assert_eq!(std::fs::metadata(&path).unwrap().len(), len_before);

        // A writer open cuts the torn transaction off and carries on.
        let mut writer = VarlitFile::open(spec, &path)?;
        assert_eq!(tags(&writer)?, vec![0, 1, 2], "writer open");
        assert!(std::fs::metadata(&path).unwrap().len() < len_before);
        writer.push(&sample(20))?;
        writer.commit_durable()?;
        drop(writer);
        let file = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(tags(&file)?, vec![0, 1, 2, 20], "after recovery");
    }
    Ok(())
}

#[test]
fn a_header_tails_summary_does_not_vouch_for_a_torn_transaction() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let spec = SingleTails::spec();
    let path = dir.path().join("strict-lazy");
    let b = write_two(spec, &path, |f| f.commit().map(|_| ()))?;
    // Intact: the strict lazy route serves it from the summary.
    assert_eq!(
        tags(&VarlitFile::open_readonly_lazy(spec, &path)?)?.len(),
        6
    );
    tear(&path, b[0]);
    // Torn: the summary names the newest marker, which no longer verifies.
    assert!(VarlitFile::open_readonly_lazy(spec, &path).is_err());
    Ok(())
}

/// A non-durable `commit()` is not a barrier: a crash during the next
/// `commit_durable` can tear either transaction, so both roll back to the
/// newest marker a completed barrier made durable.
#[test]
fn transactions_since_the_last_completed_barrier_roll_back_together() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let spec = Single::spec();
    let path = dir.path().join("mixed");
    let b = write_two(spec, &path, |f| {
        f.commit()?;
        f.push(&sample(30))?;
        f.commit().map(|_| ())
    })?;
    {
        let file = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(tags(&file)?, vec![0, 1, 2, 10, 11, 12, 30]);
    }
    tear(&path, b[2]);
    let file = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(tags(&file)?, vec![0, 1, 2]);
    Ok(())
}

#[test]
fn a_single_barrier_requires_header_and_payload_checksums() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = Single::spec();
    spec = spec.with_integrity_policy(IntegrityPolicy::Crc32);
    assert!(matches!(
        VarlitFile::create(spec, dir.path().join("weak")),
        Err(Error::InvalidFormatSpec(_))
    ));
}

/// The same torn-transaction guarantee when the open resumes at an anchor:
/// many durable transactions across small anchors, then a torn newest one.
#[test]
fn a_torn_transaction_is_cut_when_the_open_resumes_at_an_anchor() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let spec = Single::spec().with_anchors(varlit::AnchorPolicy::every(13, true));
    let path = dir.path().join("anchored-torn");
    let mut expected = Vec::new();
    let torn = {
        let mut file = VarlitFile::create(spec, &path)?;
        for round in 0..60u64 {
            for i in 0..3 {
                let tag = round * 10 + i;
                file.push(&sample(tag))?;
                expected.push(tag);
            }
            file.commit_durable()?;
        }
        let mut last = Vec::new();
        for tag in 1_000..1_003 {
            last.push(file.push_info(&sample(tag))?.payload_offset);
        }
        file.commit()?;
        last
    };
    // `tear` writes at a physical offset; translate around the anchors.
    let layout = VarlitFile::open_readonly_scan(spec, &path)?
        .anchor_layout()
        .expect("an anchored file");
    tear(&path, layout.physical(torn[1]).unwrap());
    let len_before = std::fs::metadata(&path).unwrap().len();

    let file = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(tags(&file)?, expected, "read-only open");
    drop(file);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), len_before);

    let mut writer = VarlitFile::open(spec, &path)?;
    assert_eq!(tags(&writer)?, expected, "writer open");
    assert!(std::fs::metadata(&path).unwrap().len() < len_before);
    writer.push(&sample(2_000))?;
    writer.commit_durable()?;
    drop(writer);
    expected.push(2_000);
    let file = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(tags(&file)?, expected, "after recovery");
    Ok(())
}

varlit_format! {
    struct SingleStrict {
        magic: b"SBARR003";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit, single_barrier);
        blocks: [Sample];
    }
}

/// What a power loss during the only barrier of a commit can leave of one of
/// its records, header and footer included, while its marker arrived: every
/// open ends at the transaction before.
#[test]
fn any_part_of_a_record_lost_beside_its_marker_uncommits_the_transaction() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("single");
    let spec = SingleStrict::spec();
    let mut writer = VarlitFile::create(spec, &path)?;
    let mut at = Vec::new();
    let mut before = Vec::new();
    for round in 0..3 {
        // The header as the last completed barrier left it.
        before = std::fs::read(&path)?;
        for step in 0..3 {
            at.push(
                usize::try_from(writer.push_info(&sample(round * 10 + step))?.record_offset)
                    .unwrap(),
            );
        }
        writer.commit_durable()?;
    }
    drop(writer);
    let whole = std::fs::read(&path)?;
    let committed: Vec<u64> = vec![0, 1, 2, 10, 11, 12];
    let record_len = at[1] - at[0];
    for record in &at[6..] {
        let half = record_len / 2;
        for (name, from, to) in [
            ("all of it", 0, record_len),
            ("its header", 0, 32),
            ("the head of its header", 0, 8),
            ("its payload", 100, half),
            ("its second half", half, record_len),
        ] {
            let mut torn = whole.clone();
            torn[record + from..record + to].fill(0);
            torn[..at[0]].copy_from_slice(&before[..at[0]]);
            let fresh = || std::fs::write(&path, &torn);
            fresh()?;
            assert_eq!(
                tags(&VarlitFile::open_readonly(spec, &path)?)?,
                committed,
                "{name}: reader"
            );
            assert_eq!(
                tags(&VarlitFile::open(spec, &path)?)?,
                committed,
                "{name}: writer"
            );
            fresh()?;
            let truncating = spec.with_recovery_policy(varlit::RecoveryPolicy::TruncateTail);
            let mut file = VarlitFile::open_recover(truncating, &path)?;
            assert_eq!(tags(&file)?, committed, "{name}: recovery");
            file.push(&sample(99))?;
            file.commit_durable()?;
            drop(file);
            let mut after = committed.clone();
            after.push(99);
            assert_eq!(
                tags(&VarlitFile::open(spec, &path)?)?,
                after,
                "{name}: written on"
            );
        }
    }

    // A record an anchor covers was durable: the same loss there is damage.
    let mut damaged = whole.clone();
    damaged[at[1]..at[1] + 32].fill(0);
    std::fs::write(&path, &damaged)?;
    assert!(VarlitFile::open(spec, &path).is_err());
    assert_eq!(std::fs::read(&path)?, damaged, "nothing is cut");
    Ok(())
}

/// Three transactions of one sample each (tags 1, 2, 3), each ended by
/// `end`. Returns the payload offset of each sample and the length of the
/// file after each transaction.
fn write_three(
    spec: FormatSpec,
    path: &Path,
    end: impl Fn(&mut VarlitFile) -> varlit::Result<()>,
) -> varlit::Result<(Vec<u64>, Vec<u64>)> {
    let mut file = VarlitFile::create(spec, path)?;
    let (mut payloads, mut ends) = (Vec::new(), Vec::new());
    for tag in 1..=3 {
        payloads.push(file.push_info(&sample(tag))?.payload_offset);
        end(&mut file)?;
        ends.push(std::fs::metadata(path)?.len());
    }
    drop(file);
    Ok((payloads, ends))
}

/// What every open route shows of the file at `path`, which must be `tags`,
/// and that the writer open leaves a file a later commit continues.
fn every_route_reads(spec: FormatSpec, path: &Path, expected: &[u64]) -> varlit::Result<()> {
    let before = std::fs::read(path)?;
    let file = VarlitFile::open_readonly(spec, path)?;
    assert_eq!(tags(&file)?, expected, "scan open");
    drop(file);
    let lazy = VarlitFile::open_readonly_lazy_or_scan(spec, path)?;
    assert_eq!(tags(&lazy)?, expected, "lazy-or-scan open");
    drop(lazy);
    assert_eq!(std::fs::read(path)?, before, "a read-only open wrote");
    let mut writer = VarlitFile::open(spec, path)?;
    assert_eq!(tags(&writer)?, expected, "writer open");
    writer.push(&sample(40))?;
    writer.commit_durable()?;
    drop(writer);
    let file = VarlitFile::open_readonly(spec, path)?;
    let mut continued = expected.to_vec();
    continued.push(40);
    assert_eq!(tags(&file)?, continued, "after the writer continued");
    Ok(())
}

/// `sync()` ends in a storage barrier as `commit_durable` does, so what was
/// committed before it is durable: a tear of a later transaction takes back
/// that transaction and nothing a sync covered.
#[test]
fn a_tear_after_a_sync_takes_back_nothing_the_sync_covered() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in [Single::spec(), SingleTails::spec()] {
        let path = dir.path().join(format!("synced-{:?}", spec.magic()));
        let ended = std::cell::Cell::new(0);
        let (payloads, _) = write_three(spec, &path, |f| {
            // The third transaction is the one no barrier covered.
            ended.set(ended.get() + 1);
            f.commit()?;
            if ended.get() < 3 {
                f.sync()?;
            }
            Ok(())
        })?;
        // The anchor moved with each sync: the last marker names the second.
        tear(&path, payloads[2]);
        every_route_reads(spec, &path, &[1, 2])?;
    }
    Ok(())
}

/// Markers written without a barrier between them name one anchor, and each
/// names its own count and chain. A tear of the newest transaction leaves
/// the ones before it whole, and their markers still verify: they stay.
#[test]
fn a_tear_of_the_newest_transaction_keeps_the_whole_ones_before_it() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in [Single::spec(), SingleTails::spec()] {
        let path = dir.path().join(format!("unsynced-{:?}", spec.magic()));
        let (payloads, _) = write_three(spec, &path, |f| f.commit().map(|_| ()))?;
        tear(&path, payloads[2]);
        every_route_reads(spec, &path, &[1, 2])?;

        // A tear of the middle one takes the newest with it: its marker
        // counts the torn record too.
        let path = dir
            .path()
            .join(format!("unsynced-middle-{:?}", spec.magic()));
        let (payloads, _) = write_three(spec, &path, |f| f.commit().map(|_| ()))?;
        tear(&path, payloads[1]);
        every_route_reads(spec, &path, &[1])?;
    }
    Ok(())
}

/// A newest marker that does not verify is a torn append: it commits
/// nothing, and the transactions before it are judged by their own markers.
#[test]
fn a_torn_newest_marker_commits_nothing_and_takes_nothing_back() -> varlit::Result<()> {
    const HEADER_LEN: u64 = 32;
    const MARKER_PAYLOAD_LEN: u64 = 28;
    let dir = tempfile::tempdir().unwrap();
    let spec = Single::spec();
    // The marker is the last record of the file: its sequence, its checksum
    // and each field of its payload, one damaged byte at a time.
    let good = dir.path().join("good");
    let ended = std::cell::Cell::new(0);
    let (_, ends) = write_three(spec, &good, |f| {
        ended.set(ended.get() + 1);
        if ended.get() < 3 {
            f.commit_durable()?;
        } else {
            f.commit()?;
        }
        Ok(())
    })?;
    let bytes = std::fs::read(&good)?;
    let marker = (0..ends[2] - 4)
        .rev()
        .find(|at| bytes[*at as usize..][..4] == *b"VCM2")
        .expect("the last marker's payload")
        - HEADER_LEN;
    for at in [
        8,
        15,
        24,
        27,
        HEADER_LEN + 4,
        HEADER_LEN + 12,
        HEADER_LEN + 20,
    ] {
        assert!(at < HEADER_LEN + MARKER_PAYLOAD_LEN);
        let path = dir.path().join(format!("marker-{at}"));
        let mut damaged = bytes.clone();
        damaged[(marker + at) as usize] ^= 0x40;
        std::fs::write(&path, &damaged)?;
        every_route_reads(spec, &path, &[1, 2])?;
    }
    Ok(())
}

/// A marker names the anchor it was written after, which a completed barrier
/// had made durable. An anchor that no longer verifies is not what a crash
/// leaves: the file is refused as it is, on every route, and not cut.
#[test]
fn a_damaged_anchor_is_refused_and_nothing_is_cut() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let spec = Single::spec();
    let path = dir.path().join("anchor");
    let (_, ends) = write_three(spec, &path, |f| f.commit_durable().map(|_| ()))?;
    let mut bytes = std::fs::read(&path)?;
    // The second transaction's marker is the third one's anchor.
    let anchor = (0..ends[1] - 4)
        .rev()
        .find(|at| bytes[*at as usize..][..4] == *b"VCM2")
        .expect("the second marker's payload");
    bytes[anchor as usize + 12] ^= 0x40;
    std::fs::write(&path, &bytes)?;
    type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;
    let opens: [(&str, Open); 3] = [
        ("scan", |spec, path| VarlitFile::open_readonly(spec, path)),
        ("lazy-or-scan", |spec, path| {
            VarlitFile::open_readonly_lazy_or_scan(spec, path)
        }),
        ("writer", |spec, path| VarlitFile::open(spec, path)),
    ];
    for (route, open) in opens {
        match open(spec, &path) {
            Err(Error::ChecksumMismatch { .. }) => {}
            Err(other) => panic!("{route}: {other:?}"),
            Ok(file) => panic!("{route}: opened with {:?}", tags(&file)?),
        }
        assert_eq!(std::fs::read(&path)?, bytes, "{route}: the refusal wrote");
    }
    Ok(())
}

/// Only what was written after the newest barrier can be torn. A record a
/// sync covered that no longer verifies is damage, which no open may cut at:
/// the file keeps its length and its three transactions, and reading the
/// damaged record says so.
#[test]
fn damage_before_a_synced_marker_is_not_a_torn_transaction() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for (name, durable) in [("sync", false), ("commit_durable", true)] {
        let spec = Single::spec();
        let path = dir.path().join(name);
        let (payloads, ends) = write_three(spec, &path, |f| {
            if durable {
                return f.commit_durable().map(|_| ());
            }
            f.commit()?;
            f.sync().map(|_| ())
        })?;
        tear(&path, payloads[0]);
        let damaged = std::fs::read(&path)?;
        for writer in [false, true] {
            let file = if writer {
                VarlitFile::open(spec, &path)?
            } else {
                VarlitFile::open_readonly(spec, &path)?
            };
            assert_eq!(
                file.block_chain(Sample::ID)?.count(),
                3,
                "{name}, writer {writer}: a transaction was taken back"
            );
            assert!(
                matches!(tags(&file), Err(Error::ChecksumMismatch { .. })),
                "{name}, writer {writer}: the damaged record was read"
            );
            drop(file);
            assert_eq!(std::fs::metadata(&path)?.len(), ends[2], "{name}: cut");
            assert_eq!(std::fs::read(&path)?, damaged, "{name}: the open wrote");
        }
    }
    Ok(())
}

varlit_format! {
    struct SingleSegments {
        magic: b"SBARR004";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit, single_barrier);
        blocks: [Sample];
    }
}

fn segments() -> FormatSpec {
    let spec = SingleSegments::spec();
    spec.with_index_policy(spec.index_policy().with_segment_on_flush(true))
        .with_computed_schema_hash()
}

/// A crash can keep a commit marker and lose the index segment behind it. The
/// next writer writes that segment again on a commit with nothing to commit,
/// and it belongs to the marker before it, as if it had never been lost: the
/// next transaction does not count it, on either side.
#[test]
fn a_segment_written_again_behind_its_marker_is_not_part_of_the_next_transaction()
-> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("file");
    let short = |tag| Sample {
        tag,
        body: Vec::new(),
    };
    let mut file = VarlitFile::create(segments(), &path)?;
    file.push(&short(1))?;
    let varlit::CommitOutcome::Committed(marker) = file.commit()? else {
        panic!("one commit");
    };
    let bytes = std::fs::read(&path)?;
    drop(file);
    // The segment starts with its reserved block id.
    let segment = bytes[marker.record_offset as usize..]
        .windows(6)
        .position(|at| at == [0xF7, 0xFF, 0xFF, 0xFF, 1, 0])
        .expect("a segment follows the marker");
    let end = marker.record_offset as usize + segment;
    std::fs::write(&path, &bytes[..end])?;

    let mut file = VarlitFile::open(segments(), &path)?;
    file.commit()?;
    file.push(&short(2))?;
    file.commit()?;
    let bytes = std::fs::read(&path)?;
    drop(file);
    std::fs::write(&path, bytes)?;
    every_route_reads(segments(), &path, &[1, 2])
}

/// The same history as 0.13.8 wrote it, which counted the segment with the
/// next transaction: the transaction was committed and is read.
#[test]
fn a_transaction_an_earlier_release_counted_the_segment_into_is_kept() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("file");
    let bytes = include_bytes!("fixtures/v0.13.8-lost-segment/single-barrier.varlit");
    std::fs::write(&path, bytes)?;
    every_route_reads(segments(), &path, &[1, 2])
}

/// A power loss can also store the segment's header and not its bytes. A
/// writer open does not keep it: the next transaction would follow a record
/// that does not verify, and be judged torn with it after it was synced.
#[test]
fn a_torn_segment_behind_the_newest_marker_is_cut() -> varlit::Result<()> {
    let plain = segments()
        .with_commit_policy(varlit::CommitPolicy::TransactionMarker(
            varlit::TransactionMarkerMode::Explicit,
        ))
        .with_computed_schema_hash();
    let with_digest = |spec: FormatSpec| {
        spec.with_index_policy(spec.index_policy().with_open_digest_on_flush(true))
            .with_computed_schema_hash()
    };
    for (name, spec) in [
        ("single barrier", segments()),
        ("plain", plain),
        ("single barrier, digest", with_digest(segments())),
        ("plain, digest", with_digest(plain)),
    ] {
        for followed in [false, true] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("file");
            let mut file = VarlitFile::create(spec, &path)?;
            file.push(&sample(1))?;
            file.commit()?;
            let end = std::fs::metadata(&path)?.len() as usize;
            if followed {
                file.push(&sample(9))?;
            }
            drop(file);
            let mut torn = std::fs::read(&path)?;
            let segment = torn
                .windows(4)
                .rposition(|at| at == b"VSEG")
                .expect("a segment follows the marker");
            // The rest of what the commit wrote never arrived.
            torn[segment + 40..segment + 60].fill(0);
            assert!(segment + 60 < end);
            std::fs::write(&path, &torn)?;

            let context = format!("{name}, followed {followed}");
            let mut file = VarlitFile::open(spec, &path)?;
            assert_eq!(tags(&file)?, [1], "{context}");
            file.push(&sample(2))?;
            file.commit_durable()?;
            drop(file);
            let file = VarlitFile::open_readonly(spec, &path)?;
            assert_eq!(tags(&file)?, [1, 2], "{context}");
            let verified = file.verify_all();
            assert!(verified.is_ok(), "{context}: {verified:?}");
            drop(file);
            every_route_reads(spec, &path, &[1, 2])?;
        }
    }
    Ok(())
}
