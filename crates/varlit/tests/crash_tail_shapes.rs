//! What a crash can leave of the records no commit covers, in every format
//! that has a commit marker, and behind an anchor.
//!
//! The tail is cut at every byte, and every record of it is left with its
//! length in place and its payload lost. Whatever is left, a writer opens the
//! file by every route, finds everything that was committed, finds nothing
//! that was not written, and goes on; a reader lists as many records as it
//! counts.

use std::path::Path;

use varlit::{
    AnchorPolicy, ChainHash, Error, FormatSpec, HashChain, IndexPolicy, IntegrityPolicy,
    LivenessPolicy, RecoveryPolicy, TransactionMarkerMode, VarlitBlock, VarlitEmpty, VarlitFile,
    varlit_format,
};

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
        body: vec![(id * 41 % 253) as u8 + 1; 20 + id as usize * 3],
    }
}

varlit_format! {
    struct Plain {
        magic: b"CRSHTAIL";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        commit: transaction_marker(on_flush);
        log_storage: linear;
        blocks: [Row];
    }
}

/// FNV-1a 64, spread over 32 bytes: a hash the application lends.
#[derive(Default)]
struct Fnv(u64);

impl ChainHash for Fnv {
    fn function_id(&self) -> u8 {
        200
    }
    fn reset(&mut self) {
        self.0 = 0xcbf2_9ce4_8422_2325;
    }
    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn finish(&mut self) -> [u8; 32] {
        let mut out = [0; 32];
        for (at, chunk) in out.chunks_mut(8).enumerate() {
            chunk.copy_from_slice(&(self.0 ^ at as u64).to_le_bytes());
        }
        out
    }
}

fn lend(file: &mut VarlitFile) {
    if file.spec().hash_chain().is_some() {
        file.set_chain_hash(Box::<Fnv>::default()).expect("lend");
    }
}

fn specs() -> Vec<(&'static str, FormatSpec)> {
    let plain = Plain::spec();
    let single =
        varlit::CommitPolicy::TransactionMarker(TransactionMarkerMode::OnFlushSingleBarrier);
    let linked = varlit::CommitPolicy::TransactionMarker(TransactionMarkerMode::OnFlushLinked);
    let marked = plain
        .with_liveness_policy(LivenessPolicy::FooterFlags)
        .with_recovery_policy(RecoveryPolicy::MarkTail);
    [
        ("plain", plain),
        ("single barrier", plain.with_commit_policy(single)),
        (
            "linked",
            plain
                .with_anchors(AnchorPolicy::every(12, true))
                .with_commit_policy(linked),
        ),
        ("marked", marked),
        (
            "marked, segments",
            marked.with_index_policy(IndexPolicy::BlockOffsetChain.with_segment_on_flush(true)),
        ),
        (
            "marked, chained",
            marked.with_hash_chain(HashChain::custom(200)),
        ),
        ("chained", plain.with_hash_chain(HashChain::custom(200))),
        (
            "anchored",
            plain.with_anchors(AnchorPolicy::every(12, true)),
        ),
    ]
    .map(|(name, spec)| (name, spec.with_computed_schema_hash()))
    .to_vec()
}

/// The ids of a file's rows, in order, each with the value that was written.
fn rows(file: &VarlitFile, context: &str) -> Vec<u64> {
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer).expect("a record walk");
    map.fill()
        .unwrap_or_else(|error| panic!("{context}: {error}"));
    let (mut scratch, mut read, mut ids) = (Vec::new(), Row::empty(), Vec::new());
    let entries = map.entries();
    assert_eq!(
        entries.len(),
        file.record_count().expect("a count"),
        "{context}: a count of records it does not list"
    );
    for entry in entries.iter().filter(|entry| entry.block_id() == Row::ID) {
        file.decode_block_into(entry, &mut scratch, &mut read)
            .unwrap_or_else(|error| panic!("{context}: {error}"));
        assert_eq!(read, row(read.id), "{context}: a value nothing wrote");
        ids.push(read.id);
    }
    ids
}

