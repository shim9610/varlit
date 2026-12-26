//! Generation rewrites over records the usual fixtures do not contain:
//! tombstones and merge ops on a keyed chain, and records too large for the
//! staging buffer, with and without a checksum.

#[path = "support/pages.rs"]
mod pages;

use varlit::{
    FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, VarlitMerge, VarlitWriter, varlit_format,
};

varlit_format! {
    pub format Keyed {
        magic: b"GCRWKEY1";
        version: 1;
        schema_hash: computed;
        index: [keyed_offset_chain];
        liveness: footer_flags;
        blocks {
            variable Reading(id = 10, key = [sensor]) {
                sensor: u32,
                value: u64,
            }
            fixed Noise(id = 20) {
                value: u64,
            }
            variable ReadingOp(id = 30) {
                value: u64,
            }
        }
    }
}

impl VarlitMerge for Reading {
    type Op = ReadingOp;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.value = op.value;
        Ok(())
    }
}

/// One hop of a key's history: a value, or `None` for a tombstone.
type Hop = Option<u64>;

/// The key's history, newest first, read by following the footers.
fn history(file: &VarlitFile, sensor: u32) -> Vec<Hop> {
    let tails = file.key_tail_offsets::<Reading>().expect("key tails");
    let Some(&newest) = tails.get(&sensor) else {
        return Vec::new();
    };
    let mut hops = Vec::new();
    for step in file.keyed_chain(newest).expect("chain") {
        let entry = step.expect("step");
        if entry.block_id() == Reading::ID {
            let mut reading = Reading::empty();
            file.decode_block_into(&entry, &mut Vec::new(), &mut reading)
                .expect("decode");
            assert_eq!(reading.sensor, sensor, "the chain stays on its key");
            hops.push(Some(reading.value));
        } else {
            assert_eq!(entry.block_id(), varlit::__private::TOMBSTONE_BLOCK_ID);
            hops.push(None);
        }
    }
    hops
}

fn block_ids(file: &VarlitFile) -> Vec<u32> {
    let mut all = Vec::new();
    file.index_entries_into(&mut all).expect("index");
    all.iter().map(|entry| entry.block_id()).collect()
}

/// Noise first (so dropping it moves everything), then two keys whose
/// histories interleave and hold tombstones and an op record.
fn build_keyed(path: &std::path::Path) -> u64 {
    let mut writer = Keyed::create_writer(path).expect("create");
    let noise = writer
        .inner_mut()
        .push_info(&Noise { value: 1 })
        .expect("noise")
        .record_offset;
    let put = |writer: &mut _, sensor, value| {
        let writer: &mut KeyedWriter = writer;
        writer
            .push_reading(&Reading { sensor, value })
            .expect("put");
    };
    put(&mut writer, 7, 70);
    put(&mut writer, 9, 90);
    put(&mut writer, 7, 71);
    writer.delete_reading(&7).expect("delete");
    put(&mut writer, 7, 72);
    writer
        .inner_mut()
        .push_op::<Reading>(&9, &ReadingOp { value: 91 })
        .expect("op");
    put(&mut writer, 9, 92);
    writer.delete_reading(&9).expect("delete");
    writer.delete_reading(&7).expect("delete");
    put(&mut writer, 7, 73);
    writer.inner_mut().flush().expect("flush");
    noise
}

const HISTORY_7: [Hop; 6] = [Some(73), None, Some(72), None, Some(71), Some(70)];
const HISTORY_9: [Hop; 3] = [None, Some(92), Some(90)];

#[test]
fn replacing_a_record_keeps_key_chains_that_hold_tombstones_and_ops() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("k.varlit");
    build_keyed(&path);

    let before = {
        let file = Keyed::open_readonly(&path).expect("open");
        assert_eq!(history(&file, 7), HISTORY_7);
        assert_eq!(history(&file, 9), HISTORY_9);
        block_ids(&file)
    };

    // The oldest record of key 7: every later record of both chains is
    // copied behind it and has its links checked against the new prefix.
    let mut writer = Keyed::open_writer(&path).expect("writer");
    writer
        .inner_mut()
        .replace_block(
            0,
            &Reading {
                sensor: 7,
                value: 7_000_000_000_000,
            },
        )
        .expect("replace the oldest reading");
    // A record that follows tombstones of its own key.
    writer
        .inner_mut()
        .replace_block(
            3,
            &Reading {
                sensor: 7,
                value: 7_200,
            },
        )
        .expect("replace a reading behind a tombstone");
    drop(writer);

    let file = Keyed::open_readonly(&path).expect("open");
    assert_eq!(
        history(&file, 7),
        [
            Some(73),
            None,
            Some(7_200),
            None,
            Some(71),
            Some(7_000_000_000_000)
        ],
    );
    assert_eq!(history(&file, 9), HISTORY_9);
    assert_eq!(block_ids(&file), before, "no record is lost or reordered");
}

