#![allow(deprecated)] // exercises the deprecated stream handles

use super::*;
use std::fs;
// The owning form exists for these tests and the in-crate probe; every
// production path stages through the `_into` form.
use crate::file::prepare_stream_user_record;
use crate::{
    BlockDescriptor, Decoder, Encoder, Endian, IndexPolicy, IntegrityPolicy, ReadLimits,
    RecoveryPolicy, TransactionMarkerMode, VarlitDecode, VarlitEncode, WireType,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TestBlock(u64);

impl VarlitEncode for TestBlock {
    const WIRE_TYPE: WireType = WireType::U64;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        self.0.encode_varlit(encoder)
    }
}

impl VarlitDecode for TestBlock {
    const WIRE_TYPE: WireType = WireType::U64;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self(u64::decode_varlit(decoder)?))
    }
}

impl VarlitBlock for TestBlock {
    const ID: u32 = 17;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Fixed;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = 0x5354_5245_414D_0017;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyedTestBlock(u64);

impl VarlitEncode for KeyedTestBlock {
    const WIRE_TYPE: WireType = WireType::U64;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        self.0.encode_varlit(encoder)
    }
}

impl VarlitDecode for KeyedTestBlock {
    const WIRE_TYPE: WireType = WireType::U64;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self(u64::decode_varlit(decoder)?))
    }
}

impl VarlitBlock for KeyedTestBlock {
    const ID: u32 = 18;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Fixed;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = true;
    const SCHEMA_FINGERPRINT: u64 = 0x5354_5245_414D_0018;
}

impl VarlitKeyedBlock for KeyedTestBlock {
    type Key = u64;

    fn key(&self) -> Self::Key {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OversizedBlock;

impl VarlitEncode for OversizedBlock {
    const WIRE_TYPE: WireType = WireType::Bytes;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_all(&[0xA5; 1024]);
        Ok(())
    }
}

impl VarlitDecode for OversizedBlock {
    const WIRE_TYPE: WireType = WireType::Bytes;

    fn decode_varlit(_decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self)
    }
}

impl VarlitBlock for OversizedBlock {
    const ID: u32 = 19;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Variable;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = 0x5354_5245_414D_0019;
}

static BLOCKS: &[BlockDescriptor] = &[BlockDescriptor {
    id: TestBlock::ID,
    name: "TestBlock",
    version: TestBlock::VERSION,
    kind: TestBlock::KIND,
    fields: &[],
}];

static KEYED_BLOCKS: &[BlockDescriptor] = &[BlockDescriptor {
    id: KeyedTestBlock::ID,
    name: "KeyedTestBlock",
    version: KeyedTestBlock::VERSION,
    kind: KeyedTestBlock::KIND,
    fields: &[],
}];

static OVERSIZED_BLOCKS: &[BlockDescriptor] = &[BlockDescriptor {
    id: OversizedBlock::ID,
    name: "OversizedBlock",
    version: OversizedBlock::VERSION,
    kind: OversizedBlock::KIND,
    fields: &[],
}];

fn spec(index_policy: IndexPolicy, commit_policy: CommitPolicy) -> FormatSpec {
    FormatSpec::new(
        b"VSTREAM",
        1,
        Endian::Little,
        0,
        index_policy,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[TestBlock::IDENTITY])
    .with_commit_policy(commit_policy)
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

fn keyed_spec() -> FormatSpec {
    FormatSpec::new(
        b"VSTRKEY",
        1,
        Endian::Little,
        0,
        IndexPolicy::KeyedOffsetChain,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        KEYED_BLOCKS,
    )
    .with_block_identities(&[KeyedTestBlock::IDENTITY])
    .with_commit_policy(CommitPolicy::RecordFooter)
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

fn bounded_encode_spec() -> FormatSpec {
    FormatSpec::new(
        b"VSTRBND",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        OVERSIZED_BLOCKS,
    )
    .with_block_identities(&[OversizedBlock::IDENTITY])
    .with_read_limits(
        ReadLimits::STANDARD
            .with_max_logical_payload_len(16)
            .with_max_record_payload_len(16),
    )
}

#[test]
fn confirmed_partial_record_is_an_error_for_both_cursors() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("confirmed-partial.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    let target = writer.push_info(&TestBlock(42))?.record_offset;
    writer.sync()?;
    drop(writer);
    // Open before mutation: the selected EOF has already been confirmed.
    let reader = VarlitStreamReader::open(spec, &path, StreamOptions::default())?;
    let mut raw = std::fs::OpenOptions::new().write(true).open(&path)?;
    raw.seek(SeekFrom::Start(target + 16))?;
    raw.write_all(&9u64.to_le_bytes())?;
    drop(raw);
    // The sync marker after the record keeps the selected EOF past it, so
    // the shortened record frames against marker bytes instead of running
    // into the EOF: an error either way, whichever check reaches it first.
    assert!(reader.events()?.any(|event| event.is_err()));
    assert!(matches!(reader.blocks::<TestBlock>()?.next(), Some(Err(_))));
    Ok(())
}

#[test]
fn anchors_carry_the_stream_state_before_their_spanning_record() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("summaries.varlit");
    // 4 KiB spacing, 256-byte anchors: a few hundred records cross many.
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::None)
        .with_anchors(crate::AnchorPolicy::every(12, true));
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    let records_at_create = writer.record_count;
    let mut written = Vec::new();
    for value in 0..600u64 {
        let info = writer.push_info(&TestBlock(value))?;
        written.push(info);
    }
    writer.sync()?;
    let mut file = PrimaryFile::new(std::fs::File::open(&path)?, None);
    let header_len = read_primary_header(&mut spec.clone(), &mut file)?.0;
    let mut bytes = [0u8; 4096];
    let mut seen = 0;
    for k in 1.. {
        let Some((anchor, hole)) = file.anchor_into(k, &mut bytes)? else {
            break;
        };
        let mut tails = Vec::new();
        let summary = crate::anchor::StreamSummary::decode(
            &bytes[..hole],
            header_len,
            anchor.record_start,
            |id, offset, sequence| tails.push((id, offset, sequence)),
        )
        .expect("every stream anchor carries a summary");
        let before: Vec<_> = written
            .iter()
            .filter(|info| info.record_offset < anchor.record_start)
            .collect();
        assert_eq!(summary.next_sequence, anchor.sequence);
        assert_eq!(
            summary.records_before,
            records_at_create + before.len() as u64
        );
        let user_tail = tails.iter().find(|(id, ..)| *id == TestBlock::ID).copied();
        assert_eq!(
            user_tail,
            before
                .last()
                .map(|info| (TestBlock::ID, info.record_offset, info.sequence))
        );
        seen += 1;
    }
    assert!(seen >= 5, "the test must cross several anchors ({seen})");
    Ok(())
}

