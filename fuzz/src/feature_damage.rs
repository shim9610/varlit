//! Native files with the optional structures of the format, damaged and
//! opened by every route: header slots, liveness flags, anchors, index
//! segments, single-barrier and linked commits, hash chains, typed
//! references and chunked records in append logs, and a log region with keyed
//! storage, a matrix and a hash chain. Every format has a big-endian twin.
//!
//! An input picks a format, damages a copy of a valid file of it at places
//! named by structure, and may put the checksums right afterwards. The
//! oracle is the undamaged file and a full scan that verifies every record:
//!
//! - A record a read returns is one that was written, and the records a
//!   handle shows are in the order they were written.
//! - When the scan accepts the damaged file, every other route refuses it or
//!   shows the same.
//! - A chain that verifies against a head kept outside the file proves its
//!   records, whatever was resealed.
//! - A writer open that refuses the file leaves its bytes as they were. One
//!   that accepts it loses no record before the damage, appends, and the
//!   file opens again with what the writer showed.
//! - `defragment` keeps every record that is not marked dead, or fails and
//!   leaves the file as it was.
//!
//! A format without record checksums, and a file whose checksums were put
//! right or happen to hold over changed bytes, owe only an end to every
//! call, and the chain and refusal rules, which need no record checksum.

use std::ops::Range;
use std::path::Path;

use varlit::{
    AnchorPolicy, ChainHash, ChainHead, CommitPolicy, Endian, FormatSpec, HashChain, HeaderSlots,
    IntegrityPolicy, IntegrityVerification, KeyRef, LivenessPolicy, MatrixDimensions, MatrixKey,
    MatrixRef, MatrixRegion, RecordIndexEntry, RecordRange, RecordRef, RecoveryPolicy,
    TransactionMarkerMode, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format,
};

use crate::native_bytes::{self, Shape};

varlit_format! {
    pub format FuzzStoredFormat {
        magic: b"FZSTORED";
        version: 1;
        limits {
            file_len: 8_388_608;
            records: 4_096;
            index_bytes: 1_048_576;
            scan_bytes: 16_777_216;
            record_payload: 1_048_576;
            logical_payload: 1_048_576;
            materialized_bytes: 4_194_304;
            segments: 256;
            matrix_dimension: 64;
            matrix_cells: 4_096;
            matrix_bitmap: 65_536;
            matrix_crc: 65_536;
            matrix_metadata: 262_144;
            matrix_slot_region: 1_048_576;
            mmap: 8_388_608;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        ring_bytes: 69_632;
        log_storage: region;
        keyed_storage: in_place;
        hash_chain: custom(200);
        header_slots { capacity: 256; integrity: rolling; blocks: [Mark, Memo]; }
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [cells]; };
        blocks {
            fixed Tick(id = 1) { value: u64, other: u32, }
            variable Blob(id = 2) { value: u64, bytes: Vec<u8>, }
            variable Link(id = 3) {
                value: u64,
                tick: RecordRef<Tick>,
                blobs: RecordRange<Blob>,
            }
            variable Mark(id = 4) { round: u64, label: String, }
            variable Memo(id = 5) { round: u64, }
            variable Entry(id = 6, key = [key]) { key: u64, round: u64, bytes: Vec<u8>, }
            matrix Cell(id = 7, dims = [row, col], category = cells, tile = [4, 4]) {
                value: u64,
            }
            variable Place(id = 8) {
                value: u64,
                entry: KeyRef<Entry>,
                cells: MatrixRef<Cell>,
            }
        }
    }
}

varlit_format! {
    pub struct FuzzLogFormat {
        magic: b"FZLOGFMT";
        version: 1;
        limits {
            file_len: 2_097_152;
            records: 4_096;
            index_bytes: 1_048_576;
            scan_bytes: 4_194_304;
            record_payload: 1_048_576;
            logical_payload: 1_048_576;
            materialized_bytes: 4_194_304;
            segments: 256;
            matrix_dimension: 16;
            matrix_cells: 256;
            matrix_bitmap: 65_536;
            matrix_crc: 65_536;
            matrix_metadata: 65_536;
            matrix_slot_region: 1_048_576;
            mmap: 2_097_152;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: linear;
        recovery: truncate_tail;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(on_flush);
        blocks: [Tick, Blob, Link, Mark, Memo];
    }
}

const FORMATS: usize = 10;
/// The record of a hash chain's link (`docs/spec.md`, "Hash chain").
const CHAIN_LINK_ID: u32 = 0xffff_fff2;
/// Commits of a valid file, and entries and cells of the stored formats.
const ROUNDS: u64 = 5;
/// The length of the blob that is stored in chunks.
const CHUNKED_LEN: usize = 66_000;
const KEYS: u64 = 6;
const SIDE: u64 = 4;
/// The value of the record a writer appends to a damaged file.
const APPENDED: u64 = 1 << 32;
/// No handle on a file of these sizes walks more records than this.
const WALK_LIMIT: usize = 1 << 16;

/// The format an input picks. Even ones are little-endian, each followed by
/// its big-endian twin.
fn spec(format: usize) -> FormatSpec {
    let slots = |integrity| {
        let mut slots = HeaderSlots::NONE;
        slots.capacity = 256;
        slots.integrity = integrity;
        slots.blocks = &[Mark::ID, Memo::ID];
        slots
    };
    let log = FuzzLogFormat::spec();
    let spec = match format / 2 {
        // Everything `defragment` works with.
        0 => log
            .with_index_policy(log.index_policy().with_segment_on_flush(true))
            .with_liveness_policy(LivenessPolicy::FooterFlags)
            .with_header_slots(slots(varlit::HeaderSlotIntegrity::Rolling))
            .with_anchors(AnchorPolicy::every(12, true)),
        // A chain, single-barrier commits and a sealed header region.
        1 => log
            .with_commit_policy(CommitPolicy::TransactionMarker(
                TransactionMarkerMode::ExplicitSingleBarrier,
            ))
            .with_hash_chain(HashChain::custom(200))
            .with_header_slots(slots(varlit::HeaderSlotIntegrity::Sealed))
            .with_anchors(AnchorPolicy::every(11, true)),
        // Linked commits under a chain, a marked tail's opposite: no footers.
        2 => log
            .with_index_policy(log.index_policy().with_block_offset_chain(false))
            .with_commit_policy(CommitPolicy::TransactionMarker(
                TransactionMarkerMode::OnFlushLinked,
            ))
            .with_hash_chain(HashChain::custom(200))
            .with_anchors(AnchorPolicy::every(11, true)),
        // No record checksums, a tail kept and marked after a crash.
        3 => log
            .with_integrity_policy(IntegrityPolicy::None)
            .with_commit_policy(CommitPolicy::TransactionMarker(
                TransactionMarkerMode::Explicit,
            ))
            .with_liveness_policy(LivenessPolicy::FooterFlags)
            .with_recovery_policy(RecoveryPolicy::MarkTail)
            .with_header_slots(slots(varlit::HeaderSlotIntegrity::None))
            .with_anchors(AnchorPolicy::every(11, true)),
        // A log region, keyed records and a matrix. A header region makes the
        // header longer than the first record.
        _ => FuzzStoredFormat::spec(),
    };
    let endian = if format.is_multiple_of(2) {
        Endian::Little
    } else {
        Endian::Big
    };
    spec.with_endian(endian).with_computed_schema_hash()
}

/// FNV-1a 64 spread over 32 bytes: an application's hash, which no damage
/// here recomputes.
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
        for (at, chunk) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            *chunk = (self.0 ^ at as u64).to_le_bytes();
        }
        out
    }
}