#[test]
fn defragmenting_keeps_key_chains_that_hold_tombstones_and_ops() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("k.varlit");
    let noise = build_keyed(&path);
    let len_before = std::fs::metadata(&path).expect("metadata").len();

    let mut writer = Keyed::open_writer(&path).expect("writer");
    writer.inner_mut().mark_record_dead(noise).expect("mark");
    writer.inner_mut().flush().expect("flush");
    let report = writer.inner_mut().defragment().expect("defragment");
    assert_eq!(report.records_dropped, 1);
    // The writer keeps working on the generation it published.
    writer
        .push_reading(&Reading {
            sensor: 9,
            value: 93,
        })
        .expect("put after defragment");
    writer.inner_mut().flush().expect("flush");
    drop(writer);

    assert!(std::fs::metadata(&path).expect("metadata").len() < len_before + 64);
    let file = Keyed::open_readonly(&path).expect("open");
    assert_eq!(history(&file, 7), HISTORY_7);
    assert_eq!(history(&file, 9), [Some(93), None, Some(92), Some(90)]);
    let ids = block_ids(&file);
    assert!(!ids.contains(&Noise::ID), "the dead record is gone");
    assert_eq!(
        ids.iter()
            .filter(|&&id| id == varlit::__private::OP_BLOCK_ID)
            .count(),
        1,
        "the op record is carried over",
    );
}

// ---------------------------------------------------------------------------
// Large records.

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 10, version = 1, kind = "fixed")]
struct Tick {
    value: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 11, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    text: String,
    #[varlit(field_id = 2)]
    bytes: Vec<u8>,
}

macro_rules! plain_format {
    ($name:ident, $magic:literal, $integrity:ident) => {
        varlit_format! {
            pub struct $name {
                magic: $magic;
                version: 1;
                endian: little;
                schema_hash: computed;
                log_storage: linear;
                integrity: $integrity;
                index: scan_on_open;
                commit: none;
                blocks: [Tick, Note];
            }
        }
    };
}

macro_rules! footered_format {
    ($name:ident, $magic:literal, $integrity:ident) => {
        varlit_format! {
            pub struct $name {
                magic: $magic;
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: $integrity;
                index: block_offset_chain;
                commit: transaction_marker(on_flush);
                liveness: footer_flags;
                blocks: [Tick, Note];
            }
        }
    };
}

plain_format!(PlainCrc, b"GCRWPLC1", crc32);
plain_format!(PlainCrcHeader, b"GCRWPLH1", crc32_with_header);
plain_format!(PlainNone, b"GCRWPLN1", none);
footered_format!(FooterCrc, b"GCRWFTC1", crc32);
footered_format!(FooterCrcHeader, b"GCRWFTH1", crc32_with_header);
footered_format!(FooterNone, b"GCRWFTN1", none);