fn anchored_spec() -> FormatSpec {
    // 4 KiB spacing, 256-byte anchors: a few hundred records cross many.
    spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter)
        .with_anchors(crate::AnchorPolicy::every(12, true))
}

type WriterState = (u64, Option<u64>, Vec<(u32, Option<StreamTail>)>);

fn writer_state(writer: &VarlitStreamWriter) -> WriterState {
    (
        writer.record_count,
        writer.sequence,
        writer.block_tails.clone(),
    )
}

/// The state a walk framing every record from the header reaches at `end`.
fn framed_state(spec: FormatSpec, path: &Path, end: u64) -> Result<WriterState> {
    let mut file = PrimaryFile::new(fs::File::open(path)?, None);
    let header_len = read_primary_header(&mut spec.clone(), &mut file)?.0;
    let len = file.len()?;
    let physical = SnapshotFile::from_file_with_len(file, len)?;
    let mut position = StreamPosition::initial(spec);
    assert_eq!(
        frame_until(spec, &physical, header_len, header_len, end, &mut position)?,
        end
    );
    Ok((
        position.record_count,
        position.sequence,
        position.block_tails,
    ))
}

fn published_slots_at(spec: FormatSpec, path: &Path) -> Result<u64> {
    let mut file = PrimaryFile::new(fs::File::open(path)?, None);
    let (header_len, extensions) = read_primary_header(&mut spec.clone(), &mut file)?;
    Ok(
        crate::file::published_end_slots_at(header_len, &extensions)?
            .expect("a stream file carries the published end"),
    )
}

/// Rewrites `bytes` at `offset`, extending the file when it ends there.
fn patch(path: &Path, offset: u64, bytes: &[u8]) -> Result<()> {
    let mut contents = fs::read(path)?;
    let at = usize::try_from(offset).expect("test offset");
    if contents.len() < at + bytes.len() {
        contents.resize(at + bytes.len(), 0);
    }
    contents[at..at + bytes.len()].copy_from_slice(bytes);
    fs::write(path, contents)?;
    Ok(())
}

fn flip_byte(path: &Path, offset: u64) -> Result<()> {
    let byte = fs::read(path)?[usize::try_from(offset).expect("test offset")];
    patch(path, offset, &[byte ^ 0x40])
}

fn read_values(spec: FormatSpec, path: &Path) -> Result<Vec<u64>> {
    let reader = VarlitStreamReader::open(spec, path, StreamOptions::default())?;
    reader
        .blocks::<TestBlock>()?
        .map(|block| block.map(|block| block.0))
        .collect()
}