type Route = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;
const ROUTES: [(&str, Route); 3] = [
    ("open", |spec, path| VarlitFile::open(spec, path)),
    ("open_recover", |spec, path| {
        VarlitFile::open_recover(spec, path)
    }),
    ("open_lazy", |spec, path| VarlitFile::open_lazy(spec, path)),
];

/// A file a writer died on: `committed` rows a commit covers and three it
/// does not, with where each of those starts and ends.
fn abandoned(spec: FormatSpec, path: &Path, committed: u64) -> (Vec<u8>, Vec<(usize, usize)>) {
    let mut file = VarlitFile::create(spec, path).expect("create");
    lend(&mut file);
    for id in 0..committed {
        file.push(&row(id)).expect("push");
    }
    if committed > 0 {
        file.commit_durable().expect("commit");
    }
    let mut tail = Vec::new();
    for id in committed..committed + 3 {
        let info = file.push_info(&row(id)).expect("push");
        let payload = info.payload_offset as usize;
        tail.push((
            info.record_offset as usize,
            payload + info.payload_len as usize,
        ));
    }
    let bytes = std::fs::read(path).expect("read");
    drop(file);
    (bytes, tail)
}

fn check(spec: FormatSpec, path: &Path, left: &[u8], committed: u64, context: &str) {
    let mut found = Vec::new();
    for (route, open) in ROUTES {
        let context = format!("{context}, {route}");
        std::fs::write(path, left).expect("write");
        let reader = VarlitFile::open_readonly(spec, path)
            .unwrap_or_else(|error| panic!("{context}: a reader: {error}"));
        let seen = rows(&reader, &context);
        assert!(
            seen.iter().copied().eq(0..committed),
            "{context}: a reader sees {seen:?}"
        );
        drop(reader);

        let mut file = match open(spec, path) {
            Ok(file) => file,
            // It opens only a file it need not walk, and leaves another alone.
            Err(_) if route == "open_lazy" => {
                assert_eq!(std::fs::read(path).expect("read"), left, "{context}");
                continue;
            }
            Err(error) => panic!("{context}: {error}"),
        };
        file.verify_all()
            .unwrap_or_else(|error| panic!("{context}: what it kept: {error}"));
        let kept = rows(&file, &context);
        assert!(
            kept.iter().copied().eq(0..kept.len() as u64) && kept.len() as u64 >= committed,
            "{context}: {kept:?} of {committed}"
        );
        // It goes on, and the next open finds the same and what it added.
        lend(&mut file);
        file.push(&row(100)).expect("push");
        file.commit_durable()
            .unwrap_or_else(|error| panic!("{context}: a commit: {error}"));
        if spec.hash_chain().is_some() {
            file.verify_chain(None, None)
                .unwrap_or_else(|error| panic!("{context}: the chain: {error}"));
        }
        file.close().expect("close");
        let file = VarlitFile::open(spec, path)
            .unwrap_or_else(|error| panic!("{context}: the next open: {error}"));
        file.verify_all()
            .unwrap_or_else(|error| panic!("{context}: the next open: {error}"));
        let mut then = kept.clone();
        then.push(100);
        assert_eq!(rows(&file, &context), then, "{context}");
        found.push(kept);
    }
    assert!(
        found.windows(2).all(|two| two[0] == two[1]),
        "{context}: the routes keep different records: {found:?}"
    );
}

#[test]
fn every_shape_of_an_uncommitted_tail_opens_by_every_route() {
    std::thread::scope(|scope| {
        for (name, spec) in specs() {
            scope.spawn(move || {
                let dir = tempfile::tempdir().expect("a directory");
                let path = dir.path().join("file");
                for committed in [0, 2] {
                    let (bytes, tail) = abandoned(spec, &path, committed);
                    let start = tail[0].0;
                    for len in start..=bytes.len() {
                        let context = format!("{name}, {committed} committed, cut at {len}");
                        check(spec, &path, &bytes[..len], committed, &context);
                    }
                    for (at, (record, end)) in tail.iter().enumerate() {
                        let context = format!("{name}, {committed} committed, hole in {at}");
                        let mut holed = bytes.clone();
                        holed[record + 32..*end].fill(0);
                        check(spec, &path, &holed, committed, &context);
                        // Its header lost as well.
                        holed[*record..*end].fill(0);
                        check(spec, &path, &holed, committed, &context);
                    }
                }
            });
        }
    });
}