/// Lends the handle the format's hash, when it has a chain.
pub fn lend(file: &mut VarlitFile) {
    if file.spec().hash_chain().is_some() {
        file.set_chain_hash(Box::<Fnv>::default())
            .expect("the declared hash is accepted");
    }
}

/// A record of the log as it was written. Its `value` is its index here.
#[derive(Clone, Debug, PartialEq)]
enum Record {
    Tick(Tick),
    Blob(Blob),
    Link(Link),
    Place(Place),
}

fn tick(value: u64) -> Tick {
    Tick {
        value,
        other: !(value as u32),
    }
}

fn blob(value: u64, len: usize) -> Blob {
    Blob {
        value,
        bytes: (0..len).map(|at| (at as u64 * 31 + value) as u8).collect(),
    }
}

fn mark(round: u64) -> Mark {
    Mark {
        round,
        label: format!("round {round}"),
    }
}

fn entry(key: u64, round: u64) -> Entry {
    Entry {
        key,
        round,
        // The first key's value takes overflow pages.
        bytes: vec![(key * 16 + round) as u8; if key == 0 { 5_000 } else { 40 }],
    }
}

fn cell(row: u64, col: u64, round: u64) -> Cell {
    Cell {
        value: (round << 32) | (row << 8) | col | 1 << 48,
    }
}

/// A structure of the file damage can aim at.
#[derive(Clone, Debug)]
struct Spot {
    range: Range<usize>,
    /// Whether the range is an offset range of the log, which flows around
    /// the anchors, instead of one of the file.
    logical: bool,
}

/// Classes of structures, which the damage bytes name by index.
const HEADER: usize = 0;
const SLOTS: usize = 1;
const LIVENESS: usize = 2;
const PUBLISHED: usize = 3;
const ANCHOR: usize = 4;
const MARKER: usize = 5;
const SEGMENT: usize = 6;
const CHAIN: usize = 7;
const REFERENCE: usize = 8;
const CHUNKED: usize = 9;
const RECORD: usize = 10;
const STORAGE: usize = 11;
const CLASSES: usize = 12;

/// A valid file of a format, and what it holds.
struct Fixture {
    spec: FormatSpec,
    shape: Shape,
    /// The file as a crash leaves it: the writer open, a record after the
    /// last commit.
    crashed: Vec<u8>,
    /// The file after its writer closed it.
    closed: Vec<u8>,
    /// The file after its second commit, for a reader that follows.
    early: Vec<u8>,
    written: Vec<Record>,
    sequences: Vec<u64>,
    /// Records the last commit covers, and those the last durable one does.
    committed: usize,
    durable: usize,
    /// Where the marker of the last durable commit lies in the log.
    durable_end: usize,
    /// The newest head, kept outside the file, and the records it covers.
    head: Option<ChainHead>,
    spots: Vec<Vec<Spot>>,
}

impl Fixture {
    fn stored(&self) -> bool {
        self.spec.has_matrix_blocks()
    }

    fn checked(&self) -> bool {
        self.spec.integrity_policy() != IntegrityPolicy::None
    }

    fn sequence_of(&self, value: u64) -> Option<u64> {
        self.sequences.get(usize::try_from(value).ok()?).copied()
    }
}

fn fixture(format: usize) -> &'static Fixture {
    static FILES: [std::sync::OnceLock<Fixture>; FORMATS] =
        [const { std::sync::OnceLock::new() }; FORMATS];
    FILES[format].get_or_init(|| build(spec(format)))
}

fn build(spec: FormatSpec) -> Fixture {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let path = dir.path().join("valid.varlit");
    let stored = spec.has_matrix_blocks();
    let mut file = if stored {
        VarlitFile::create_with_dims(
            spec,
            &path,
            MatrixDimensions::from_pairs([("row", SIDE), ("col", SIDE)]),
        )
    } else {
        VarlitFile::create(spec, &path)
    }
    .expect("create");
    lend(&mut file);

    let mut written: Vec<Record> = Vec::new();
    let mut sequences = Vec::new();
    let mut ticks: Vec<RecordRef<Tick>> = Vec::new();
    let mut blobs: Vec<RecordRef<Blob>> = Vec::new();
    let mut push = |file: &mut VarlitFile, record: Record| {
        let info = match &record {
            Record::Tick(tick) => file.push_info(tick),
            Record::Blob(blob) => file.push_info(blob),
            Record::Link(link) => file.push_info(link),
            Record::Place(place) => file.push_info(place),
        }
        .expect("push");
        match &record {
            Record::Tick(_) => ticks.push(RecordRef::from_append(&info)),
            Record::Blob(_) => blobs.push(RecordRef::from_append(&info)),
            _ => {}
        }
        written.push(record);
        sequences.push(info.sequence);
        (ticks.clone(), blobs.clone(), info.record_offset)
    };
    let mut next = 0u64;
    let mut dead = Vec::new();
    let (mut early, mut committed, mut durable, mut durable_end) = (Vec::new(), 0, 0, 0);
    for round in 1..=ROUNDS {
        if spec.header_slots().is_declared() {
            file.write_header_block(&mark(round)).expect("a slot");
            file.write_header_block(&Memo { round }).expect("a slot");
        }
        for _ in 0..3 {
            push(&mut file, Record::Tick(tick(next)));
            next += 1;
        }
        // One record longer than 64 KiB, stored in chunks, where records
        // have checksums.
        let long = if round == 2 && spec.integrity_policy() != IntegrityPolicy::None {
            CHUNKED_LEN
        } else {
            700
        };
        push(&mut file, Record::Blob(blob(next, 90)));
        let (ticks, blobs, offset) = push(&mut file, Record::Blob(blob(next + 1, long)));
        push(
            &mut file,
            Record::Link(Link {
                value: next + 2,
                tick: ticks[round as usize],
                blobs: RecordRange::new(
                    blobs[blobs.len().saturating_sub(4)],
                    *blobs.last().unwrap(),
                )
                .expect("a range"),
            }),
        );
        next += 3;
        if spec.liveness_policy() == LivenessPolicy::FooterFlags && round % 2 == 0 {
            // The round's second blob.
            dead.push(offset);
        }
        if stored {
            for key in 0..KEYS {
                file.put_keyed(&entry(key, round)).expect("put");
            }
            for row in 0..SIDE {
                for col in 0..SIDE {
                    file.put_matrix_cell(MatrixKey::new(row, col), &cell(row, col, round))
                        .expect("a cell");
                }
            }
            push(
                &mut file,
                Record::Place(Place {
                    value: next,
                    entry: KeyRef::new(round % KEYS),
                    cells: MatrixRef::new(MatrixRegion::new(0..2, 1..4)),
                }),
            );
            next += 1;
            file.sync().expect("sync");
            durable = next as usize;
        } else if round == ROUNDS {
            // The last commit takes no barrier of its own.
            file.commit().expect("commit");
        } else {
            file.commit_durable().expect("commit");
            durable = next as usize;
            durable_end = log_end(&file);
        }
        committed = next as usize;
        if round == 2 {
            early = std::fs::read(&path).expect("read");
        }
    }
    let head = spec
        .hash_chain()
        .map(|_| file.chain_head().expect("a head").expect("a head"));
    if spec.header_slots().integrity == varlit::HeaderSlotIntegrity::Sealed {
        file.seal_header_slots().expect("seal");
    }
    if spec.liveness_policy() == LivenessPolicy::FooterFlags {
        for offset in dead {
            file.mark_record_dead(offset).expect("a mark");
        }
    }
    push(&mut file, Record::Tick(tick(next)));
    let crashed = std::fs::read(&path).expect("read");
    drop(file);
    let closed = std::fs::read(&path).expect("read");

    let (shape, spots) = survey(spec, &path, &crashed);
    Fixture {
        spec,
        shape,
        crashed,
        closed,
        early,
        written,
        sequences,
        committed,
        durable,
        durable_end,
        head,
        spots,
    }
}