#[test]
fn a_reopened_writer_resumes_from_the_newest_anchor_and_matches_a_full_walk() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("resume.varlit");
    let spec = anchored_spec();
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    for value in 0..600u64 {
        writer.push_info(&TestBlock(value))?;
    }
    writer.sync()?;
    let end = writer.snapshot.len();
    let expected = writer_state(&writer);
    drop(writer);
    assert_eq!(framed_state(spec, &path, end)?, expected);

    crate::file::reset_stream_io_counters();
    let mut writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    let (_, entries, _) = crate::file::stream_io_counters();
    assert_eq!(writer_state(&writer), expected);
    // Framed from the anchor before the end, not from the header.
    assert!(
        entries < expected.0 / 4,
        "open framed {entries} of {} records",
        expected.0
    );
    writer.push_info(&TestBlock(600))?;
    writer.sync()?;
    drop(writer);
    assert_eq!(read_values(spec, &path)?, (0..601).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn damaged_anchors_fall_back_to_an_older_one_and_then_to_the_header() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("damaged-anchor.varlit");
    let spec = anchored_spec();
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    for value in 0..600u64 {
        writer.push_info(&TestBlock(value))?;
    }
    writer.sync()?;
    let end = writer.snapshot.len();
    let layout = writer.file.layout().expect("anchored");
    let expected = writer_state(&writer);
    drop(writer);
    let newest = layout.anchors_before(end);
    assert!(newest > 6, "the test needs several anchors ({newest})");
    // The newest anchor first, then every anchor an open looks at.
    for damaged in [1, 6] {
        for k in newest + 1 - damaged..=newest {
            if damaged == 1 || k != newest {
                flip_byte(&path, layout.anchor_physical(k).expect("anchor") + 20)?;
            }
        }
        let writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
        assert_eq!(writer_state(&writer), expected, "{damaged} damaged");
    }
    assert_eq!(read_values(spec, &path)?, (0..600).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn a_torn_published_slot_leaves_the_other_end_to_verify_from() -> Result<()> {
    use crate::published_end::{SLOT_LEN, decode_slot};
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn-slot.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    for value in 0..3u64 {
        writer.push_info(&TestBlock(value))?;
        writer.sync()?;
    }
    let end = writer.snapshot.len();
    let expected = writer_state(&writer);
    drop(writer);
    let slots_at = published_slots_at(spec, &path)?;
    let bytes = fs::read(&path)?;
    let newest = (0..2)
        .max_by_key(|slot| {
            let at = slots_at as usize + slot * SLOT_LEN;
            decode_slot(bytes[at..at + SLOT_LEN].try_into().unwrap()).map(|slot| slot.seq)
        })
        .unwrap();
    flip_byte(&path, slots_at + (newest * SLOT_LEN) as u64 + 3)?;
    // The other slot names the previous sync's end; the last marker
    // verifies from there.
    assert_eq!(read_values(spec, &path)?, [0, 1, 2]);
    let writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    assert_eq!(writer.snapshot.len(), end);
    assert_eq!(writer_state(&writer), expected);
    Ok(())
}

#[test]
fn a_file_without_a_published_end_recovers_from_its_first_marker() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("legacy.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    writer.push_info(&TestBlock(1))?;
    writer.sync()?;
    writer.push_info(&TestBlock(2))?;
    writer.sync()?;
    let synced = writer.snapshot.len();
    writer.push_info(&TestBlock(3))?;
    drop(writer);
    // Blank slots: what a file written before the block existed says.
    let slots_at = published_slots_at(spec, &path)?;
    patch(&path, slots_at, &[0u8; 2 * crate::published_end::SLOT_LEN])?;
    assert_eq!(read_values(spec, &path)?, [1, 2]);
    let mut writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    assert_eq!(fs::metadata(&path)?.len(), synced);
    assert_eq!(writer_state(&writer), framed_state(spec, &path, synced)?);
    writer.push_info(&TestBlock(4))?;
    writer.sync()?;
    drop(writer);
    assert_eq!(read_values(spec, &path)?, [1, 2, 4]);
    Ok(())
}

#[test]
fn a_file_without_markers_or_a_published_end_keeps_every_record_that_frames() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("unmarked.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    writer.push_info(&TestBlock(1))?;
    writer.push_info(&TestBlock(2))?;
    drop(writer);
    // Published at create, never synced since: readers see nothing yet.
    assert_eq!(read_values(spec, &path)?, Vec::<u64>::new());
    let slots_at = published_slots_at(spec, &path)?;
    patch(&path, slots_at, &[0u8; 2 * crate::published_end::SLOT_LEN])?;
    // And half a record after them, which does not frame.
    patch(&path, fs::metadata(&path)?.len(), &[0xA5; 7])?;
    let framed = fs::metadata(&path)?.len() - 7;
    assert_eq!(read_values(spec, &path)?, [1, 2]);
    let writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    assert_eq!(fs::metadata(&path)?.len(), framed);
    assert_eq!(writer_state(&writer), framed_state(spec, &path, framed)?);
    Ok(())
}

#[test]
fn a_file_cut_below_its_published_end_is_refused() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("cut.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    writer.push_info(&TestBlock(1))?;
    writer.sync()?;
    let end = writer.snapshot.len();
    drop(writer);
    fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(end - 1)?;
    assert!(matches!(
        VarlitStreamReader::open(spec, &path, StreamOptions::default()),
        Err(Error::CorruptTail { .. })
    ));
    assert!(matches!(
        VarlitStreamWriter::open(spec, &path, StreamOptions::default()),
        Err(Error::CorruptTail { .. })
    ));
    assert_eq!(fs::metadata(&path)?.len(), end - 1);
    Ok(())
}

#[test]
fn each_sync_publishes_its_end_and_a_native_writer_withdraws_it() -> Result<()> {
    use crate::published_end::{Published, SLOT_LEN};
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("published.varlit");
    let spec = spec(IndexPolicy::ScanOnOpen, CommitPolicy::None);
    let published = |path: &Path| -> Result<Published> {
        let mut file = PrimaryFile::new(std::fs::File::open(path)?, None);
        let (header_len, extensions) = read_primary_header(&mut spec.clone(), &mut file)?;
        let slots_at = crate::file::published_end_slots_at(header_len, &extensions)?
            .expect("a stream file carries the published end");
        let mut slots = [0u8; 2 * SLOT_LEN];
        crate::primary_file::read_exact_at(file.raw(), slots_at, &mut slots)?;
        Ok(crate::published_end::read(&slots))
    };
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    // Create publishes the start of the chain with the file itself.
    assert_eq!(published(&path)?, Published::Bounded(writer.snapshot.len()));
    for round in 0..3u64 {
        writer.push_info(&TestBlock(round))?;
        writer.sync()?;
        assert_eq!(published(&path)?, Published::Bounded(writer.snapshot.len()));
    }
    drop(writer);
    // A native writer of a format without transaction markers bounds no
    // reader: it withdraws the stream writer's end when it takes over.
    let mut native = crate::VarlitFile::open(spec, &path)?;
    assert_eq!(published(&path)?, Published::Unbounded);
    native.push(&TestBlock(3))?;
    native.flush()?;
    drop(native);
    // The stream writer takes the file back: everything that frames is
    // kept, the native record included, and the end is published again.
    let writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    let end = writer.snapshot.len();
    assert_eq!(end, fs::metadata(&path)?.len());
    assert_eq!(published(&path)?, Published::Bounded(end));
    drop(writer);
    let reader = VarlitStreamReader::open(spec, &path, StreamOptions::default())?;
    assert_eq!(
        reader.blocks::<TestBlock>()?.collect::<Result<Vec<_>>>()?,
        (0..4).map(TestBlock).collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn stream_writer_matches_resident_native_bytes() -> Result<()> {
    #[allow(unused_mut)]
    let mut policies = vec![
        (
            IndexPolicy::ScanOnOpen,
            CommitPolicy::None,
            IntegrityPolicy::None,
        ),
        (
            IndexPolicy::BlockOffsetChain,
            CommitPolicy::RecordFooter,
            IntegrityPolicy::None,
        ),
    ];
    policies.push((
        IndexPolicy::BlockOffsetChain,
        CommitPolicy::RecordFooter,
        IntegrityPolicy::Crc32WithHeader,
    ));
    for (index_policy, commit_policy, integrity_policy) in policies {
        let directory = tempfile::tempdir()?;
        let resident_path = directory.path().join("resident.varlit");
        let stream_path = directory.path().join("stream.varlit");
        let spec = spec(index_policy, commit_policy).with_integrity_policy(integrity_policy);
        let mut resident = crate::VarlitFile::create(spec, &resident_path)?;
        // a stream primary opens with an internal creation-nonce
        // record, so the resident file gets an equally shaped leading
        // record. Sequences and record offsets then line up exactly and the
        // user-record region must still match byte for byte.
        resident.write_record(
            crate::__private::CREATION_NONCE_BLOCK_ID,
            1,
            crate::file::RECORD_FLAG_INTERNAL,
            &[0u8; 16],
        )?;
        let mut stream = VarlitStreamWriter::create(spec, &stream_path, StreamOptions::default())?;
        // A stream file's header also carries the published end, so its
        // records start later by exactly that block; relative to each
        // file's own header they are where the resident writer put them.
        let resident_header =
            crate::file::read_file_header(spec, &mut std::fs::File::open(&resident_path)?)?;
        let stream_header =
            crate::file::read_file_header(spec, &mut std::fs::File::open(&stream_path)?)?;
        for value in [3, 5, 8, 13] {
            let block = TestBlock(value);
            let (r, s) = (resident.push_info(&block)?, stream.push_info(&block)?);
            assert_eq!(r.sequence, s.sequence);
            assert_eq!(
                r.record_offset - resident_header,
                s.record_offset - stream_header
            );
            assert_eq!(r.payload_len, s.payload_len);
        }
        resident.flush()?;
        stream.flush()?;
        let resident_bytes = std::fs::read(&resident_path)?;
        let stream_bytes = std::fs::read(&stream_path)?;
        let nonce_record_len = crate::file::RECORD_HEADER_LEN
            + 16
            + if spec.spec_needs_record_footer() {
                crate::file::RECORD_FOOTER_LEN
            } else {
                0
            };
        let resident_user = usize::try_from(resident_header + nonce_record_len).unwrap();
        let stream_user = usize::try_from(stream_header + nonce_record_len).unwrap();
        // The published end, plus the extension length a header without
        // any other block did not carry.
        let grown = stream_header - resident_header;
        assert!(
            grown == crate::published_end::region_len()
                || grown == crate::published_end::region_len() + 4,
            "the stream header is the resident one plus the published end ({grown} bytes)"
        );
        assert_eq!(
            resident_bytes.len() - resident_user,
            stream_bytes.len() - stream_user,
            "the user records take the same bytes in both writers"
        );
        if !spec.spec_needs_record_footer() {
            // Without footers no record names an absolute offset, so the
            // records are the same bytes.
            assert_eq!(
                resident_bytes[resident_user..],
                stream_bytes[stream_user..],
                "user records must encode identically in the resident and streaming writers"
            );
        }
    }
    Ok(())
}

#[test]
fn batch_writer_coalesces_records_and_matches_single_append() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let single_path = directory.path().join("single.varlit");
    let batch_path = directory.path().join("batch.varlit");
    let spec = spec(IndexPolicy::ScanOnOpen, CommitPolicy::None);
    let values: Vec<_> = (0..100).map(TestBlock).collect();

    let mut single = VarlitStreamWriter::create(spec, &single_path, StreamOptions::default())?;
    for value in &values {
        single.push_info(value)?;
    }
    single.sync()?;

    let mut batch = VarlitStreamWriter::create(spec, &batch_path, StreamOptions::default())?;
    let info = batch
        .push_iter::<TestBlock, _>(
            &values,
            BatchOptions {
                max_records: 16,
                max_bytes: usize::MAX,
            },
        )
        .map_err(|error| error.source)?;
    batch.sync()?;

    assert_eq!(info.records, 100);
    // Sequence 0 belongs to the internal creation-nonce record.
    assert_eq!(info.first_sequence, Some(1));
    assert_eq!(info.last_sequence, Some(100));
    assert_eq!(info.write_calls, 7);
    assert_stream_bodies_match(spec, &single_path, &batch_path)?;
    Ok(())
}

#[test]
fn close_syncs_and_gives_the_lock_back() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("closed.varlit");
    let spec = spec(IndexPolicy::ScanOnOpen, CommitPolicy::None);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    assert!(!writer.immediate_state.is_unsynced());
    writer.push_info(&TestBlock(1))?;
    assert!(writer.immediate_state.is_unsynced());
    writer.close()?;
    let reader = VarlitStreamReader::open(spec, &path, StreamOptions::default())?;
    let mut cursor = reader.blocks::<TestBlock>()?;
    let mut out = TestBlock(0);
    assert!(cursor.next_into(&mut out)?);
    assert_eq!(out, TestBlock(1));
    drop(cursor);
    // The lock was given back: a second writer opens.
    let mut again = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    again
        .push_iter::<TestBlock, _>([TestBlock(2)], BatchOptions::default())
        .map_err(|error| error.source)?;
    assert!(again.immediate_state.is_unsynced());
    again.sync()?;
    assert!(!again.immediate_state.is_unsynced());
    Ok(())
}

#[test]
fn a_batch_error_converts_into_its_cause() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("batch-error.varlit");
    let spec = spec(IndexPolicy::ScanOnOpen, CommitPolicy::None);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    let mut push = || -> Result<BatchAppendInfo> {
        Ok(writer.push_iter::<TestBlock, _>([TestBlock(1)], BatchOptions::new(0, 1))?)
    };
    assert!(matches!(
        push(),
        Err(Error::InvalidBatchOptions {
            field: "max_records"
        })
    ));
    Ok(())
}

#[test]
fn an_unbounded_batch_streams_through_the_buffers_allocated_at_open() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let single_path = directory.path().join("single.varlit");
    let batch_path = directory.path().join("batch.varlit");
    let spec = spec(IndexPolicy::ScanOnOpen, CommitPolicy::None);
    let count = STAGING_RECORDS * 2 + 7;
    let values: Vec<_> = (0..count as u64).map(TestBlock).collect();

    let mut single = VarlitStreamWriter::create(spec, &single_path, StreamOptions::default())?;
    for value in &values {
        single.push_info(value)?;
    }
    single.sync()?;

    let mut batch = VarlitStreamWriter::create(spec, &batch_path, StreamOptions::default())?;
    let (bytes_at, records_at) = (batch.staging.as_ptr(), batch.staged_records.as_ptr());
    let info = batch
        .push_iter::<TestBlock, _>(&values, BatchOptions::new(usize::MAX, usize::MAX))
        .map_err(|error| error.source)?;
    batch.sync()?;

    // Not refused for its size, and split into chunks no larger than
    // the buffers allocated at open, which neither grew nor moved.
    assert_eq!(info.records, count as u64);
    assert_eq!(info.write_calls, 3);
    assert_eq!(batch.staging.capacity(), STAGING_CAPACITY);
    assert_eq!(batch.staged_records.capacity(), STAGING_RECORDS);
    assert_eq!(batch.staging.as_ptr(), bytes_at);
    assert_eq!(batch.staged_records.as_ptr(), records_at);
    assert_stream_bodies_match(spec, &single_path, &batch_path)?;
    Ok(())
}