/// The last append can lose a part of its header and its end. What is left of
/// the header may name a record of no block, and one large enough to be stored
/// in chunks: it is the torn append all the same.
#[test]
fn a_last_record_without_its_end_and_a_part_of_its_header_is_a_torn_tail() {
    const LARGE: u64 = 30_000;
    let mut specs = specs();
    let bare = specs[0].1.with_integrity_policy(IntegrityPolicy::None);
    specs.push(("no checksums", bare.with_computed_schema_hash()));
    std::thread::scope(|scope| {
        for (name, spec) in specs {
            scope.spawn(move || {
                let dir = tempfile::tempdir().expect("a directory");
                let path = dir.path().join("file");
                let mut file = VarlitFile::create(spec, &path).expect("create");
                lend(&mut file);
                file.push(&row(0)).expect("push");
                file.commit_durable().expect("commit");
                let info = file.push_info(&row(LARGE)).expect("push");
                // Its header lies before the first anchor: at the offset it
                // names.
                let header = info.record_offset as usize;
                let bytes = std::fs::read(&path).expect("read");
                drop(file);
                for (cut, at) in [1, 5000]
                    .into_iter()
                    .flat_map(|cut| [2, 4, 6, 8, 16, 24].map(|at| (cut, at)))
                {
                    for lost in [header..header + at, header + at..header + 32] {
                        let context = format!("{name}, {cut} short, header without {lost:?}");
                        let mut left = bytes[..bytes.len() - cut].to_vec();
                        left[lost].fill(0);
                        for (route, open) in &ROUTES[..2] {
                            let context = format!("{context}, {route}");
                            std::fs::write(&path, &left).expect("write");
                            let mut file = open(spec, &path)
                                .unwrap_or_else(|error| panic!("{context}: {error}"));
                            assert_eq!(rows(&file, &context), [0], "{context}");
                            lend(&mut file);
                            file.push(&row(100)).expect("push");
                            file.commit_durable().expect("commit");
                            file.verify_all()
                                .unwrap_or_else(|error| panic!("{context}: {error}"));
                            assert_eq!(rows(&file, &context), [0, 100], "{context}");
                        }
                    }
                }
            });
        }
    });
}

/// With a footer per record a record is committed when it is whole. An open
/// that starts at an anchor counts the records before it from the anchor, and
/// lists them when the record over the anchor is the torn one.
#[test]
fn a_reader_lists_the_records_before_an_anchor_in_a_torn_record() {
    let spec = Plain::spec()
        .with_commit_policy(varlit::CommitPolicy::RecordFooter)
        .with_anchors(AnchorPolicy::every(12, true))
        .with_computed_schema_hash();
    let dir = tempfile::tempdir().expect("a directory");
    let path = dir.path().join("file");
    let mut file = VarlitFile::create(spec, &path).expect("create");
    let mut starts = Vec::new();
    for id in 0..24 {
        starts.push(file.push_info(&row(id * 4)).expect("push").record_offset);
    }
    file.sync().expect("sync");
    let bytes = std::fs::read(&path).expect("read");
    drop(file);
    let mut listed = 0;
    for len in starts[1] as usize..=bytes.len() {
        std::fs::write(&path, &bytes[..len]).expect("write");
        let context = format!("cut at {len}");
        match VarlitFile::open_readonly(spec, &path) {
            Ok(file) => {
                let ids = rows(&file, &context);
                assert!(
                    ids.iter()
                        .copied()
                        .eq((0..ids.len() as u64).map(|id| id * 4))
                );
                assert!(!ids.is_empty(), "{context}: nothing listed");
                listed += 1;
            }
            Err(Error::CorruptTail { .. }) => {}
            Err(error) => panic!("{context}: {error}"),
        }
    }
    assert!(listed > 24, "only {listed} opened");
}
