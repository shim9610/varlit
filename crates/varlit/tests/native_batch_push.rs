//! A batch push on the native writer leaves the file a run of single pushes
//! leaves: the same bytes, for every buffer size, record size and format.
//!
//! The batch stages records in a buffer the caller passes (or lent the
//! writer) and writes a buffer at a time. These tests write the same script
//! once with single pushes and once per buffer size with batch pushes, and
//! compare the files byte for byte, then the state a writer and a reader see.

use varlit::{
    AnchorPolicy, AppendInfo, BatchOptions, BlockResidencyDescriptor, Error, FormatSpec,
    ImmediatePolicy, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 20, version = 1, kind = "fixed")]
struct Tick {
    value: u64,
    other: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 21, version = 1, kind = "variable")]
struct Blob {
    #[varlit(field_id = 1)]
    n: u64,
    #[varlit(field_id = 2)]
    bytes: Vec<u8>,
}

varlit_format! {
    pub struct PlainFormat {
        magic: b"NBATCH01"; version: 1; endian: little; schema_hash: computed;
        // Flush is a commit point of the append log.
        integrity: none; log_storage: linear;
        blocks: [Tick, Blob];
    }
}

varlit_format! {
    pub struct FooterFormat {
        magic: b"NBATCH02"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        commit: record_footer;
        blocks: [Tick, Blob];
    }
}

varlit_format! {
    pub struct MarkerFormat {
        magic: b"NBATCH03"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(on_flush);
        blocks: [Tick, Blob];
    }
}

varlit_format! {
    pub struct ExplicitFormat {
        magic: b"NBATCH04"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32;
        commit: transaction_marker(explicit);
        blocks: [Tick, Blob];
    }
}

varlit_format! {
    pub struct BarrierFormat {
        magic: b"NBATCH05"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32_with_header;
        index: block_offset_chain;
        commit: transaction_marker(explicit, single_barrier);
        blocks: [Tick, Blob];
    }
}

varlit_format! {
    pub struct TailsFormat {
        magic: b"NBATCH06"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32;
        index: [block_offset_chain, header_tails];
        commit: transaction_marker(on_flush);
        blocks: [Tick, Blob];
    }
}

varlit_format! {
    pub struct CheckpointFormat {
        magic: b"NBATCH07"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32;
        index: [scan_on_open, checkpoint_on_flush, block_offset_chain];
        commit: transaction_marker(on_flush);
        blocks: [Tick, Blob];
    }
}

#[cfg(feature = "compression-zstd")]
varlit_format! {
    pub struct CompressedFormat {
        magic: b"NBATCH08"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        compression: variable_blocks(
            zstd,
            level = default,
            header = record_explicit,
            min_len = 32,
            only_if_smaller = true,
            max_len = 1048576,
        );
        blocks: [Tick, Blob];
    }
}

const BLOB_NON_RESIDENT: &[BlockResidencyDescriptor] = &[BlockResidencyDescriptor::new(21, false)];

/// How the commit points of the script are made.
#[derive(Clone, Copy, PartialEq)]
enum Commit {
    /// `flush` and `sync` are the commit points.
    Flush,
    /// An explicit `commit` before each of them.
    Explicit,
    /// An explicit `commit_durable`.
    Durable,
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    spec: FormatSpec,
    commit: Commit,
}

/// 8 KiB between anchors, so that a few hundred kilobytes cross dozens.
fn close_anchors(spec: FormatSpec) -> FormatSpec {
    spec.with_anchors(AnchorPolicy::every(13, true))
}