/// Asserts two stream primaries are byte-identical apart from their
/// per-create nonce, which is by construction unique to each create.
fn assert_stream_bodies_match(spec: FormatSpec, left: &Path, right: &Path) -> Result<()> {
    let left_bytes = fs::read(left)?;
    let right_bytes = fs::read(right)?;
    assert_eq!(left_bytes.len(), right_bytes.len());
    let mut file = std::fs::File::open(left)?;
    let header_len = crate::file::read_file_header(spec, &mut file)?;
    let nonce_record_len = crate::file::RECORD_HEADER_LEN
        + 16
        + if spec.spec_needs_record_footer() {
            crate::file::RECORD_FOOTER_LEN
        } else {
            0
        };
    let header_end = usize::try_from(header_len).unwrap();
    let body_start = usize::try_from(header_len + nonce_record_len).unwrap();
    assert_eq!(left_bytes[..header_end], right_bytes[..header_end]);
    assert_eq!(left_bytes[body_start..], right_bytes[body_start..]);
    Ok(())
}

#[test]
fn clean_reader_open_and_steady_appends_construct_no_scanner() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("constant-open.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let values: Vec<_> = (0..64).map(TestBlock).collect();
    {
        let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
        writer
            .push_iter::<TestBlock, _>(&values, BatchOptions::default())
            .map_err(|error| error.source)?;
        writer.sync()?;
    }

    crate::file::reset_stream_io_counters();
    let reader = VarlitStreamReader::open(spec, &path, StreamOptions::default())?;
    assert_eq!(crate::file::stream_io_counters(), (0, 0, 0));
    drop(reader);

    // The writer frames from the newest anchor (here the header) to the
    // published end once, at open; appends and syncs after it frame
    // nothing.
    let mut writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    crate::file::reset_stream_io_counters();
    writer
        .push_iter::<TestBlock, _>([TestBlock(64)], BatchOptions::default())
        .map_err(|error| error.source)?;
    writer.sync()?;
    assert_eq!(crate::file::stream_io_counters(), (0, 0, 0));
    drop(writer);

    let reader = VarlitStreamReader::open(spec, &path, StreamOptions::default())?;
    let mut events = reader.events()?;
    assert!(events.next().transpose()?.is_some());
    let (scanners, entries, point_reads) = crate::file::stream_io_counters();
    assert_eq!(scanners, 1);
    assert_eq!(entries, 1);
    assert_eq!(point_reads, 0);
    Ok(())
}