/// Deterministic, non-repeating bytes so a copy from the wrong offset or of
/// the wrong length cannot compare equal.
fn pattern(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

fn note(seed: u64, len: usize) -> Note {
    Note {
        text: format!("note {seed}"),
        bytes: pattern(seed, len),
    }
}

/// Small, just over the staging buffer, well over it, and chunked sizes,
/// interleaved with fixed records.
fn fixture() -> Vec<Note> {
    vec![
        note(1, 12),
        note(2, 4_090),
        note(3, 5_000),
        note(4, 40_000),
        note(5, 70_000),
        note(6, 3),
        note(7, 150_000),
        note(8, 4_200),
    ]
}

fn build_large(spec: FormatSpec, path: &std::path::Path) -> Vec<u64> {
    let mut writer = VarlitWriter::create(spec, path).expect("create");
    let mut offsets = Vec::new();
    for (index, note) in fixture().iter().enumerate() {
        offsets.push(writer.push_info(note).expect("push note").record_offset);
        writer
            .push(&Tick {
                value: index as u64,
            })
            .expect("push tick");
    }
    writer.flush().expect("flush");
    offsets
}

fn notes(spec: FormatSpec, path: &std::path::Path) -> Vec<Note> {
    let file = VarlitFile::open_readonly(spec, path).expect("open");
    crate::pages::all_blocks!(file, Note).expect("notes").0
}

fn ticks(spec: FormatSpec, path: &std::path::Path) -> Vec<u64> {
    let file = VarlitFile::open_readonly(spec, path).expect("open");
    crate::pages::all_blocks!(file, Tick)
        .expect("ticks")
        .0
        .iter()
        .map(|tick| tick.value)
        .collect()
}

/// Notes reached by walking the block chain back from its tail, oldest first.
fn chained_notes(spec: FormatSpec, path: &std::path::Path) -> Vec<Note> {
    let file = VarlitFile::open_readonly(spec, path).expect("open");
    let mut notes = Vec::new();
    for entry in file.block_chain(Note::ID).expect("chain") {
        let entry = entry.expect("step");
        let mut note = Note::empty();
        file.decode_block_into(&entry, &mut Vec::new(), &mut note)
            .expect("decode");
        notes.push(note);
    }
    notes.reverse();
    notes
}

fn rewrite_keeps_large_neighbours(spec: FormatSpec) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("large.varlit");
    build_large(spec, &path);
    let mut expected = fixture();
    assert_eq!(notes(spec, &path), expected);

    let mut writer = VarlitWriter::open(spec, &path).expect("writer");
    // A small record grows past the staging buffer; a large one shrinks; a
    // chunked one is replaced by another chunked one.
    for (index, replacement) in [
        (0usize, note(100, 9_000)),
        (3, note(101, 5)),
        (6, note(102, 90_000)),
        (1, note(103, 4_090)),
    ] {
        writer
            .replace_rewrite(index, &replacement)
            .unwrap_or_else(|e| panic!("replace_rewrite {index}: {e}"));
        expected[index] = replacement;
    }
    // The writer is bound to the new generation and can still append.
    let tail = note(104, 6_000);
    writer.push(&tail).expect("push after rewrites");
    writer.flush().expect("flush");
    expected.push(tail);
    drop(writer);

    assert_eq!(notes(spec, &path), expected);
    assert_eq!(ticks(spec, &path), (0..8).collect::<Vec<_>>());
}

#[test]
fn a_rewrite_copies_large_neighbour_records_under_crc32() {
    rewrite_keeps_large_neighbours(PlainCrc::spec());
}

#[test]
fn a_rewrite_copies_large_neighbour_records_under_crc32_with_header() {
    rewrite_keeps_large_neighbours(PlainCrcHeader::spec());
}

#[test]
fn a_rewrite_copies_large_neighbour_records_without_a_checksum() {
    rewrite_keeps_large_neighbours(PlainNone::spec());
}

fn replacement_keeps_large_neighbours(spec: FormatSpec) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("large.varlit");
    let offsets = build_large(spec, &path);
    let mut expected = fixture();

    let mut writer = VarlitWriter::open(spec, &path).expect("writer");
    for (index, replacement) in [
        (0usize, note(200, 9_000)),
        (4, note(201, 1)),
        (2, note(202, 80_000)),
    ] {
        writer
            .replace_block(index, &replacement)
            .unwrap_or_else(|e| panic!("replace_block {index}: {e}"));
        expected[index] = replacement;
    }
    drop(writer);
    assert_eq!(notes(spec, &path), expected);
    assert_eq!(chained_notes(spec, &path), expected);
    assert_eq!(ticks(spec, &path), (0..8).collect::<Vec<_>>());

    // Offsets moved with the replacements, so find the records to kill again.
    let _ = offsets;
    let dead: Vec<u64> = {
        let file = VarlitFile::open_readonly(spec, &path).expect("open");
        let mut all = Vec::new();
        file.index_entries_into(&mut all).expect("index");
        let note_offsets: Vec<u64> = all
            .iter()
            .filter(|entry| entry.block_id() == Note::ID)
            .map(|entry| entry.record_offset())
            .collect();
        vec![note_offsets[1], note_offsets[6]]
    };
    let mut writer = VarlitWriter::open(spec, &path).expect("writer");
    for offset in dead {
        writer.mark_record_dead(offset).expect("mark dead");
    }
    writer.flush().expect("flush");
    let report = writer.defragment().expect("defragment");
    assert_eq!(report.records_dropped, 2);
    assert!(report.bytes_after + 150_000 < report.bytes_before);
    drop(writer);

    expected.remove(6);
    expected.remove(1);
    assert_eq!(notes(spec, &path), expected);
    assert_eq!(chained_notes(spec, &path), expected);
    assert_eq!(ticks(spec, &path), (0..8).collect::<Vec<_>>());
}

#[test]
fn replace_and_defragment_copy_large_records_under_crc32() {
    replacement_keeps_large_neighbours(FooterCrc::spec());
}

#[test]
fn replace_and_defragment_copy_large_records_under_crc32_with_header() {
    replacement_keeps_large_neighbours(FooterCrcHeader::spec());
}

#[test]
fn replace_and_defragment_copy_large_records_without_a_checksum() {
    replacement_keeps_large_neighbours(FooterNone::spec());
}