fn cases() -> Vec<Case> {
    let marker = MarkerFormat::spec();
    #[cfg_attr(not(feature = "compression-zstd"), allow(unused_mut))]
    let mut cases = vec![
        Case {
            name: "plain",
            spec: close_anchors(PlainFormat::spec()),
            commit: Commit::Flush,
        },
        Case {
            name: "plain-default-anchors",
            spec: PlainFormat::spec(),
            commit: Commit::Flush,
        },
        Case {
            name: "plain-no-anchors",
            spec: PlainFormat::spec().with_anchors(AnchorPolicy::NONE),
            commit: Commit::Flush,
        },
        Case {
            name: "footer",
            spec: close_anchors(FooterFormat::spec()),
            commit: Commit::Flush,
        },
        Case {
            name: "marker",
            spec: close_anchors(marker),
            commit: Commit::Flush,
        },
        Case {
            name: "marker-segments",
            spec: close_anchors(
                marker.with_index_policy(marker.index_policy().with_segment_on_flush(true)),
            ),
            commit: Commit::Flush,
        },
        Case {
            name: "marker-digest",
            spec: close_anchors(
                marker.with_index_policy(marker.index_policy().with_open_digest_on_flush(true)),
            ),
            commit: Commit::Flush,
        },
        Case {
            name: "marker-non-resident",
            spec: close_anchors(marker.with_block_residency(BLOB_NON_RESIDENT)),
            commit: Commit::Flush,
        },
        Case {
            name: "explicit",
            spec: close_anchors(ExplicitFormat::spec()),
            commit: Commit::Explicit,
        },
        Case {
            name: "single-barrier",
            spec: close_anchors(BarrierFormat::spec()),
            commit: Commit::Durable,
        },
        Case {
            name: "header-tails",
            spec: close_anchors(TailsFormat::spec()),
            commit: Commit::Flush,
        },
        Case {
            name: "checkpoint",
            spec: close_anchors(CheckpointFormat::spec()),
            commit: Commit::Flush,
        },
    ];
    #[cfg(feature = "compression-zstd")]
    cases.push(Case {
        name: "compressed",
        spec: close_anchors(CompressedFormat::spec()),
        commit: Commit::Flush,
    });
    cases
}

/// How the blobs of the script are pushed.
#[derive(Clone, Copy, Debug)]
enum Mode {
    Single,
    /// `push_batch` with a buffer of this length.
    Batch(usize),
    /// `push_iter` through a lent buffer of this capacity.
    Lent(usize, BatchOptions),
}

fn blob(n: u64, len: usize) -> Blob {
    Blob {
        n,
        // Compressible in part, so a compressing format stores some records
        // compressed and some as they are.
        bytes: (0..len)
            .map(|i| {
                if (i / 64) % 2 == 0 {
                    (n as u8).wrapping_add(i as u8).wrapping_mul(31)
                } else {
                    n as u8
                }
            })
            .collect(),
    }
}

/// The three runs of blobs the script pushes: small ones around the sizes
/// that matter (empty, a few bytes, around one page), ones stored in chunks
/// (over 64 KiB), and many small ones.
fn blob_runs() -> [Vec<Blob>; 3] {
    let mut n = 0;
    let mut run = |lens: &[usize]| -> Vec<Blob> {
        lens.iter()
            .map(|len| {
                n += 1;
                blob(n, *len)
            })
            .collect()
    };
    let first = run(&[
        0, 1, 5, 31, 32, 33, 100, 255, 300, 1000, 4000, 4032, 4100, 5000, 9000,
    ]);
    let second = run(&[70_000, 10, 200_000, 65_536, 65_537, 12]);
    let many: Vec<usize> = (0..400).map(|i| i % 97 + (i % 13) * 20).collect();
    let third = run(&many);
    [first, second, third]
}

fn push_blobs(file: &mut VarlitFile, blobs: &[Blob], mode: Mode, scratch: &mut [u8]) {
    match mode {
        Mode::Single => {
            for blob in blobs {
                file.push_info(blob).expect("single push");
            }
        }
        Mode::Batch(len) => {
            let info = file
                .push_batch::<Blob, _>(blobs, &mut scratch[..len])
                .expect("batch push");
            assert_eq!(info.records, blobs.len() as u64);
            if let (Some(first), Some(last)) = (info.first_sequence, info.last_sequence) {
                assert_eq!(last - first + 1, blobs.len() as u64);
            } else {
                assert!(blobs.is_empty());
                assert_eq!((info.write_calls, info.start_offset), (0, info.end_offset));
            }
        }
        Mode::Lent(_, options) => {
            let info = file
                .push_iter::<Blob, _>(blobs.iter(), options)
                .expect("lent batch push");
            assert_eq!(info.records, blobs.len() as u64);
        }
    }
}

fn commit_point(file: &mut VarlitFile, commit: Commit, sync: bool) {
    match commit {
        Commit::Flush => {}
        Commit::Explicit => {
            file.commit().expect("commit");
        }
        Commit::Durable => {
            file.commit_durable().expect("durable commit");
        }
    }
    if sync {
        file.sync().expect("sync");
    } else {
        file.flush().expect("flush");
    }
}