#[test]
fn open_recovers_the_synced_tail_and_cuts_the_unsynced_one() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("restore.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let base_len;
    {
        let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
        writer.push_info(&TestBlock(1))?;
        writer.sync()?;
        base_len = std::fs::metadata(&path)?.len();
        writer.push_info(&TestBlock(2))?;
    }
    assert!(std::fs::metadata(&path)?.len() > base_len);
    // Open recovers instead of refusing: the synced record and its marker
    // are kept, the unsynced record is cut.
    let mut writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    assert_eq!(std::fs::metadata(&path)?.len(), base_len);
    writer.push_info(&TestBlock(3))?;
    writer.sync()?;
    drop(writer);

    let reader = VarlitStreamReader::open(spec, &path, StreamOptions::default())?;
    assert_eq!(
        reader.blocks::<TestBlock>()?.collect::<Result<Vec<_>>>()?,
        [TestBlock(1), TestBlock(3)]
    );
    Ok(())
}

#[test]
fn low_level_stream_methods_cannot_bypass_keyed_chain_indexing() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("keyed-bypass.varlit");
    let mut writer = VarlitStreamWriter::create(keyed_spec(), &path, StreamOptions::default())?;
    // Baseline rather than a literal: a fresh primary already holds its
    // internal creation-nonce record. The contract under test is
    // that the rejected calls append nothing on top of it.
    let baseline = writer.record_count;
    assert!(matches!(
        writer.push_with_prev_key_info(&KeyedTestBlock(1), None),
        Err(Error::StreamingUnsupported)
    ));
    assert!(matches!(
        writer.delete_with_prev_key_info::<KeyedTestBlock>(&1, None),
        Err(Error::StreamingUnsupported)
    ));
    assert_eq!(writer.record_count, baseline);
    Ok(())
}

#[test]
fn scalable_writer_stops_encoding_at_the_runtime_payload_limit() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("bounded-encode.varlit");
    let mut writer =
        VarlitStreamWriter::create(bounded_encode_spec(), &path, StreamOptions::default())?;
    let clean_len = fs::metadata(&path)?.len();
    let baseline = writer.record_count;
    assert!(matches!(
        writer.push_info(&OversizedBlock),
        Err(Error::LimitExceeded {
            resource: "logical payload length",
            actual: 1024,
            limit: 16,
        })
    ));
    assert_eq!(fs::metadata(&path)?.len(), clean_len);
    assert_eq!(writer.record_count, baseline);
    writer.sync()?;
    Ok(())
}

#[test]
fn reopen_and_owned_iterators_remain_bounded() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("bounded.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    {
        let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
        for value in 0..128 {
            writer.push_info(&TestBlock(value))?;
        }
        let state = writer.resident_state();
        assert_eq!(state.declared_block_tails, 1);
        assert_eq!(state.retained_record_entries, 0);
        assert_eq!(state.retained_key_entries, 0);
        assert_eq!(state.active_payload_bytes, 0);
        writer.sync()?;
    }
    {
        let mut writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
        // Sequence 0 belongs to the internal creation-nonce record and
        // sequence 129 to the sync marker after the first 128 appends, so
        // the 129th user append carries sequence 130.
        assert_eq!(writer.push_info(&TestBlock(128))?.sequence, 130);
        writer.sync()?;
    }
    let reader = VarlitStreamReader::open(spec, &path, StreamOptions::default())?;
    let blocks = reader.blocks::<TestBlock>()?;
    drop(reader);
    let values = blocks.collect::<Result<Vec<_>>>()?;
    assert_eq!(values.len(), 129);
    assert_eq!(values.last(), Some(&TestBlock(128)));
    Ok(())
}

