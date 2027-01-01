//! What a `transaction_marker` commit marker proves of the records before
//! it, in a format that is neither `single_barrier` nor `linked`.
//!
//! `flush()` and `commit()` write a marker with no storage barrier between
//! it and its records, so a power loss can keep the marker and lose part of
//! a record before it. Releases up to 0.13.7 took every marker for proof
//! that what preceded it was durable, and refused such a file on every
//! route, recovery included. A marker now names how much of the file a
//! completed barrier had covered when it was written: a record that does not
//! verify past that end is what a crash leaves and is cut, and one before it
//! is damage and is not.

#[path = "support/compat_0_12_1.rs"]
mod compat;

use std::path::Path;

use varlit::{Error, FormatSpec, RecoveryPolicy, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    tag: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

varlit_format! {
    struct OnFlush {
        magic: b"PROVEN01";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: linear;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(on_flush);
        blocks: [Sample];
    }
}

varlit_format! {
    struct Explicit {
        magic: b"PROVEN02";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        log_storage: linear;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit);
        blocks: [Sample];
    }
}

const HEADER_LEN: u64 = 32;
const MARKER_MAGIC: &[u8; 4] = b"VCM4";
const LEGACY_MARKER_MAGIC: &[u8; 4] = b"VCMT";

fn sample(tag: u64) -> Sample {
    Sample {
        tag,
        body: vec![tag as u8; 3000],
    }
}

/// How a transaction is ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// A marker and no barrier: `flush()` on an on-flush format, `commit()`
    /// on an explicit one.
    Marker,
    /// A marker, then `sync()`.
    MarkerThenSync,
    /// `commit_durable()`.
    Durable,
}

fn end(file: &mut VarlitFile, spec: FormatSpec, how: End) -> varlit::Result<()> {
    if how == End::Durable {
        return file.commit_durable().map(drop);
    }
    if spec.commit_policy().marker_on_flush() {
        file.flush()?;
    } else {
        file.commit()?;
    }
    if how == End::MarkerThenSync {
        file.sync()?;
    }
    Ok(())
}

/// One transaction per entry of `ends`, of one sample each (tags from 1).
/// Returns where each sample's record and payload start and the length of
/// the file after each transaction.
struct Written {
    records: Vec<u64>,
    payloads: Vec<u64>,
    ends: Vec<u64>,
}

fn write(spec: FormatSpec, path: &Path, ends: &[End]) -> varlit::Result<Written> {
    let mut file = VarlitFile::create(spec, path)?;
    let mut written = Written {
        records: Vec::new(),
        payloads: Vec::new(),
        ends: Vec::new(),
    };
    for (tag, how) in (1..).zip(ends) {
        let info = file.push_info(&sample(tag))?;
        written.records.push(info.record_offset);
        written.payloads.push(info.payload_offset);
        end(&mut file, spec, *how)?;
        written.ends.push(std::fs::metadata(path)?.len());
    }
    drop(file);
    Ok(written)
}

/// Zeroes 512 bytes inside the payload at `payload`: a page of it that never
/// reached the disk.
fn lose_page(path: &Path, payload: u64) -> varlit::Result<Vec<u8>> {
    let mut bytes = std::fs::read(path)?;
    bytes[payload as usize + 700..][..512].fill(0);
    std::fs::write(path, &bytes)?;
    Ok(bytes)
}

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

fn recover(spec: FormatSpec, path: &Path) -> varlit::Result<VarlitFile> {
    VarlitFile::open_recover(
        spec.with_recovery_policy(RecoveryPolicy::TruncateTail),
        path,
    )
}

fn specs() -> [FormatSpec; 2] {
    [OnFlush::spec(), Explicit::spec()]
}