/// What a writer reports about its own state after the script.
#[derive(Debug, PartialEq)]
struct WriterState {
    /// A reader opened after the first commit point, followed at the end.
    followed_records: usize,
    /// The record pushed last, singly, in every mode: where the writer
    /// believes the file ends, its next sequence, its block chain.
    last: AppendInfo,
    records: usize,
}

/// Writes the script to `path` and returns the writer's view of the end.
fn write_script(case: Case, path: &std::path::Path, mode: Mode) -> WriterState {
    let runs = blob_runs();
    let mut scratch = vec![0u8; if let Mode::Batch(len) = mode { len } else { 0 }];
    let mut file = case.spec.create(path).expect("create");
    if let Mode::Lent(capacity, _) = mode {
        assert!(
            file.lend_batch_buffer(Vec::with_capacity(capacity))
                .is_none()
        );
    }
    for value in 0..3 {
        file.push(&Tick {
            value,
            other: !value,
        })
        .expect("tick");
    }
    push_blobs(&mut file, &runs[0], mode, &mut scratch);
    commit_point(&mut file, case.commit, false);
    let mut reader = VarlitFile::open_readonly(case.spec, path).expect("reader");
    assert_eq!(
        count_blobs(&reader),
        runs[0].len(),
        "{}: {mode:?}",
        case.name
    );

    file.push(&Tick { value: 3, other: 0 }).expect("tick");
    push_blobs(&mut file, &runs[1], mode, &mut scratch);
    commit_point(&mut file, case.commit, true);
    push_blobs(&mut file, &runs[2], mode, &mut scratch);
    // An empty batch appends nothing.
    push_blobs(&mut file, &[], mode, &mut scratch);
    let last = file
        .push_info(&Tick { value: 4, other: 4 })
        .expect("last tick");
    commit_point(&mut file, case.commit, false);

    reader.follow().expect("follow");
    let state = WriterState {
        followed_records: count_blobs(&reader),
        last,
        records: file.record_count().expect("record count"),
    };
    if let Mode::Lent(capacity, _) = mode {
        let buffer = file.take_batch_buffer().expect("the lent buffer");
        assert_eq!(buffer.capacity(), capacity);
    }
    file.close().expect("close");
    state
}

fn count_blobs(file: &VarlitFile) -> usize {
    blobs_of(file).len()
}

/// Every blob of `file`, decoded, through the paged block read (which also
/// reaches a block the directory does not hold).
fn blobs_of(file: &VarlitFile) -> Vec<Blob> {
    let mut out: Vec<Blob> = (0..64).map(|_| Blob::empty()).collect();
    let mut payload = Vec::new();
    let mut all = Vec::new();
    let mut page = match file.blocks::<Blob>(&mut payload, &mut out) {
        Ok(page) => page,
        Err(Error::BlockNotResident { .. }) => {
            // Newest first along the block offset chain.
            for step in file.block_chain(Blob::ID).expect("block chain") {
                let entry = step.expect("chain link");
                let mut blob = Blob::empty();
                file.read_block_at::<Blob>(entry.record_offset(), &mut payload, &mut blob)
                    .expect("chained blob");
                all.push(blob);
            }
            all.reverse();
            return all;
        }
        Err(error) => panic!("blocks: {error}"),
    };
    loop {
        all.extend(out[..page.filled].iter().cloned());
        match page.next {
            Some(next) => {
                page = file
                    .blocks_from::<Blob>(next, &mut payload, &mut out)
                    .expect("blocks page")
            }
            None => return all,
        }
    }
}

/// Every blob of the file at `path`, after a full verification.
fn read_blobs(spec: FormatSpec, path: &std::path::Path) -> Vec<Blob> {
    let file = VarlitFile::open_readonly(spec, path).expect("reopen");
    file.verify_all().expect("verify_all");
    blobs_of(&file)
}