/// A variable payload large enough to exercise the bulk vector codec.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SamplesBlock(Vec<u16>);

impl VarlitEncode for SamplesBlock {
    const WIRE_TYPE: WireType = WireType::Seq;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        self.0.encode_varlit(encoder)
    }
}

impl VarlitDecode for SamplesBlock {
    const WIRE_TYPE: WireType = WireType::Seq;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self(Vec::<u16>::decode_varlit(decoder)?))
    }
}

impl VarlitBlock for SamplesBlock {
    const ID: u32 = 17;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Variable;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = 0x5354_5245_414D_0117;
}

/// An over-limit payload is refused like the owning form and leaves the
/// chunk buffer exactly as it was.
#[test]
fn in_place_record_staging_restores_the_buffer_on_a_limit_failure() -> Result<()> {
    let value = SamplesBlock(vec![5; 100]);
    let logical = 8 + 2 * 100;
    for limit in [0u64, 7, 8, 100, logical - 1, logical] {
        let spec = spec(IndexPolicy::ScanOnOpen, CommitPolicy::None)
            .with_resource_limits(ReadLimits::MISSING.with_max_logical_payload_len(limit));
        let mut out = vec![9u8; 40];
        let staged = prepare_stream_user_record_into(spec, &value, 1, 0, None, None, &mut out);
        let owned = prepare_stream_user_record(spec, &value, 1, 0, None, None);
        match (staged, owned) {
            (Ok(_), Ok(owned)) => {
                assert_eq!(limit, logical);
                assert_eq!(&out[40..], &owned.bytes[..]);
            }
            (
                Err(Error::LimitExceeded {
                    actual: a,
                    limit: la,
                    resource: ra,
                }),
                Err(Error::LimitExceeded {
                    actual: b,
                    limit: lb,
                    resource: rb,
                }),
            ) => {
                assert_eq!((a, la, ra), (b, lb, rb), "limit {limit}");
                assert_eq!(out, vec![9u8; 40], "buffer must be restored");
            }
            (staged, owned) => panic!(
                "limit {limit}: staged {:?} vs owned {:?}",
                staged.err(),
                owned.err()
            ),
        }
    }
    Ok(())
}

#[test]
fn non_increasing_sequences_are_streaming_unsupported() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("sequence.varlit");
    let spec = spec(IndexPolicy::ScanOnOpen, CommitPolicy::None);
    let mut file: crate::primary_file::PrimaryFile = std::fs::File::create(&path)?.into();
    crate::file::write_file_header(spec, &mut file)?;
    let first_offset = file.stream_position()?;
    let first = prepare_stream_user_record(spec, &TestBlock(1), 4, first_offset, None, None)?;
    file.write_all(&first.bytes)?;
    let second_offset = file.stream_position()?;
    let second = prepare_stream_user_record(spec, &TestBlock(2), 4, second_offset, None, None)?;
    file.write_all(&second.bytes)?;
    drop(file);

    let mut file = PrimaryFile::new(std::fs::File::open(&path)?, None);
    read_primary_header(&mut spec.clone(), &mut file)?;
    let mut scanner = NativeStreamScanner::from_snapshot(spec, SnapshotFile::from_file(file)?)?;
    assert!(scanner.next_entry()?.is_some());
    assert!(matches!(
        scanner.next_entry(),
        Err(Error::StreamingUnsupported)
    ));
    Ok(())
}

#[test]
fn unsupported_policy_is_rejected_before_create() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("unsupported.varlit");
    let spec = spec(
        IndexPolicy::ScanOnOpen,
        CommitPolicy::TransactionMarker(TransactionMarkerMode::Explicit),
    );
    assert!(matches!(
        VarlitStreamWriter::create(spec, &path, StreamOptions::default()),
        Err(Error::StreamingUnsupported)
    ));
    assert!(!path.exists());
}

/// Three synced records, with the two published-end slots as they stood
/// after the first sync: the state a crash leaves when later slot writes
/// never reached storage. Returns each record's append info and the slots.
fn three_syncs_with_a_trailing_published_end(
    spec: FormatSpec,
    path: &Path,
) -> Result<([AppendInfo; 3], u64, Vec<u8>)> {
    let mut writer = VarlitStreamWriter::create(spec, path, StreamOptions::default())?;
    let first = writer.push_info(&TestBlock(1))?;
    writer.sync()?;
    let slots_at = published_slots_at(spec, path)?;
    let slots_len = 2 * crate::published_end::SLOT_LEN;
    let at = usize::try_from(slots_at).expect("test offset");
    let early_slots = fs::read(path)?[at..at + slots_len].to_vec();
    let second = writer.push_info(&TestBlock(2))?;
    writer.sync()?;
    let third = writer.push_info(&TestBlock(3))?;
    writer.sync()?;
    drop(writer);
    Ok(([first, second, third], slots_at, early_slots))
}

#[test]
fn a_writer_refuses_a_damaged_link_before_a_later_marker_and_cuts_nothing() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("damaged-link.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let (records, slots_at, early_slots) = three_syncs_with_a_trailing_published_end(spec, &path)?;
    patch(&path, slots_at, &early_slots)?;
    // The published end trails: the second and third syncs are verified by
    // their markers. With nothing damaged the writer keeps all of them.
    let whole = fs::read(&path)?;
    let writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    assert_eq!(writer.snapshot.len(), whole.len() as u64);
    drop(writer);
    assert_eq!(fs::metadata(&path)?.len(), whole.len() as u64);

    // One byte of the second sync's record changes. Its marker fails while
    // the third sync's marker still frames, so the bytes were durable.
    fs::write(&path, &whole)?;
    flip_byte(&path, records[1].payload_offset)?;
    let damaged = fs::read(&path)?;
    let error = VarlitStreamWriter::open(spec, &path, StreamOptions::default())
        .err()
        .expect("a damaged durable link is refused");
    assert!(matches!(error, Error::ChecksumMismatch { .. }), "{error:?}");
    assert_eq!(fs::read(&path)?, damaged, "the refused open cut nothing");
    Ok(())
}