/// The logical end of what `file` shows.
fn log_end(file: &VarlitFile) -> usize {
    file.committed_len() as usize
}

/// Where the structures of a valid file are: its records as framing finds
/// them, its anchors and the blocks of its header.
fn survey(spec: FormatSpec, path: &Path, bytes: &[u8]) -> (Shape, Vec<Vec<Spot>>) {
    let file = VarlitFile::open_readonly(spec, path).expect("the valid file opens");
    // Magic, container marker, version, endian, flags and schema hash, then
    // the length of the extensions and those, in a format that has any.
    let mut fixed = spec.magic().len() + 6 + 2 + 1 + 1 + 8;
    let mut start = fixed;
    let layout = file.anchor_layout();
    if layout.is_none_or(|layout| layout.start() as usize != fixed) {
        let extensions = u32::from_le_bytes(bytes[fixed..fixed + 4].try_into().expect("four"));
        fixed += 4;
        start = fixed + extensions as usize;
    }
    let anchors = layout.map(|layout| {
        assert_eq!(layout.start() as usize, start);
        (layout.block() as usize, layout.hole() as usize)
    });
    let mut shape = Shape {
        start,
        anchors: anchors.filter(|(block, _)| start + block < bytes.len()),
        footer: None,
        checked: spec.integrity_policy() != IntegrityPolicy::None,
        records: Vec::new(),
        chunks: Vec::new(),
    };
    let log = shape.logical(bytes);
    let len = |at: usize| u64::from_le_bytes(log[at + 16..at + 24].try_into().expect("eight"));
    if log[start + 32 + len(start) as usize..].starts_with(b"VRF1") {
        shape.footer = Some(match spec.liveness_policy() {
            LivenessPolicy::FooterFlags => 28,
            _ => 32,
        });
    }
    let footer = if shape.footer.is_some() { 32 } else { 0 };
    let mut spots = vec![Vec::new(); CLASSES];
    let physical = |range: Range<usize>| Spot {
        range,
        logical: false,
    };
    let logical = |range: Range<usize>| Spot {
        range,
        logical: true,
    };
    spots[HEADER].push(physical(0..fixed));
    for (class, magic) in [(SLOTS, b"VHSL"), (LIVENESS, b"VLIV"), (PUBLISHED, b"VPUB")] {
        if let Some(payload) = native_bytes::header_block(bytes, start, magic) {
            spots[class].push(physical(payload.clone()));
            spots[HEADER].push(physical(payload.start - 8..payload.start));
        }
    }
    for anchor in shape.anchor_ranges(bytes.len()) {
        // The fixed fields, the open summary and the checksum: the padding
        // between holds nothing.
        spots[ANCHOR].push(physical(anchor.start..anchor.start + 48));
        spots[ANCHOR].push(physical(anchor.start + 48..anchor.start + 160));
        spots[ANCHOR].push(physical(anchor.end - 4..anchor.end));
    }
    let mut at = start;
    while at + 32 <= log.len() {
        let payload = at + 32..at + 32 + len(at) as usize;
        let end = payload.end + footer;
        assert!(
            end <= log.len(),
            "a record of the valid file does not frame"
        );
        shape.records.push(at);
        let id = u32::from_le_bytes(log[at..at + 4].try_into().expect("four"));
        let class = match id {
            varlit::__private::COMMIT_BLOCK_ID => MARKER,
            varlit::__private::SEGMENT_BLOCK_ID => SEGMENT,
            CHAIN_LINK_ID => CHAIN,
            Link::ID | Place::ID => REFERENCE,
            Tick::ID => RECORD,
            Blob::ID if log[payload.clone()].starts_with(b"VRCK") => CHUNKED,
            Blob::ID => RECORD,
            _ => STORAGE,
        };
        spots[class].push(logical(at..payload.start));
        if class == CHUNKED {
            spots[class].push(logical(payload.start..payload.start + 56));
        }
        if class == STORAGE {
            // Long payloads whose first bytes matter most: the metadata of
            // the matrix, of keyed storage and of the log region, the ring's
            // headers and frames, pages, and the chunks of the region.
            spots[class].push(logical(payload.start..payload.end.min(payload.start + 512)));
            if let Some(area) = log[payload.clone()].windows(4).position(|w| w == b"VLGR") {
                let area = payload.start + area;
                spots[class].push(logical(area..area + 40));
                spots[class].push(logical(area + 40..area + 160));
            }
            if (1..=Place::ID).contains(&log[payload.clone()].first().map_or(0, |id| (*id).into()))
                && log[payload.start + 1..payload.start + 6] == [0, 0, 0, 1, 0]
            {
                shape.chunks.push(payload.clone());
                let mut inner = payload.start;
                while inner + 32 <= payload.end && log[inner] != 0 {
                    let end = inner + 32 + len(inner) as usize;
                    if end > payload.end {
                        break;
                    }
                    let class = match log[inner] {
                        3 | 8 => REFERENCE,
                        _ => RECORD,
                    };
                    spots[class].push(logical(inner..end));
                    inner = end;
                }
            }
        }
        if !payload.is_empty() {
            spots[class].push(logical(payload.clone()));
        }
        if footer != 0 {
            spots[class].push(logical(payload.end..end));
        }
        at = end;
    }
    // A format without a structure still spends the input on something.
    let all: Vec<Spot> = spots.iter().flatten().cloned().collect();
    for class in &mut spots {
        if class.is_empty() {
            class.clone_from(&all);
        }
    }
    (shape, spots)
}