/// The payload of every commit marker in `bytes`, in file order: its proven
/// end, or `None` for a marker of 0.13 and earlier.
fn markers(bytes: &[u8]) -> Vec<(u64, Option<u64>)> {
    let mut found = Vec::new();
    for at in HEADER_LEN as usize..bytes.len().saturating_sub(3) {
        let header = at - HEADER_LEN as usize;
        if bytes[header..header + 4] != 0xFFFF_FFF9u32.to_le_bytes() {
            continue;
        }
        if bytes[at..at + 4] == *MARKER_MAGIC {
            let end = u64::from_le_bytes(bytes[at + 4..at + 12].try_into().unwrap());
            found.push((header as u64, Some(end)));
        } else if bytes[at..at + 4] == *LEGACY_MARKER_MAGIC {
            found.push((header as u64, None));
        }
    }
    found
}

/// A marker names what a completed barrier had covered when it was written:
/// nothing in a file that was never synced, the end of the file at the last
/// `sync()`, and its own offset under `commit_durable`, which completes a
/// barrier before it writes the marker.
#[test]
fn a_marker_names_the_end_a_completed_barrier_covered() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in specs() {
        let name = format!("{:?}", spec.magic());
        let path = dir.path().join(format!("unsynced-{name}"));
        write(spec, &path, &[End::Marker, End::Marker])?;
        let proven: Vec<_> = markers(&std::fs::read(&path)?)
            .into_iter()
            .map(|(_, end)| end)
            .collect();
        assert_eq!(proven, [Some(0), Some(0)], "{name}: never synced");

        let path = dir.path().join(format!("synced-{name}"));
        let written = write(
            spec,
            &path,
            &[End::MarkerThenSync, End::MarkerThenSync, End::Marker],
        )?;
        let proven: Vec<_> = markers(&std::fs::read(&path)?)
            .into_iter()
            .map(|(_, end)| end)
            .collect();
        assert_eq!(
            proven,
            [Some(0), Some(written.ends[0]), Some(written.ends[1])],
            "{name}: each marker names the sync before it"
        );

        let path = dir.path().join(format!("durable-{name}"));
        write(spec, &path, &[End::Durable, End::Durable])?;
        for (offset, end) in markers(&std::fs::read(&path)?) {
            assert_eq!(end, Some(offset), "{name}: a durable marker proves itself");
        }
    }
    Ok(())
}

/// The case releases up to 0.13.7 refused on every route: a transaction
/// ended without a barrier whose marker arrived and whose record lost a
/// page. Nothing proves it durable, so a writer open and a recovery cut it
/// and keep what the sync before it covered.
#[test]
fn a_page_lost_before_an_unsynced_marker_is_cut() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in specs() {
        let name = format!("{:?}", spec.magic());
        let path = dir.path().join(&name);
        let written = write(spec, &path, &[End::MarkerThenSync, End::Marker])?;
        let torn = lose_page(&path, written.payloads[1])?;

        // A reader changes nothing and repairs nothing: it reads the record
        // the sync covered and says of the torn one that it does not verify.
        let reader = VarlitFile::open_readonly(spec, &path)?;
        assert!(
            matches!(tags(&reader), Err(Error::ChecksumMismatch { offset }) if offset == written.records[1]),
            "{name}: a reader read the torn record"
        );
        drop(reader);
        assert_eq!(std::fs::read(&path)?, torn, "{name}: a reader wrote");

        let recovered = recover(spec, &path)?;
        assert_eq!(tags(&recovered)?, [1], "{name}: recovery");
        drop(recovered);
        assert_eq!(std::fs::metadata(&path)?.len(), written.ends[0]);

        std::fs::write(&path, &torn)?;
        let mut writer = VarlitFile::open(spec, &path)?;
        assert_eq!(tags(&writer)?, [1], "{name}: writer open");
        assert_eq!(std::fs::metadata(&path)?.len(), written.ends[0]);
        writer.push(&sample(9))?;
        end(&mut writer, spec, End::Durable)?;
        drop(writer);
        let reader = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(tags(&reader)?, [1, 9], "{name}: after the writer continued");

        std::fs::write(&path, &torn)?;
        let lazy = VarlitFile::open_lazy_or_scan(spec, &path)?;
        assert_eq!(tags(&lazy)?, [1], "{name}: lazy-or-scan writer open");
    }
    Ok(())
}