#[test]
fn a_writer_cuts_a_damaged_link_that_no_later_marker_follows() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn-link.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let (records, slots_at, early_slots) = three_syncs_with_a_trailing_published_end(spec, &path)?;
    patch(&path, slots_at, &early_slots)?;
    // The last sync's record is the damaged one: nothing after it proves
    // its barrier completed, so it is the torn tail of a crash.
    flip_byte(&path, records[2].payload_offset)?;
    let writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    assert_eq!(writer.snapshot.len(), records[2].record_offset);
    drop(writer);
    assert_eq!(fs::metadata(&path)?.len(), records[2].record_offset);
    assert_eq!(read_values(spec, &path)?, [1, 2]);
    Ok(())
}

#[test]
fn a_writer_without_a_published_end_refuses_a_damaged_link_before_a_later_marker() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("legacy-damaged.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let (records, slots_at, early_slots) = three_syncs_with_a_trailing_published_end(spec, &path)?;
    // Blank slots: the walk starts from the first marker's link.
    patch(&path, slots_at, &vec![0u8; early_slots.len()])?;
    flip_byte(&path, records[1].payload_offset)?;
    let damaged = fs::read(&path)?;
    let error = VarlitStreamWriter::open(spec, &path, StreamOptions::default())
        .err()
        .expect("a damaged durable link is refused");
    assert!(matches!(error, Error::ChecksumMismatch { .. }), "{error:?}");
    assert_eq!(fs::read(&path)?, damaged);
    Ok(())
}

#[test]
fn a_writer_refuses_a_record_that_does_not_frame_before_the_published_end() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("damaged-header.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let (records, _, _) = three_syncs_with_a_trailing_published_end(spec, &path)?;
    // The payload length of the second record, behind the published end.
    let length_at = records[1].record_offset + 16;
    patch(&path, length_at, &u64::MAX.to_le_bytes())?;
    let damaged = fs::read(&path)?;
    let error = VarlitStreamWriter::open(spec, &path, StreamOptions::default())
        .err()
        .expect("damage before the published end is refused");
    assert!(
        matches!(error, Error::CorruptTail { offset } if offset == records[1].record_offset),
        "{error:?}"
    );
    assert_eq!(fs::read(&path)?, damaged, "the refused open cut nothing");
    Ok(())
}

#[test]
fn a_writer_refuses_a_sequence_that_goes_backwards_before_the_published_end() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("backwards.varlit");
    // No footer and no checksum: the sequence is the only field changed.
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::None);
    let (records, _, _) = three_syncs_with_a_trailing_published_end(spec, &path)?;
    assert!(records[2].sequence > records[0].sequence);
    let sequence_at = records[2].record_offset + 8;
    assert_eq!(
        fs::read(&path)?[sequence_at as usize..sequence_at as usize + 8],
        records[2].sequence.to_le_bytes()
    );
    patch(&path, sequence_at, &records[0].sequence.to_le_bytes())?;
    let damaged = fs::read(&path)?;
    let error = VarlitStreamWriter::open(spec, &path, StreamOptions::default())
        .err()
        .expect("a sequence that repeats an earlier one is refused");
    assert!(
        matches!(error, Error::CorruptTail { offset } if offset == records[2].record_offset),
        "{error:?}"
    );
    assert_eq!(fs::read(&path)?, damaged, "the refused open cut nothing");
    Ok(())
}