/// Buffer lengths that matter for `single`: none, too small for any record,
/// smaller than most, exactly one record, exactly two, and large. A buffer
/// shorter than a record header holds no record of any format, as an empty
/// one holds none, so 0 stands for those.
fn buffer_lens(single: &std::path::Path, spec: FormatSpec) -> Vec<usize> {
    let file = VarlitFile::open_readonly(spec, single).expect("reopen");
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer).expect("record map");
    let mut starts = Vec::new();
    while let Some(entry) = map.advance().expect("record map entry") {
        starts.push((entry.block_id(), entry.record_offset()));
    }
    // The lengths of the first blobs, from where the next record starts.
    let mut lens: Vec<usize> = starts
        .windows(2)
        .filter(|pair| pair[0].0 == Blob::ID)
        .map(|pair| (pair[1].1 - pair[0].1) as usize)
        .take(4)
        .collect();
    if lens.len() < 4 {
        // A block the directory does not hold is not in the map: the
        // framing of the footer formats, for the first four blobs.
        lens = vec![72, 73, 77, 103];
    }
    let mut all = vec![
        0,
        50,
        97,
        128,
        256,
        1024,
        4096,
        10_000,
        65_536,
        70_100,
        300_000,
        4 << 20,
    ];
    all.push(lens[0]);
    all.push(lens[0] + lens[1]);
    all.push(lens[0] + lens[1] + lens[2] + lens[3]);
    all.push(lens[1] + lens[2] - 1);
    all.push(lens[3] + 1);
    all
}

#[test]
fn a_batch_writes_the_bytes_single_pushes_write() {
    let directory = tempfile::tempdir().expect("tempdir");
    for case in cases() {
        let single = directory.path().join(format!("{}-single", case.name));
        let expected_state = write_script(case, &single, Mode::Single);
        let expected = std::fs::read(&single).expect("read single");
        let expected_blobs = read_blobs(case.spec, &single);
        assert_eq!(expected_blobs.len(), 15 + 6 + 400);
        assert_eq!(expected_state.followed_records, expected_blobs.len());

        let mut modes: Vec<Mode> = buffer_lens(&single, case.spec)
            .into_iter()
            .map(Mode::Batch)
            .collect();
        modes.extend([
            Mode::Lent(4 << 20, BatchOptions::default()),
            Mode::Lent(300, BatchOptions::default()),
            Mode::Lent(1 << 16, BatchOptions::new(3, 1 << 20)),
            Mode::Lent(1 << 16, BatchOptions::new(1000, 700)),
            Mode::Lent(0, BatchOptions::default()),
        ]);
        for mode in modes {
            let path = directory.path().join(format!("{}-batch", case.name));
            let state = write_script(case, &path, mode);
            let actual = std::fs::read(&path).expect("read batch");
            assert!(
                actual == expected,
                "{}: {mode:?} wrote a file that differs from single pushes \
                 ({} against {} bytes, first difference at {:?})",
                case.name,
                actual.len(),
                expected.len(),
                actual.iter().zip(&expected).position(|(a, b)| a != b),
            );
            assert_eq!(state, expected_state, "{}: {mode:?}", case.name);
            std::fs::remove_file(&path).expect("remove");
        }
        // The file is the same file, so this reads it once more only to pin
        // what "the same" has to include: every blob, in order, chained.
        let blobs = blob_runs().concat();
        assert!(expected_blobs == blobs, "{}", case.name);
    }
}

/// Reopening a batch-written file for writing resumes exactly where a
/// single-push writer of the same file resumes.
#[test]
fn a_reopened_writer_continues_after_a_batch() {
    let directory = tempfile::tempdir().expect("tempdir");
    for case in cases() {
        let mut appended = Vec::new();
        for mode in [Mode::Single, Mode::Batch(3000)] {
            let path = directory.path().join(format!("{}-reopen", case.name));
            write_script(case, &path, mode);
            let mut file = VarlitFile::open(case.spec, &path).expect("reopen writer");
            let mut scratch = vec![0u8; 3000];
            push_blobs(&mut file, &blob_runs()[0], mode, &mut scratch);
            let last = file.push_info(&blob(9, 9)).expect("push after reopen");
            commit_point(&mut file, case.commit, false);
            file.close().expect("close");
            appended.push((last, std::fs::read(&path).expect("read")));
            assert_eq!(
                read_blobs(case.spec, &path).len(),
                15 + 6 + 400 + 15 + 1,
                "{}",
                case.name
            );
            std::fs::remove_file(&path).expect("remove");
        }
        assert_eq!(appended[0].0, appended[1].0, "{}", case.name);
        assert!(appended[0].1 == appended[1].1, "{}", case.name);
    }
}