/// The transactions after a torn one go with it, markers and all: none of
/// them was under a barrier either.
#[test]
fn transactions_after_a_torn_unsynced_one_are_cut_with_it() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in specs() {
        let name = format!("{:?}", spec.magic());
        let path = dir.path().join(&name);
        let written = write(
            spec,
            &path,
            &[End::MarkerThenSync, End::Marker, End::Marker, End::Marker],
        )?;
        lose_page(&path, written.payloads[2])?;
        let writer = VarlitFile::open(spec, &path)?;
        assert_eq!(tags(&writer)?, [1, 2], "{name}");
        drop(writer);
        assert_eq!(std::fs::metadata(&path)?.len(), written.ends[1], "{name}");
    }
    Ok(())
}

/// `mark_tail` keeps a crashed writer's uncommitted records, marked dead.
/// A torn transaction is not such a tail: it is cut with what follows it,
/// the records before it stay, and a second open finds nothing left to do.
#[test]
fn mark_tail_cuts_a_torn_transaction_and_reopens_the_same() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in specs() {
        let name = format!("{:?}", spec.magic());
        let spec = spec
            .with_liveness_policy(varlit::LivenessPolicy::FooterFlags)
            .with_recovery_policy(RecoveryPolicy::MarkTail)
            .with_computed_schema_hash();
        let path = dir.path().join(&name);
        // The bytes of a file whose writer is still alive: a crash image.
        let mut file = VarlitFile::create(spec, &path)?;
        let mut payloads = Vec::new();
        let mut ends = Vec::new();
        for (tag, how) in (1..).zip([End::MarkerThenSync, End::Marker, End::Marker]) {
            payloads.push(file.push_info(&sample(tag))?.payload_offset);
            end(&mut file, spec, how)?;
            ends.push(std::fs::metadata(&path)?.len());
        }
        let crashed = std::fs::read(&path)?;
        drop(file);
        std::fs::write(&path, &crashed)?;
        lose_page(&path, payloads[1])?;

        let writer = VarlitFile::open(spec, &path)?;
        assert!(writer.opened_after_crash(), "{name}");
        assert_eq!(tags(&writer)?, [1], "{name}: first open");
        drop(writer);
        let after_first = std::fs::read(&path)?;
        assert_eq!(after_first.len() as u64, ends[0], "{name}");

        let writer = VarlitFile::open(spec, &path)?;
        assert_eq!(tags(&writer)?, [1], "{name}: second open");
        drop(writer);
        assert_eq!(
            std::fs::read(&path)?.len(),
            after_first.len(),
            "{name}: the second open cut again"
        );
    }
    Ok(())
}

/// A header that never arrived is found by every open, readers included,
/// before any payload is read. Past the proven end it is the same torn
/// append: a reader shows what precedes it and a writer cuts it.
#[test]
fn a_header_lost_before_an_unsynced_marker_ends_the_file_there() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in specs() {
        let name = format!("{:?}", spec.magic());
        let path = dir.path().join(&name);
        let written = write(
            spec,
            &path,
            &[End::MarkerThenSync, End::Marker, End::Marker],
        )?;
        let mut bytes = std::fs::read(&path)?;
        bytes[written.records[1] as usize..][..HEADER_LEN as usize].fill(0);
        std::fs::write(&path, &bytes)?;

        let reader = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(tags(&reader)?, [1], "{name}: reader");
        drop(reader);
        assert_eq!(std::fs::read(&path)?, bytes, "{name}: a reader wrote");
        let writer = VarlitFile::open(spec, &path)?;
        assert_eq!(tags(&writer)?, [1], "{name}: writer");
        drop(writer);
        assert_eq!(std::fs::metadata(&path)?.len(), written.ends[0], "{name}");
    }
    Ok(())
}