#[test]
fn an_intact_anchor_with_an_implausible_summary_is_not_resumed_from() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("resealed-anchor.varlit");
    let spec = anchored_spec();
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    for value in 0..600u64 {
        writer.push_info(&TestBlock(value))?;
    }
    writer.sync()?;
    let end = writer.snapshot.len();
    let layout = writer.file.layout().expect("anchored");
    let expected = writer_state(&writer);
    drop(writer);
    let newest = layout.anchors_before(end);
    let at = usize::try_from(layout.anchor_physical(newest).expect("anchor")).expect("offset");
    let hole = usize::try_from(layout.hole()).expect("hole");
    let whole = fs::read(&path)?;

    // The summary follows the anchor's 48 fixed bytes: flags and reserved
    // (4), tail count (4), records before (8), next sequence (8), then
    // tails of block id (4), offset (8), sequence (8).
    const SUMMARY: usize = 48;
    let open_with = |field: usize, value: u64| -> Result<WriterState> {
        let mut anchor = whole[at..at + hole].to_vec();
        anchor[SUMMARY + field..SUMMARY + field + 8].copy_from_slice(&value.to_le_bytes());
        // Sealed again: the anchor is intact, only what it says is wrong.
        crate::anchor::reseal(&mut anchor);
        let mut bytes = whole.clone();
        bytes[at..at + hole].copy_from_slice(&anchor);
        fs::write(&path, bytes)?;
        let writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
        assert_eq!(writer.snapshot.len(), end);
        Ok(writer_state(&writer))
    };
    let field = |offset: usize| {
        u64::from_le_bytes(
            whole[at + SUMMARY + offset..at + SUMMARY + offset + 8]
                .try_into()
                .unwrap(),
        )
    };
    let (records_before, next_sequence) = (field(8), field(16));
    // The first tail is the test block's.
    assert_eq!(
        whole[at + SUMMARY + 24..at + SUMMARY + 28],
        TestBlock::ID.to_le_bytes()
    );

    // The control: this anchor is the one an open resumes from, so a count
    // that is wrong but possible shows up in the writer's state.
    let trusted = open_with(8, records_before - 1)?;
    assert_eq!(trusted.0, expected.0 - 1);

    // More records than fit before the anchor.
    assert_eq!(open_with(8, u64::MAX)?, expected);
    // A next sequence that is not the spanning record's.
    assert_eq!(open_with(16, next_sequence + 1)?, expected);
    assert_eq!(open_with(16, next_sequence - 1)?, expected);
    // A tail at or past the spanning record, and one before the log.
    assert_eq!(open_with(24 + 4, end)?, expected);
    assert_eq!(open_with(24 + 4, 0)?, expected);
    // A tail whose sequence is not below the next one.
    assert_eq!(open_with(24 + 12, next_sequence)?, expected);

    fs::write(&path, &whole)?;
    assert_eq!(read_values(spec, &path)?, (0..600).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn a_first_marker_whose_link_starts_inside_a_record_keeps_every_record_that_frames() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("legacy-odd-start.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    let first = writer.push_info(&TestBlock(1))?;
    writer.sync()?;
    writer.push_info(&TestBlock(2))?;
    writer.sync()?;
    writer.push_info(&TestBlock(3))?;
    drop(writer);
    let whole_len = fs::metadata(&path)?.len();
    // No published end, as in a file written before the block existed.
    let slots_at = published_slots_at(spec, &path)?;
    patch(&path, slots_at, &[0u8; 2 * crate::published_end::SLOT_LEN])?;

    // The first marker names a link start that is no record boundary; its
    // own check word is recomputed, so the payload still decodes.
    let bytes = fs::read(&path)?;
    let marker_at = bytes
        .windows(4)
        .position(|window| window == crate::sync_marker::SYNC_MAGIC)
        .expect("the first sync wrote a marker");
    let mut payload = bytes[marker_at..marker_at + crate::sync_marker::SYNC_PAYLOAD_LEN].to_vec();
    assert!(crate::sync_marker::decode(&payload).is_some());
    payload[8..16].copy_from_slice(&(first.record_offset + 1).to_le_bytes());
    let check = crc32fast::hash(&payload[..28]);
    payload[28..32].copy_from_slice(&check.to_le_bytes());
    assert!(crate::sync_marker::decode(&payload).is_some());
    patch(&path, marker_at as u64, &payload)?;

    // Nothing says where the sync chain began, so nothing is verified and
    // nothing that frames is cut: the unsynced record stays too.
    let writer = VarlitStreamWriter::open(spec, &path, StreamOptions::default())?;
    assert_eq!(writer.snapshot.len(), whole_len);
    assert_eq!(writer_state(&writer), framed_state(spec, &path, whole_len)?);
    drop(writer);
    assert_eq!(fs::metadata(&path)?.len(), whole_len);
    assert_eq!(read_values(spec, &path)?, [1, 2, 3]);
    Ok(())
}

/// The test block's id and version declared as another kind of block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MiskindedBlock(u64);

impl VarlitEncode for MiskindedBlock {
    const WIRE_TYPE: WireType = WireType::U64;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        self.0.encode_varlit(encoder)
    }
}

impl VarlitDecode for MiskindedBlock {
    const WIRE_TYPE: WireType = WireType::U64;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self(u64::decode_varlit(decoder)?))
    }
}

impl VarlitBlock for MiskindedBlock {
    const ID: u32 = TestBlock::ID;
    const VERSION: u16 = TestBlock::VERSION;
    const KIND: BlockKind = BlockKind::Variable;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = TestBlock::SCHEMA_FINGERPRINT;
}

#[test]
fn refused_pushes_name_their_reason_and_append_nothing() -> Result<()> {
    let directory = tempfile::tempdir()?;

    // A keyed block of a format with the keyed offset chain, by every push.
    let path = directory.path().join("keyed-refusals.varlit");
    let mut writer = VarlitStreamWriter::create(keyed_spec(), &path, StreamOptions::default())?;
    let state = writer_state(&writer);
    let len = writer.snapshot.len();
    assert!(matches!(
        writer.push_info(&KeyedTestBlock(1)),
        Err(Error::StreamingUnsupported)
    ));
    let error = writer
        .push_iter::<KeyedTestBlock, _>(
            [KeyedTestBlock(1), KeyedTestBlock(2)],
            BatchOptions::default(),
        )
        .expect_err("a keyed batch is refused");
    assert!(
        matches!(error.source, Error::StreamingUnsupported),
        "{error:?}"
    );
    assert_eq!(error.written.records, 0);
    assert_eq!(
        (error.written.start_offset, error.written.end_offset),
        (len, len)
    );
    // A block the format does not declare.
    assert!(matches!(
        writer.push_info(&TestBlock(1)),
        Err(Error::UnregisteredBlock(id)) if id == TestBlock::ID
    ));
    let error = writer
        .push_iter::<TestBlock, _>([TestBlock(1)], BatchOptions::default())
        .expect_err("an undeclared block is refused");
    assert!(
        matches!(error.source, Error::UnregisteredBlock(id) if id == TestBlock::ID),
        "{error:?}"
    );
    assert_eq!(error.written.records, 0);
    assert_eq!(writer_state(&writer), state);
    assert_eq!(writer.snapshot.len(), len);
    writer.sync()?;
    drop(writer);

    // A type that declares another kind for a block id the format has.
    let path = directory.path().join("kind-refusals.varlit");
    let spec = spec(IndexPolicy::BlockOffsetChain, CommitPolicy::RecordFooter);
    let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
    writer.push_info(&TestBlock(1))?;
    let state = writer_state(&writer);
    let len = writer.snapshot.len();
    assert!(matches!(
        writer.push_info(&MiskindedBlock(2)),
        Err(Error::BlockKindMismatch {
            expected: BlockKind::Fixed,
            actual: BlockKind::Variable,
        })
    ));
    let error = writer
        .push_iter::<MiskindedBlock, _>([MiskindedBlock(2)], BatchOptions::default())
        .expect_err("a block of another kind is refused");
    assert!(
        matches!(error.source, Error::BlockKindMismatch { .. }),
        "{error:?}"
    );
    assert_eq!(writer_state(&writer), state);
    assert_eq!(writer.snapshot.len(), len);
    // Nothing was written, so the writer is not refusing: it goes on.
    writer.push_info(&TestBlock(3))?;
    writer.sync()?;
    drop(writer);
    assert_eq!(read_values(spec, &path)?, [1, 3]);
    Ok(())
}