/// An immediate policy syncs after the same records in a batch as after
/// single pushes. A format that writes a record at each sync (a segment per
/// commit point) shows every sync in its bytes.
#[test]
fn an_immediate_policy_fires_at_the_same_records() {
    let directory = tempfile::tempdir().expect("tempdir");
    let marker = MarkerFormat::spec();
    let spec =
        close_anchors(marker.with_index_policy(marker.index_policy().with_segment_on_flush(true)));
    let policies = [
        ImmediatePolicy::new().after_records(7),
        ImmediatePolicy::new().after_bytes(5000),
        ImmediatePolicy::new().when(|event| event.sequence % 11 == 3),
        ImmediatePolicy::new().after_records(1),
    ];
    let blobs = blob_runs().concat();
    for (index, policy) in policies.into_iter().enumerate() {
        let mut files = Vec::new();
        for buffer_len in [None, Some(0), Some(600), Some(100_000), Some(4 << 20)] {
            let path = directory.path().join(format!("immediate-{index}"));
            let mut file = spec.create(&path).expect("create");
            file.set_immediate_policy(policy).expect("policy");
            match buffer_len {
                None => {
                    for blob in &blobs {
                        file.push_info(blob).expect("single push");
                    }
                }
                Some(len) => {
                    let mut buffer = vec![0u8; len];
                    file.push_batch::<Blob, _>(&blobs, &mut buffer)
                        .expect("batch push");
                }
            }
            file.close().expect("close");
            files.push(std::fs::read(&path).expect("read"));
            std::fs::remove_file(&path).expect("remove");
        }
        for file in &files[1..] {
            assert!(file == &files[0], "policy {index}");
        }
    }
}

varlit_format! {
    pub format Typed {
        magic: b"NBATCHTY"; version: 1; endian: little; integrity: crc32;
        index: block_offset_chain;
        blocks {
            fixed Sample(id = 1) { at: u64, value: u64 }
            variable Frame(id = 2) { at: u64, body: Vec<u8>, }
        }
    }
}

/// The generated methods: `push_<blocks>` through the lent buffer, in the
/// shape of the stream writer's, and `push_<blocks>_in` through a buffer the
/// caller passes.
#[test]
fn the_generated_writer_has_both_batch_forms() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let frames: Vec<Frame> = (0..300)
        .map(|at| Frame {
            at,
            body: vec![at as u8; (at % 50) as usize],
        })
        .collect();
    let samples: Vec<Sample> = (0..300).map(|at| Sample { at, value: !at }).collect();

    let single = directory.path().join("typed-single");
    let mut writer = Typed::create_writer(&single)?;
    for frame in &frames {
        writer.push_frame(frame)?;
    }
    for sample in &samples {
        writer.push_sample(sample)?;
    }
    writer.sync()?;
    drop(writer);

    let batch = directory.path().join("typed-batch");
    let mut writer = Typed::create_writer(&batch)?;
    let mut buffer = vec![0u8; 2000];
    let info = writer.push_frames_in(&frames, &mut buffer)?;
    assert_eq!(info.records, 300);
    assert!(info.write_calls < 40, "{} writes", info.write_calls);

    // Nothing lent yet: the writer does not allocate a buffer of its own.
    let refused = writer
        .push_samples(&samples, BatchOptions::default())
        .expect_err("no buffer is lent");
    assert!(matches!(refused.source, Error::BatchBufferNotLent));
    assert_eq!(refused.written.records, 0);

    assert!(writer.lend_batch_buffer(vec![0u8; 4096]).is_none());
    let info = writer.push_samples(samples.iter(), BatchOptions::default())?;
    assert_eq!(info.records, 300);
    assert!(info.write_calls < 10, "{} writes", info.write_calls);
    assert_eq!(writer.take_batch_buffer().map(|b| b.len()), Some(4096));
    writer.sync()?;
    drop(writer);

    assert!(std::fs::read(&single)? == std::fs::read(&batch)?);
    Ok(())
}