/// What a barrier covered cannot be torn by a crash. A record there that
/// does not verify is damage: recovery refuses it, no open cuts it, and the
/// transactions after it stay.
#[test]
fn damage_before_the_proven_end_is_refused_and_nothing_is_cut() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in specs() {
        for how in [End::MarkerThenSync, End::Durable] {
            let name = format!("{:?}-{how:?}", spec.magic());
            let path = dir.path().join(&name);
            // The third marker names the first two transactions proven.
            let written = write(spec, &path, &[how, how, End::Marker])?;
            let damaged = lose_page(&path, written.payloads[0])?;

            match recover(spec, &path) {
                Err(Error::ChecksumMismatch { offset }) => {
                    assert_eq!(offset, written.records[0], "{name}")
                }
                Err(other) => panic!("{name}: {other:?}"),
                Ok(file) => panic!("{name}: recovered with {:?}", tags(&file)),
            }
            assert_eq!(std::fs::read(&path)?, damaged, "{name}: recovery wrote");

            let writer = VarlitFile::open(spec, &path)?;
            assert_eq!(writer.block_chain(Sample::ID)?.count(), 3, "{name}");
            assert!(
                matches!(tags(&writer), Err(Error::ChecksumMismatch { .. })),
                "{name}: the damaged record was read"
            );
            drop(writer);
            assert_eq!(
                std::fs::read(&path)?,
                damaged,
                "{name}: a writer open wrote"
            );

            // The same of a header: every open meets it, and refuses.
            let mut bytes = std::fs::read(&path)?;
            bytes[written.records[0] as usize + 16] ^= 0x01;
            std::fs::write(&path, &bytes)?;
            for writer in [false, true] {
                let opened = if writer {
                    VarlitFile::open(spec, &path)
                } else {
                    VarlitFile::open_readonly(spec, &path)
                };
                assert!(
                    opened.is_err(),
                    "{name}, writer {writer}: opened past a damaged header"
                );
                assert_eq!(std::fs::read(&path)?, bytes, "{name}: the refusal wrote");
            }
        }
    }
    Ok(())
}

/// A `sync()` after the last marker of a handle proves what that marker
/// could not name, and nothing in the file records it. So that later opens
/// do not read the same bytes back each time, a writer that finds more than
/// 1 MiB unproven completes a barrier before its first marker, which then
/// names everything before it. Below that it adds no barrier of its own.
#[test]
fn a_writer_that_finds_much_unproven_proves_it_before_its_first_marker() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in specs() {
        let name = format!("{:?}", spec.magic());
        let path = dir.path().join(&name);
        write(spec, &path, &[End::Marker; 3])?;
        let mut writer = VarlitFile::open(spec, &path)?;
        writer.push(&sample(4))?;
        end(&mut writer, spec, End::Marker)?;
        drop(writer);
        let found = markers(&std::fs::read(&path)?);
        assert_eq!(found.last().unwrap().1, Some(0), "{name}: under the bound");

        // 400 transactions of 3,000 bytes: more than 1 MiB unproven.
        write(spec, &path, &[End::Marker; 400])?;
        let mut writer = VarlitFile::open(spec, &path)?;
        writer.push(&sample(401))?;
        end(&mut writer, spec, End::Marker)?;
        writer.push(&sample(402))?;
        end(&mut writer, spec, End::Marker)?;
        drop(writer);
        let found = markers(&std::fs::read(&path)?);
        let [.., (first, first_end), (_, second_end)] = found[..] else {
            panic!("{name}: {found:?}")
        };
        assert_eq!(
            first_end,
            Some(first),
            "{name}: the barrier before the marker"
        );
        assert_eq!(second_end, Some(first), "{name}: and none after it");
        let reader = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(tags(&reader)?.len(), 402, "{name}");
    }
    Ok(())
}