/// What the damage did, as far as the oracle needs it.
struct Damage {
    /// Whether no checksum was put right, by the harness or by chance.
    honest: bool,
    /// The same in a format with record checksums: the file's checksums still
    /// tell the damage.
    strict: bool,
    /// Whether every changed byte is one of a user record that a completed
    /// barrier covered before the last commit marker was written.
    durable_records: bool,
}

/// The input, a byte at a time.
struct Input<'a>(&'a [u8]);

impl Input<'_> {
    fn byte(&mut self) -> u8 {
        let (first, rest) = self.0.split_first().unwrap_or((&0, &[]));
        self.0 = rest;
        *first
    }

    fn short(&mut self) -> usize {
        usize::from(u16::from_le_bytes([self.byte(), self.byte()]))
    }
}

/// Applies up to four pieces of damage to `bytes`. Each takes a kind, a
/// class of structure, which one of it and an offset inside it.
fn damage(fixture: &Fixture, bytes: &mut Vec<u8>, reseal: bool, input: &mut Input<'_>) -> Damage {
    let pristine = bytes.clone();
    let mut durable_records = true;
    for _ in 0..4 {
        if input.0.is_empty() {
            break;
        }
        let (kind, class) = (input.byte() % 8, usize::from(input.byte()) % CLASSES);
        let spots = &fixture.spots[class];
        let spot = &spots[usize::from(input.byte()) % spots.len()];
        let within = input.short() % spot.range.len();
        let at = |index: usize| {
            let at = spot.range.start + within + index;
            if spot.logical {
                fixture.shape.physical(at)
            } else {
                at
            }
        };
        let room = spot.range.len() - within;
        durable_records &= spot.logical
            && matches!(class, REFERENCE | CHUNKED | RECORD)
            && spot.range.end <= fixture.durable_end
            && matches!(kind, 0..=3);
        let set = |bytes: &mut Vec<u8>, index: usize, value: u8| {
            if let Some(byte) = bytes.get_mut(at(index)) {
                *byte = value;
            }
        };
        match kind {
            // Bytes of the input.
            0 => {
                for index in 0..(usize::from(input.byte()) % 16 + 1).min(room) {
                    let value = input.byte();
                    set(bytes, index, value);
                }
            }
            // One bit.
            1 => {
                let bit = input.byte() % 8;
                if let Some(byte) = bytes.get_mut(at(0)) {
                    *byte ^= 1 << bit;
                }
            }
            // A page that never reached storage.
            2 => {
                for index in 0..(usize::from(input.byte()) * 16 + 1).min(room) {
                    set(bytes, index, 0);
                }
            }
            // A word: near its own value, the place of another structure,
            // small or huge.
            3 => {
                let old: [u8; 8] =
                    std::array::from_fn(|index| bytes.get(at(index)).copied().unwrap_or(0));
                let (how, by) = (input.byte(), input.byte());
                let all = &fixture.shape.records;
                let value = match how % 4 {
                    0 => u64::from_le_bytes(old)
                        .wrapping_add(u64::from(by))
                        .wrapping_sub(128),
                    1 => all[usize::from(by) % all.len()] as u64,
                    2 => u64::from(by),
                    _ => u64::MAX - u64::from(by),
                };
                for (index, byte) in value.to_le_bytes().into_iter().enumerate().take(room) {
                    set(bytes, index, byte);
                }
            }
            // The file ends here.
            4 => bytes.truncate(at(0)),
            // Another structure's bytes over this one's.
            5 | 6 => {
                let other = &fixture.spots[usize::from(input.byte()) % CLASSES];
                let other = &other[usize::from(input.byte()) % other.len()];
                for index in 0..other.range.len().min(4096) {
                    let from = other.range.start + index;
                    let from = if other.logical {
                        fixture.shape.physical(from)
                    } else {
                        from
                    };
                    let Some(value) = pristine.get(from).copied() else {
                        break;
                    };
                    // Kind 6 may run past this structure's end.
                    if kind == 5 && index >= room {
                        break;
                    }
                    set(bytes, index, value);
                }
            }
            // Bytes taken out, and everything after them moved up.
            _ => {
                let from = at(0).min(bytes.len());
                let to = (from + usize::from(input.byte()) + 1).min(bytes.len());
                bytes.drain(from..to);
            }
        }
    }
    if reseal {
        native_bytes::reseal(bytes, &fixture.shape);
        crate::log_region::reseal_areas(bytes);
        let pages = crate::hostile::pages(bytes);
        crate::hostile::reseal(bytes, &pages);
    }
    let honest = !reseal && !native_bytes::forged(bytes, &pristine, &fixture.shape);
    Damage {
        honest,
        strict: honest && fixture.checked(),
        durable_records,
    }
}

/// What a handle shows: enough to hold two routes to the same answer.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    /// The user records in log order, by value; `None` for one whose read
    /// failed.
    records: Vec<Option<u64>>,
    /// Whether the walk reached the end of the log.
    ended: bool,
    /// The blocks of the header region, and whether it is sealed.
    slots: [Option<Option<u64>>; 2],
    sealed: Option<bool>,
    /// The newest record of each block.
    tails: [Option<u64>; 3],
    keyed: Vec<Option<Option<u64>>>,
    cells: Vec<Option<u64>>,
}

impl Shown {
    fn whole(&self) -> bool {
        self.ended
            && self.records.iter().all(Option::is_some)
            && self.slots.iter().all(Option::is_some)
            && self.keyed.iter().all(Option::is_some)
            && self.cells.iter().all(Option::is_some)
    }
}

/// How a handle is held to what was written.
#[derive(Clone, Copy)]
struct Terms<'a> {
    fixture: &'a Fixture,
    strict: bool,
    /// Whether a rewrite moved the records, which leaves references to them
    /// dangling and drops the dead ones.
    moved: bool,
    /// The undamaged file: nothing may fail.
    pristine: bool,
    /// Whether a scan that verifies every record accepted the bytes.
    accepted: bool,
}