/// A lent buffer is the caller's allocation, before and after.
#[test]
fn a_lent_buffer_comes_back_as_the_same_allocation() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut file = close_anchors(FooterFormat::spec()).create(directory.path().join("lent"))?;
    assert!(file.take_batch_buffer().is_none());

    let mut buffer: Vec<u8> = Vec::with_capacity(10_000);
    buffer.extend_from_slice(b"caller bytes");
    let (pointer, capacity) = (buffer.as_ptr(), buffer.capacity());
    assert!(file.lend_batch_buffer(buffer).is_none());

    let blobs = blob_runs().concat();
    let info = file
        .push_iter::<Blob, _>(&blobs, BatchOptions::default())
        .map_err(Error::from)?;
    assert_eq!(info.records, blobs.len() as u64);
    // Far fewer writes than records, though some records are longer than
    // the buffer and go down on their own.
    assert!(info.write_calls < 100, "{} writes", info.write_calls);

    // Lending a second one hands the first back.
    let other: Vec<u8> = vec![0; 64];
    let other_pointer = other.as_ptr();
    let back = file.lend_batch_buffer(other).expect("the first buffer");
    assert_eq!((back.as_ptr(), back.capacity()), (pointer, capacity));
    assert_eq!(back.len(), capacity);
    let back = file.take_batch_buffer().expect("the second buffer");
    assert_eq!((back.as_ptr(), back.len()), (other_pointer, 64));
    assert!(file.take_batch_buffer().is_none());

    // Invalid options are refused before anything is taken or written.
    file.lend_batch_buffer(back);
    let refused = file
        .push_iter::<Blob, _>(&blobs, BatchOptions::new(0, 10))
        .expect_err("zero records per write");
    assert!(matches!(
        refused.source,
        Error::InvalidBatchOptions {
            field: "max_records"
        }
    ));
    assert_eq!(
        file.take_batch_buffer().map(|buffer| buffer.as_ptr()),
        Some(other_pointer)
    );
    Ok(())
}

/// A panic in the caller's iterator unwinds through the push: the lent
/// buffer is back in the writer, the records staged before the panic were
/// not written, and the writer goes on.
#[test]
fn a_panicking_iterator_leaves_the_lent_buffer_in_place() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("panic");
    let mut file = close_anchors(FooterFormat::spec()).create(&path)?;
    let buffer = vec![0u8; 1 << 16];
    let pointer = buffer.as_ptr();
    file.lend_batch_buffer(buffer);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let values = (0..10u64).map(|n| {
            assert!(n < 5, "the iterator gives up");
            blob(n, 10)
        });
        let _ = file.push_iter::<Blob, _>(values, BatchOptions::default());
    }));
    assert!(unwound.is_err());
    assert_eq!(file.record_count()?, 0);
    let info = file
        .push_iter::<Blob, _>([blob(1, 10), blob(2, 20)], BatchOptions::default())
        .map_err(Error::from)?;
    assert_eq!(info.records, 2);
    assert_eq!(
        file.take_batch_buffer().map(|buffer| buffer.as_ptr()),
        Some(pointer)
    );
    file.close()?;
    assert_eq!(
        read_blobs(close_anchors(FooterFormat::spec()), &path).len(),
        2
    );
    Ok(())
}

varlit_format! {
    pub format KeyedChain {
        magic: b"NBATCHKC"; version: 1; endian: little; integrity: crc32;
        index: keyed_offset_chain;
        blocks {
            variable Entry(id = 1, key = [id]) { id: u64, body: Vec<u8>, }
            variable Plain(id = 2) { body: Vec<u8>, }
        }
    }
}

varlit_format! {
    pub format KeyedLog {
        magic: b"NBATCHKL"; version: 1; endian: little; integrity: crc32;
        blocks {
            variable Item(id = 1, key = [id]) { id: u64, body: Vec<u8>, }
        }
    }
}

varlit_format! {
    pub format KeyedStore {
        magic: b"NBATCHKS"; version: 1; endian: little; integrity: crc32;
        keyed_storage: in_place;
        blocks {
            variable Stored(id = 1, key = [id]) { id: u64, body: Vec<u8>, }
        }
    }
}

/// A keyed block is refused where a single `push_info` refuses it: under a
/// keyed offset chain (the batch keeps no key links) and in keyed storage.
/// Without either it is a log block like any other.
#[test]
fn keyed_blocks_are_refused_as_a_single_push_refuses_them() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut buffer = vec![0u8; 4096];

    let mut chained = KeyedChain::spec().create(directory.path().join("chain"))?;
    let refused = chained
        .push_batch::<Entry, _>(
            [Entry {
                id: 1,
                body: vec![1],
            }],
            &mut buffer,
        )
        .expect_err("a keyed block under a keyed chain");
    assert!(matches!(
        refused.source,
        Error::KeyedChainRequiresKeyedApi { block_id: 1 }
    ));
    assert_eq!(refused.written.records, 0);
    // An unkeyed block of the same format batches.
    let info = chained
        .push_batch::<Plain, _>([Plain { body: vec![2; 9] }], &mut buffer)
        .map_err(Error::from)?;
    assert_eq!(info.records, 1);

    let mut stored = KeyedStore::spec().create(directory.path().join("stored"))?;
    let refused = stored
        .push_batch::<Stored, _>(
            [Stored {
                id: 1,
                body: vec![1],
            }],
            &mut buffer,
        )
        .expect_err("a keyed block in keyed storage");
    assert!(matches!(
        refused.source,
        Error::KeyedStorageRequiresPut { block_id: 1 }
    ));

    let mut log = KeyedLog::spec().create(directory.path().join("log"))?;
    let items: Vec<Item> = (0..50)
        .map(|id| Item {
            id: id % 7,
            body: vec![id as u8; 30],
        })
        .collect();
    let info = log
        .push_batch::<Item, _>(&items, &mut buffer)
        .map_err(Error::from)?;
    assert_eq!(info.records, 50);
    log.sync()?;
    drop(log);
    // The generated writer has the batch methods for it too, since nothing
    // links its records by key.
    let mut writer = KeyedLog::open_writer(directory.path().join("log"))?;
    assert_eq!(writer.push_items_in(&items, &mut buffer)?.records, 50);
    Ok(())
}