/// A handle that commits with no barrier of its own does not let the file
/// run on unproven without end: once it is more than 64 MiB past its proven
/// end, the next marker follows a barrier and names its own offset. The
/// ones before it name nothing, and the one after names that same end.
#[test]
fn a_file_far_past_its_proven_end_gets_a_barrier_before_the_next_marker() -> varlit::Result<()> {
    const BODY: usize = 4 << 20;
    const BOUND: u64 = 64 << 20;
    let dir = tempfile::tempdir().unwrap();
    // Without anchors a record's offset in the file is its offset in the
    // log, which is what a marker names; an anchor every 64 MiB would shift
    // the two apart exactly where this test looks.
    let spec = OnFlush::spec()
        .with_anchors(varlit::AnchorPolicy::NONE)
        .with_computed_schema_hash();
    let path = dir.path().join("far");
    let mut writer = VarlitFile::create(spec, &path)?;
    // The length of the file as each marker is written.
    let mut before_marker = Vec::new();
    for tag in 1..=18u64 {
        writer.push(&Sample {
            tag,
            body: vec![tag as u8; BODY],
        })?;
        writer.flush()?;
        before_marker.push(std::fs::metadata(&path)?.len());
    }
    drop(writer);

    let found = markers(&std::fs::read(&path)?);
    assert_eq!(found.len(), 18);
    // The first marker written with more than the bound before it.
    let crossing = found
        .iter()
        .position(|(offset, _)| *offset > BOUND)
        .expect("the file passes the bound");
    assert_eq!(crossing, 15, "sixteen bodies of 4 MiB pass 64 MiB");
    for (index, (offset, end)) in found.iter().enumerate() {
        let expected = if index < crossing {
            0
        } else {
            found[crossing].0
        };
        assert_eq!(*end, Some(expected), "marker {index} at {offset}");
    }

    // What the barrier covered is proven: a page lost after it is a torn
    // transaction, cut with what follows; the sixteen before it stay.
    let torn_record = before_marker[crossing];
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut raw = std::fs::OpenOptions::new().write(true).open(&path)?;
        raw.seek(SeekFrom::Start(torn_record + 4096))?;
        raw.write_all(&[0; 512])?;
    }
    let writer = VarlitFile::open(spec, &path)?;
    assert_eq!(std::fs::metadata(&path)?.len(), torn_record);
    assert_eq!(tags(&writer)?, (1..=16).collect::<Vec<u64>>());
    Ok(())
}

/// A rewrite moves every record, so an offset the handle knew proven means
/// nothing in the new generation. A marker written after `defragment` names
/// no more than what precedes the newest marker of the rewritten file, and
/// a record lost after it is still cut.
#[test]
fn a_marker_after_a_rewrite_names_no_offset_of_the_old_generation() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for spec in specs() {
        let name = format!("{:?}", spec.magic());
        let spec = spec
            .with_liveness_policy(varlit::LivenessPolicy::FooterFlags)
            .with_computed_schema_hash();
        let path = dir.path().join(&name);
        let mut file = VarlitFile::create(spec, &path)?;
        let mut records = Vec::new();
        for tag in 1..=6 {
            records.push(file.push_info(&sample(tag))?.record_offset);
            end(&mut file, spec, End::MarkerThenSync)?;
        }
        // The handle knows some 18,000 bytes proven; the rewrite below
        // leaves a file of a third of that.
        for record in &records[..5] {
            file.mark_record_dead(*record)?;
        }
        end(&mut file, spec, End::MarkerThenSync)?;
        file.defragment()?;
        let rewritten = std::fs::metadata(&path)?.len();
        assert!(
            rewritten < records[3],
            "{name}: the rewrite dropped nothing"
        );
        let first = file.push_info(&sample(7))?;
        end(&mut file, spec, End::Marker)?;
        file.push(&sample(8))?;
        end(&mut file, spec, End::Marker)?;
        drop(file);

        let bytes = std::fs::read(&path)?;
        for (marker, proven) in markers(&bytes) {
            if marker >= rewritten {
                assert!(
                    proven.is_some_and(|end| end <= rewritten),
                    "{name}: a marker at {marker} names {proven:?} proven in a file rewritten to {rewritten}"
                );
            }
        }
        lose_page(&path, first.payload_offset)?;
        let writer = VarlitFile::open(spec, &path)?;
        assert_eq!(tags(&writer)?, [6], "{name}");
    }
    Ok(())
}