impl Terms<'_> {
    /// Holds a decoded record to the one written, and returns its value.
    fn written(&self, record: &Record, sequence: Option<u64>) -> u64 {
        let value = match record {
            Record::Tick(tick) => tick.value,
            Record::Blob(blob) => blob.value,
            Record::Link(link) => link.value,
            Record::Place(place) => place.value,
        };
        if self.strict {
            let expected = if value == APPENDED {
                Some(&Record::Tick(tick(APPENDED))) == Some(record)
            } else {
                usize::try_from(value)
                    .ok()
                    .and_then(|at| self.fixture.written.get(at))
                    == Some(record)
            };
            assert!(expected, "a read returned a record never written: {value}");
            // A record in chunks is checked chunk by chunk as it is read, and
            // its header by `verify_all` alone.
            let chunked = matches!(record, Record::Blob(blob) if blob.bytes.len() >= CHUNKED_LEN);
            if value != APPENDED
                && !chunked
                && let Some(sequence) = sequence
            {
                assert_eq!(self.fixture.sequence_of(value), Some(sequence));
            }
        }
        value
    }

    /// Resolves the references of a record that was read.
    fn resolve(&self, file: &VarlitFile, record: &Record) {
        let mut scratch = Vec::new();
        match record {
            Record::Link(link) => {
                let mut got = Tick::empty();
                match file.read_record_ref(&link.tick, &mut scratch, &mut got) {
                    Ok(()) => {
                        self.written(&Record::Tick(got), Some(link.tick.sequence()));
                    }
                    Err(error) => assert!(!self.pristine || self.moved, "a reference: {error}"),
                }
                let mut page = vec![Blob::empty(); 3];
                let (mut from, mut values) = (None, Vec::new());
                let ended = loop {
                    match file.read_record_range(&link.blobs, from, &mut scratch, &mut page) {
                        Ok(got) => {
                            for blob in &page[..got.filled] {
                                values.push(self.written(&Record::Blob(blob.clone()), None));
                            }
                            assert!(values.len() <= WALK_LIMIT, "a range does not end");
                            match got.next {
                                Some(next) => from = Some(next),
                                None => break true,
                            }
                        }
                        Err(error) => {
                            assert!(!self.pristine || self.moved, "a range: {error}");
                            break false;
                        }
                    }
                };
                if ended && self.strict && !self.moved {
                    let ends = link.blobs.first().sequence()..=link.blobs.last().sequence();
                    let expected: Vec<u64> = self
                        .fixture
                        .written
                        .iter()
                        .zip(&self.fixture.sequences)
                        .filter(|(record, sequence)| {
                            matches!(record, Record::Blob(_)) && ends.contains(sequence)
                        })
                        .map(|(record, _)| self.written(record, None))
                        .collect();
                    // A record whose block id is damaged is not one of the
                    // range's; only a pass over every record finds it.
                    assert!(
                        if self.accepted {
                            values == expected
                        } else {
                            values.iter().all(|value| expected.contains(value))
                        },
                        "a range shows {values:?}, {expected:?} were written"
                    );
                }
            }
            Record::Place(place) => {
                let mut got = Entry::empty();
                match file.read_key_ref(&place.entry, &mut got) {
                    Ok(()) => {
                        self.entry(*place.entry.key(), &got);
                    }
                    Err(error) => assert!(!self.pristine, "a key reference: {error}"),
                }
                let mut page = vec![Cell::empty(); 4];
                let (mut from, mut seen) = (None, 0);
                loop {
                    match file.read_matrix_ref(&place.cells, from, &mut page) {
                        Ok(got) => {
                            seen += got.filled;
                            assert!(seen <= WALK_LIMIT, "a region does not end");
                            match got.next {
                                Some(next) => from = Some(next),
                                None => break,
                            }
                        }
                        Err(error) => {
                            assert!(!self.pristine, "a matrix reference: {error}");
                            break;
                        }
                    }
                }
            }
            Record::Tick(_) | Record::Blob(_) => {}
        }
    }

    fn entry(&self, key: u64, got: &Entry) -> u64 {
        if self.strict {
            assert!(
                (1..=ROUNDS).any(|round| *got == entry(key, round)),
                "key {key} reads a value never written, of round {}",
                got.round
            );
        }
        got.round
    }

    /// Reads everything `file` shows.
    fn show(&self, file: &VarlitFile, probe: &[u8]) -> Shown {
        let failed = |what: &str, error: &varlit::Error| {
            assert!(!self.pristine, "the undamaged file refused {what}: {error}");
        };
        let mut records = Vec::new();
        let mut entries = Vec::new();
        let mut buffer = Vec::new();
        let mut scratch = Vec::new();
        let mut ended = match file.record_map(&mut buffer) {
            Ok(mut map) => loop {
                match map.advance() {
                    Ok(Some(entry)) => {
                        assert!(entries.len() <= WALK_LIMIT, "the walk does not end");
                        entries.push(entry.clone());
                    }
                    Ok(None) => break true,
                    Err(error) => {
                        failed("a walk", &error);
                        break false;
                    }
                }
            },
            Err(error) => {
                failed("a map", &error);
                false
            }
        };
        // The count a handle keeps, which positions resolve through, is the
        // number of records a walk finds.
        if ended && (self.strict || self.pristine) {
            match file.record_count() {
                // A damaged length can also lead the walk past records to the
                // very end. Then a pass over the records finds it.
                Ok(count) if entries.len() != count && verify(file).is_err() => ended = false,
                Ok(count) => assert_eq!(count, entries.len(), "the record count"),
                Err(error) => failed("its record count", &error),
            }
        }
        let mut last = None;
        for entry in &entries {
            let Some(read) = read_record(file, entry, &mut scratch) else {
                continue;
            };
            records.push(match read {
                Ok(record) => {
                    let value = self.written(&record, Some(entry.sequence()));
                    assert!(
                        !self.strict || last.is_none_or(|last| last < value),
                        "records out of order: {value} after {last:?}"
                    );
                    last = Some(value);
                    self.resolve(file, &record);
                    Some(value)
                }
                Err(error) => {
                    failed("a record", &error);
                    None
                }
            });
        }
        self.probe(file, probe);
        let mut slots = [Some(None), Some(None)];
        let mut sealed = Some(false);
        if self.fixture.spec.header_slots().is_declared() {
            let (mut mark_out, mut memo) = (Mark::empty(), Memo::empty());
            slots = [
                file.read_header_block(&mut mark_out)
                    .map(|found| found.then_some(mark_out.round))
                    .map_err(|error| failed("a header block", &error))
                    .ok(),
                file.read_header_block(&mut memo)
                    .map(|found| found.then_some(memo.round))
                    .map_err(|error| failed("a header block", &error))
                    .ok(),
            ];
            sealed = file.header_slots_sealed().ok();
            let _ = (file.header_slots_used(), file.header_slots_free_bytes());
            // The region is checked whatever the records' policy, but only
            // under a policy of its own that checks it.
            let checks = match self.fixture.spec.header_slots().integrity {
                varlit::HeaderSlotIntegrity::Rolling => true,
                varlit::HeaderSlotIntegrity::Sealed => sealed == Some(true),
                _ => false,
            };
            if self.strict && checks {
                for round in slots.iter().flatten().flatten() {
                    assert!((1..=ROUNDS).contains(round), "a header block of {round}");
                }
                if let Some(Some(round)) = slots[0] {
                    assert_eq!(mark_out, mark(round));
                }
            }
        }
        let tails = [Tick::ID, Blob::ID, Link::ID].map(|id| file.block_tail_offset(id));
        let (mut keyed, mut cells) = (Vec::new(), Vec::new());
        if self.fixture.stored() {
            for key in 0..KEYS {
                let mut got = Entry::empty();
                keyed.push(
                    file.get_keyed::<Entry>(&key, &mut got)
                        .map(|found| found.then(|| self.entry(key, &got)))
                        .map_err(|error| failed("a key", &error))
                        .ok(),
                );
            }
            for at in 0..SIDE * SIDE {
                let (row, col) = (at / SIDE, at % SIDE);
                let mut got = Cell::empty();
                let read = file.read_matrix_cell(MatrixKey::new(row, col), &mut got);
                if self.strict && read.is_ok() {
                    assert!(
                        got.value == 0 || (1..=ROUNDS).any(|round| got == cell(row, col, round)),
                        "cell ({row}, {col}) reads {:#x}, never written",
                        got.value
                    );
                }
                cells.push(
                    read.map(|()| got.value)
                        .map_err(|error| failed("a cell", &error))
                        .ok(),
                );
            }
        }
        self.chain(file, &records);
        Shown {
            records,
            ended,
            slots,
            sealed,
            tails,
            keyed,
            cells,
        }
    }

    /// Holds the chain to the head kept outside the file: when it verifies,
    /// every record the head covers is there and is the one written, even
    /// where the record checksums were put right.
    fn chain(&self, file: &VarlitFile, records: &[Option<u64>]) {
        let Some(head) = self.fixture.head else {
            return;
        };
        let _ = file.chain_head();
        let own = file.verify_chain(None, None);
        let held = file.verify_chain(None, Some(head));
        if self.pristine && records.len() >= self.fixture.committed {
            held.as_ref().expect("the undamaged chain verifies");
        }
        if held.is_ok() && !self.moved {
            assert!(own.is_ok(), "a chain verifies with a head and not without");
            let covered = self.fixture.committed;
            assert!(
                records.len() >= covered,
                "a chain verified {covered} records and {} are shown",
                records.len()
            );
            for (at, record) in records[..covered].iter().enumerate() {
                assert!(
                    record.is_none_or(|value| value == at as u64),
                    "a verified chain shows {record:?} at {at}"
                );
            }
        }
    }

    /// References, anchors and sequences the input makes up.
    fn probe(&self, file: &VarlitFile, probe: &[u8]) {
        let mut input = Input(probe);
        let records = &self.fixture.shape.records;
        let offset = match input.byte() % 3 {
            0 => records[usize::from(input.byte()) % records.len()] as u64,
            1 => input.short() as u64,
            _ => u64::from(input.byte()) << 56 | input.short() as u64,
        };
        let sequence = u64::from(input.byte());
        let (mut scratch, mut got) = (Vec::new(), Tick::empty());
        let reference = RecordRef::<Tick>::from_parts(offset, sequence);
        if file
            .read_record_ref(&reference, &mut scratch, &mut got)
            .is_ok()
        {
            self.written(&Record::Tick(got), (!self.moved).then_some(sequence));
        }
        if !self.fixture.stored() {
            let _ = file.seek_sequence(sequence);
        }
        let anchors = file.anchor_layout().map_or(0, |layout| {
            layout.anchors_before(file.committed_len()).min(256)
        });
        for k in 1..=anchors + 1 {
            if let Ok(Some(anchor)) = file.anchor(k) {
                assert!(anchor.k == k && anchor.record_start <= anchor.logical);
            }
        }
    }
}