/// A value that fails to encode ends the batch; the values before it are in
/// the file, as they would be after single pushes, and the report says so.
#[test]
fn a_refused_record_leaves_the_records_before_it_appended() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("limited");
    let spec = close_anchors(FooterFormat::spec()).with_read_limits(
        varlit::ReadLimits::finite_all(1 << 20).with_max_logical_payload_len(2000),
    );
    let mut file = spec.create(&path)?;
    let blobs = [blob(1, 100), blob(2, 200), blob(3, 5000), blob(4, 10)];
    let mut buffer = vec![0u8; 1 << 16];
    let error = file
        .push_batch::<Blob, _>(&blobs, &mut buffer)
        .expect_err("the third blob is over the limit");
    assert!(
        matches!(error.source, Error::LimitExceeded { .. }),
        "{error}"
    );
    assert_eq!(error.written.records, 2);
    assert_eq!(error.written.write_calls, 1);
    assert_eq!(file.record_count()?, 2);
    // The writer goes on.
    file.push_batch::<Blob, _>(&blobs[3..], &mut buffer)
        .map_err(Error::from)?;
    file.close()?;
    let read = read_blobs(spec, &path);
    assert_eq!(read.len(), 3);
    assert_eq!(read[2], blobs[3]);
    Ok(())
}

/// A batch after a rewrite (which rebinds the writer to a new generation and
/// rebuilds its tails) continues as single pushes do, with a small index
/// budget, and the writer's own view of its records is the same.
#[test]
fn a_batch_after_a_rewrite_matches_single_pushes() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let spec = close_anchors(MarkerFormat::spec())
        .with_read_limits(varlit::ReadLimits::finite_all(1 << 30).with_max_index_bytes(4096));
    let blobs: Vec<Blob> = (0..2000).map(|n| blob(n, (n % 40) as usize)).collect();
    let mut outcomes = Vec::new();
    for buffer_len in [None, Some(700), Some(1 << 20)] {
        let path = directory.path().join("kept");
        let mut file = spec.create(&path)?;
        for value in 0..5 {
            file.push(&Tick { value, other: 1 })?;
        }
        file.flush()?;
        file.replace_block(
            1,
            &Tick {
                value: 100,
                other: 2,
            },
        )?;
        match buffer_len {
            None => {
                for blob in &blobs {
                    file.push_info(blob)?;
                }
            }
            Some(len) => {
                let mut buffer = vec![0u8; len];
                let info = file
                    .push_batch::<Blob, _>(&blobs, &mut buffer)
                    .map_err(Error::from)?;
                assert_eq!(info.records, 2000);
            }
        }
        // The writer's own record list, before anything is reopened.
        let mut page = vec![varlit::RecordIndexEntry::EMPTY; 512];
        let mut entries = Vec::new();
        let mut cursor = file.index_entries(&mut page)?;
        loop {
            entries.extend_from_slice(&page[..cursor.filled]);
            match cursor.next {
                Some(next) => cursor = file.index_entries_from(next, &mut page)?,
                None => break,
            }
        }
        assert_eq!(entries.len(), 5 + 1 + 2000);
        assert_eq!(blobs_of(&file), blobs);
        file.flush()?;
        file.close()?;
        outcomes.push((entries, std::fs::read(&path)?));
        std::fs::remove_file(&path)?;
    }
    assert!(outcomes[0] == outcomes[1]);
    assert!(outcomes[0] == outcomes[2]);
    Ok(())
}