/// A file written by 0.12.1 carries the bare `VCMT` marker, which says
/// nothing of what a barrier covered. This build puts a barrier before the
/// first marker it writes to such a file and names the proven end from then
/// on, so a page lost before one of its unsynced markers is a torn
/// transaction here too. What the earlier release wrote keeps its markers.
#[test]
fn a_file_of_an_earlier_release_is_continued_with_proven_ends() -> varlit::Result<()> {
    use compat::txn::Compat;
    use varlit::VarlitEmpty;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("txn.varlit");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v0.12.1/txn.varlit"),
        &path,
    )?;
    let fixture = std::fs::read(&path)?;
    let before = markers(&fixture);
    assert!(!before.is_empty());
    assert!(before.iter().all(|(_, end)| end.is_none()));
    let points = |path: &Path| -> varlit::Result<usize> {
        let reader = Compat::spec().open_readonly(path)?;
        reader.verify_all()?;
        let (mut payload, mut out) = (Vec::new(), vec![compat::txn::Point::empty(); 4096]);
        Ok(reader
            .blocks::<compat::txn::Point>(&mut payload, &mut out)?
            .filled)
    };
    let written = points(&path)?;

    // The first marker follows a barrier and names the whole file before
    // it; the next one, written with no barrier since, names the same end.
    let mut writer = Compat::open_writer(&path)?;
    writer.push_point(&compat::txn::point(1000))?;
    writer.flush()?;
    let proven = std::fs::metadata(&path)?.len();
    let second_record = std::fs::metadata(&path)?.len();
    writer.push_point(&compat::txn::point(1001))?;
    writer.flush()?;
    drop(writer);

    let whole = std::fs::read(&path)?;
    let after = markers(&whole);
    assert_eq!(after.len(), before.len() + 2);
    assert_eq!(after[..before.len()], before[..], "an old marker changed");
    let first_marker = after[before.len()].0;
    assert!(first_marker < proven);
    assert_eq!(after[before.len()].1, Some(first_marker));
    assert_eq!(after[before.len() + 1].1, Some(first_marker));
    assert_eq!(points(&path)?, written + 2);

    // The page of the second record never reached the disk; its marker did.
    let mut torn = whole.clone();
    torn[second_record as usize + 32..][..8].fill(0xFF);
    std::fs::write(&path, &torn)?;
    drop(Compat::open_writer(&path)?);
    assert_eq!(std::fs::metadata(&path)?.len(), second_record);
    assert_eq!(points(&path)?, written + 1);

    // Damage to what the earlier release wrote lies before the proven end:
    // no open cuts it, and verification reports it.
    let first_payload = {
        let reader = Compat::spec().open_readonly(&path)?;
        let mut buffer = Vec::new();
        let mut walk = reader.record_map(&mut buffer)?;
        let mut found = None;
        while let Some(entry) = walk.advance()? {
            if entry.block_id() != varlit::__private::COMMIT_BLOCK_ID && found.is_none() {
                found = Some(entry.payload_offset());
            }
        }
        found.expect("a record") as usize
    };
    let mut damaged = whole;
    damaged[first_payload] ^= 0xFF;
    std::fs::write(&path, &damaged)?;
    drop(Compat::open_writer(&path)?);
    assert_eq!(std::fs::read(&path)?, damaged);
    assert!(matches!(
        Compat::spec().open_readonly(&path)?.verify_all(),
        Err(Error::ChecksumMismatch { .. })
    ));
    Ok(())
}