/// Reads the user record `entry` names, or `None` for a record of the
/// format's own.
fn read_record(
    file: &VarlitFile,
    entry: &RecordIndexEntry,
    scratch: &mut Vec<u8>,
) -> Option<varlit::Result<Record>> {
    fn read<T: VarlitBlock + VarlitEmpty>(
        file: &VarlitFile,
        entry: &RecordIndexEntry,
        scratch: &mut Vec<u8>,
        wrap: fn(T) -> Record,
    ) -> Option<varlit::Result<Record>> {
        let mut out = T::empty();
        Some(
            file.decode_block_into(entry, scratch, &mut out)
                .map(|()| wrap(out)),
        )
    }
    match entry.block_id() {
        Tick::ID => read(file, entry, scratch, Record::Tick),
        Blob::ID => read(file, entry, scratch, Record::Blob),
        Link::ID => read(file, entry, scratch, Record::Link),
        Place::ID if file.spec().has_matrix_blocks() => read(file, entry, scratch, Record::Place),
        _ => None,
    }
}

fn verify(file: &VarlitFile) -> varlit::Result<()> {
    file.verify_all().map(drop)
}

/// Rewrites the file in place, so a reader that has it open keeps it.
fn put(path: &Path, bytes: &[u8]) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .expect("a scratch file");
    file.write_all(bytes).expect("a scratch file");
}

/// The seeds of the corpus: every format undamaged under every way of
/// opening it, and one damage of each class to each format, with the
/// checksums left and put right.
pub fn seeds() -> Vec<(String, Vec<u8>)> {
    let mut seeds = Vec::new();
    for format in 0..FORMATS as u8 {
        for how in [0, 1, 4, 5, 8, 13] {
            seeds.push((
                format!("undamaged-{format}-{how}"),
                vec![format, how, 0, 1, 2, 3, 4],
            ));
        }
        for class in 0..CLASSES as u8 {
            let kind = (class + format) % 8;
            let how = ((class + format + format / 2) & 1) | (class & 2) << 1;
            // One bit of the closed file, in the checksum of a small block.
            seeds.push((
                format!("flipped-{format}-{class}"),
                vec![format, 1, 0, class, 0, 9, 0, 1, class, 0, 4, 0, 0],
            ));
            for reseal in [0, 2] {
                seeds.push((
                    format!("damaged-{format}-{class}-{reseal}"),
                    vec![
                        format,
                        how | reseal,
                        0,
                        class,
                        0,
                        9,
                        0,
                        kind,
                        class,
                        class,
                        16,
                        0,
                        3,
                        21,
                    ],
                ));
            }
        }
    }
    seeds
}

/// How far an input got, for the tests that prove the harness reaches what
/// it is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reached {
    pub strict: bool,
    pub scan_accepted: bool,
    pub reader_accepted: bool,
    pub writer_accepted: bool,
    pub defragmented: bool,
    pub appended: bool,
}

/// Damages a valid file as `data` says and opens it by every route. The
/// first byte picks the format, the second how: bit 0 the file a crash left
/// or the closed one, bit 1 checksums put right, bits 2 and 3 what the
/// writer does (append, `defragment` and append, or either after a recovery
/// open). Four bytes then make up a reference; the rest is the damage. No
/// damage bytes read the undamaged file.
pub fn run(data: &[u8]) -> Reached {
    let mut input = Input(data);
    let fixture = fixture(usize::from(input.byte()) % FORMATS);
    let how = input.byte();
    let probe: [u8; 5] = std::array::from_fn(|_| input.byte());
    let pristine = input.0.is_empty();
    let closed = how & 1 != 0;
    let mut bytes = if closed {
        fixture.closed.clone()
    } else {
        fixture.crashed.clone()
    };
    let damage = damage(fixture, &mut bytes, !pristine && how & 2 != 0, &mut input);
    let mut terms = Terms {
        fixture,
        strict: damage.strict,
        moved: false,
        pristine,
        accepted: false,
    };
    let mut reached = Reached {
        strict: damage.strict,
        ..Reached::default()
    };
    let Ok(dir) = tempfile::tempdir() else {
        return reached;
    };
    let path = dir.path().join("damaged.varlit");
    let spec = fixture.spec;

    // A reader that opened the file early and follows it.
    put(&path, &fixture.early);
    let mut follower = VarlitFile::open_readonly(spec, &path).expect("an earlier file opens");
    lend(&mut follower);
    put(&path, &bytes);
    match follower.follow() {
        Ok(_) => {
            terms.show(&follower, &probe);
        }
        Err(error) => assert!(!pristine, "the undamaged file refused a follow: {error}"),
    }
    drop(follower);

    // The defined meaning of the bytes: a scan that verifies every record.
    let verifying = spec.with_read_limits(
        spec.read_limits()
            .with_integrity_verification(IntegrityVerification::AtOpen),
    );
    let mut scan_end = 0;
    let scan = VarlitFile::open_readonly_scan(verifying, &path)
        .ok()
        .and_then(|mut file| {
            lend(&mut file);
            let shown = terms.show(&file, &probe);
            scan_end = file.committed_len();
            verify(&file).ok().map(|()| shown)
        })
        .filter(|shown| {
            // See the count in `show` for a walk that ends early.
            shown.ended && shown.records.iter().all(Option::is_some)
        });
    terms.accepted = scan.is_some();
    reached.scan_accepted = scan.is_some();
    if pristine {
        let scan = scan.as_ref().expect("the undamaged file scans");
        assert!(scan.whole(), "{scan:?}");
        // A linked commit without a barrier is published with the next one
        // that has one; a writer finds it by its link.
        let readable = if spec.commit_policy().linked() {
            fixture.durable
        } else {
            fixture.committed
        };
        let expected: Vec<_> = (0..readable as u64).map(Some).collect();
        assert_eq!(scan.records, expected);
    }

    let mut entries = Vec::new();
    let mut held = Vec::new();
    let routes: [(&str, varlit::Result<VarlitFile>); 4] = [
        ("open_readonly", VarlitFile::open_readonly(spec, &path)),
        (
            "open_readonly_with_scratch",
            VarlitFile::open_readonly_with_scratch(spec, &path, &mut entries),
        ),
        (
            "open_readonly_without_directory",
            VarlitFile::open_readonly_without_directory(spec, &path, &mut held),
        ),
        (
            "open_readonly_scan",
            VarlitFile::open_readonly_scan(spec, &path),
        ),
    ];
    for (route, opened) in routes {
        let mut file = match opened {
            Ok(file) => file,
            Err(error) => {
                assert!(!pristine, "{route} refused the undamaged file: {error}");
                continue;
            }
        };
        reached.reader_accepted = true;
        lend(&mut file);
        let shown = terms.show(&file, &probe);
        let verified = verify(&file);
        let _ = file.verify_matrix_metadata();
        if terms.strict
            && let Some(scan) = &scan
        {
            // A route that ends where the scan does verifies and shows the
            // same. One that ends further on holds what the scan left out as
            // damaged: a commit, or a record of the format's own.
            if file.committed_len() == scan_end {
                assert_eq!(shown, *scan, "{route} disagrees with a verifying scan");
                verified.unwrap_or_else(|error| panic!("{route} does not verify: {error}"));
            } else if verified.is_ok() {
                assert_eq!(
                    shown.records, scan.records,
                    "{route} verifies other records"
                );
            } else {
                assert!(
                    shown.records.starts_with(&scan.records),
                    "{route} shows {:?}, a verifying scan {:?}",
                    shown.records,
                    scan.records
                );
            }
        }
    }
    let _ = varlit::diagnose_file(spec, &path);

    write(
        terms,
        how,
        &bytes,
        &path,
        &probe,
        &damage,
        scan.as_ref(),
        &mut reached,
    );
    reached
}

/// Opens the damaged file as a writer, and with it does what `how` says.
#[allow(clippy::too_many_arguments)]
fn write(
    mut terms: Terms<'_>,
    how: u8,
    bytes: &[u8],
    path: &Path,
    probe: &[u8],
    damage: &Damage,
    scan: Option<&Shown>,
    reached: &mut Reached,
) {
    let fixture = terms.fixture;
    let spec = fixture.spec;
    let readable = VarlitFile::open_readonly(spec, path).ok().map(|mut file| {
        lend(&mut file);
        terms.show(&file, probe)
    });
    assert!(
        std::fs::read(path).expect("read") == bytes,
        "a read-only open changed the file"
    );
    let was_readable = readable.is_some();
    let opened = if how & 8 != 0 {
        VarlitFile::open_recover(spec, path)
    } else {
        VarlitFile::open(spec, path)
    };
    let mut file = match opened {
        Ok(file) => file,
        Err(error) => {
            assert!(
                !terms.pristine,
                "the undamaged file refused a writer: {error}"
            );
            let left = std::fs::read(path).expect("read");
            let marks = spec.recovery_policy() == RecoveryPolicy::MarkTail;
            if left != bytes {
                // A writer recovers the file before it looks at everything:
                // it applies what a ring published, cuts the tail no commit
                // covers, or marks that tail and commits it. So a refusal may
                // leave other bytes, but no other content.
                assert!(
                    (fixture.stored() && left.len() == bytes.len())
                        || marks
                        || bytes.starts_with(&left),
                    "a refused writer open changed the file, {} bytes to {}: {error}",
                    bytes.len(),
                    left.len()
                );
                if let Some(readable) = readable
                    && !marks
                {
                    let mut file = VarlitFile::open_readonly(spec, path)
                        .expect("a refused writer made the file unreadable");
                    lend(&mut file);
                    assert_eq!(terms.show(&file, probe), readable);
                }
            }
            assert!(
                matches!(VarlitFile::inspect_writer_lock(path), Ok(None)),
                "a refused writer open left its lock"
            );
            return;
        }
    };
    reached.writer_accepted = true;
    lend(&mut file);
    if terms.strict && damage.durable_records && !fixture.stored() {
        assert!(
            log_end(&file) >= fixture.durable_end,
            "a writer open cut {} durable bytes of the log",
            fixture.durable_end - log_end(&file)
        );
    }
    if damage.honest
        && spec.liveness_policy() == LivenessPolicy::FooterFlags
        && let Some(live) = fixture.spots[LIVENESS].first()
    {
        let clean = bytes.get(live.range.clone()) == Some(&fixture.closed[live.range.clone()]);
        assert_eq!(
            file.opened_after_crash(),
            !clean,
            "the liveness block was read as the other state"
        );
    }
    // A writer finds commits past an end a reader believed, which no scan
    // judged.
    terms.accepted = false;
    let mut shown = terms.show(&file, probe);
    terms.accepted = scan.is_some_and(|scan| scan.records == shown.records);
    if terms.strict
        && let Some(scan) = scan
    {
        // A writer reads past the published end, so it may show more.
        assert!(
            shown.records.starts_with(&scan.records),
            "a writer shows {:?}, a verifying scan {:?}",
            shown.records,
            scan.records
        );
    }

    if how & 4 != 0 {
        let live = live_records(&file, &shown);
        let before = std::fs::read(path).expect("read");
        match file.defragment() {
            Ok(_) => {
                reached.defragmented = true;
                terms.moved = true;
                shown = terms.show(&file, probe);
                if terms.strict
                    && let Some(live) = live
                {
                    assert_eq!(shown.records, live, "defragment kept other records");
                }
            }
            Err(error) => {
                assert!(
                    !terms.pristine || spec.liveness_policy() != LivenessPolicy::FooterFlags,
                    "the undamaged file refused a defragment: {error}"
                );
                assert!(
                    std::fs::read(path).expect("read") == before,
                    "a refused defragment changed the file: {error}"
                );
            }
        }
    }

    let appended = file.push(&tick(APPENDED)).and_then(|_| {
        if fixture.stored() {
            file.sync()
        } else {
            file.commit_durable()
        }
    });
    let accepted = terms.strict && terms.accepted;
    if let Err(error) = appended {
        assert!(
            !accepted,
            "a file every record of which verifies refused an append: {error}"
        );
        return;
    }
    reached.appended = true;
    shown.records.push(Some(APPENDED));
    drop(file);
    match VarlitFile::open_readonly(spec, path) {
        Ok(mut file) => {
            lend(&mut file);
            let after = terms.show(&file, probe);
            // A walk that damage stops does not come to the new record.
            if terms.strict && shown.ended {
                assert_eq!(
                    after.records, shown.records,
                    "the file opened again shows other records than its writer did"
                );
            }
        }
        Err(error) => assert!(
            !(accepted || terms.strict && was_readable),
            "the file does not open after a writer appended to it: {error}"
        ),
    }
}

/// The records of `shown` that are not marked dead, or `None` when the walk
/// or a mark cannot be read.
fn live_records(file: &VarlitFile, shown: &Shown) -> Option<Vec<Option<u64>>> {
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer).ok()?;
    let (mut live, mut records) = (Vec::new(), shown.records.iter());
    while let Some(entry) = map.advance().ok()? {
        if matches!(entry.block_id(), Tick::ID | Blob::ID | Link::ID) {
            let record = records.next()?;
            if !entry.is_dead() {
                live.push(*record);
            }
        }
    }
    Some(live)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_undamaged_format_reads_and_writes() {
        for format in 0..FORMATS as u8 {
            for how in 0..16 {
                let how = how & !2;
                let reached = run(&[format, how, 0, 1, 2, 3, 4]);
                assert!(
                    reached.scan_accepted && reached.reader_accepted && reached.appended,
                    "format {format}: {reached:?}"
                );
                assert_eq!(
                    reached.defragmented,
                    how & 4 != 0 && [0, 1, 6, 7].contains(&format)
                );
            }
        }
    }

    /// The independent checksums are the library's: putting them right on an
    /// undamaged file changes nothing.
    #[test]
    fn resealing_an_undamaged_file_changes_nothing() {
        for format in 0..FORMATS {
            let fixture = fixture(format);
            for image in [&fixture.crashed, &fixture.closed] {
                let mut bytes = image.clone();
                native_bytes::reseal(&mut bytes, &fixture.shape);
                let changed = bytes.iter().zip(image).position(|(a, b)| a != b);
                assert_eq!(changed, None, "format {format}");
                assert!(!native_bytes::forged(image, image, &fixture.shape));
            }
        }
    }

    /// Each format holds the structures it is there for, and an input can
    /// aim at them.
    #[test]
    fn every_format_holds_its_structures() {
        for format in 0..FORMATS {
            let fixture = fixture(format);
            let has = |magic: &[u8]| fixture.crashed.windows(4).any(|w| w == magic);
            let is = |formats: &[usize]| formats.contains(&(format / 2));
            assert_eq!(has(b"VSEG"), is(&[0]), "segments in {format}");
            // A log region holds the head in its tail entry, not in links.
            assert_eq!(has(b"VHCL"), is(&[1, 2]), "chain links in {format}");
            assert_eq!(fixture.head.is_some(), is(&[1, 2, 4]));
            let slots = is(&[0, 1, 3, 4]);
            assert_eq!(has(b"VHSL"), slots, "header slots in {format}");
            assert_eq!(has(b"VLIV"), is(&[0, 3]), "liveness in {format}");
            assert_eq!(has(b"VCM3"), is(&[2]), "linked markers in {format}");
            assert_eq!(has(b"VCM2"), is(&[1]), "bound markers in {format}");
            assert_eq!(has(b"VLGR"), is(&[4]), "a log region in {format}");
            assert_eq!(has(b"VRCK"), !is(&[3]), "chunks in {format}");
            assert_eq!(has(b"VANC"), !is(&[4]), "anchors in {format}");
            assert_eq!(fixture.shape.anchors.is_some(), !is(&[4]));
            // The second tick's value, in the format's byte order.
            let value = 3u64;
            let (stored, other) = match format % 2 {
                0 => (value.to_le_bytes(), value.to_be_bytes()),
                _ => (value.to_be_bytes(), value.to_le_bytes()),
            };
            let log = fixture.shape.logical(&fixture.crashed);
            let tick =
                |bytes: [u8; 8]| log.windows(16).any(|w| w[..8] == bytes && w[8..] != [0; 8]);
            assert!(tick(stored) || !tick(other), "the byte order of {format}");
        }
    }

    /// Damage to every class is refused by a verifying scan at times, opens
    /// at times, and gets past the checksums when they are put right.
    #[test]
    fn damage_reaches_every_class() {
        for class in 0..CLASSES as u8 {
            let (mut refused, mut wrote, mut resealed) = (0, 0, 0);
            for format in 0..FORMATS as u8 {
                for index in 0..3 {
                    for reseal in [0, 2] {
                        let how = reseal | (index & 1) | (index & 2) << 1;
                        let reached = run(&[
                            format,
                            how,
                            0,
                            0,
                            0,
                            0,
                            0,
                            index % 4,
                            class,
                            index,
                            index * 7,
                            0,
                            index,
                            0x15,
                        ]);
                        refused += u32::from(!reached.scan_accepted);
                        wrote += u32::from(reached.appended);
                        resealed += u32::from(!reached.strict && reached.scan_accepted);
                    }
                }
            }
            assert!(refused > 0 && wrote > 0 && resealed > 0, "class {class}");
        }
    }
}
