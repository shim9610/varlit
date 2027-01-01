//! Defragmenting a file that carries derived records.
//!
//! An index checkpoint, a segment and an open digest are all made of record
//! offsets, and `defragment` moves every record behind the first one it drops.
//! Each test here builds a file with one or more of those options on, drops
//! records, and then reads the published generation back through every open
//! route the format has, comparing each route with a verifying scan.

#[path = "support/pages.rs"]
mod pages;

use std::path::Path;

use varlit::__private::{INDEX_BLOCK_ID, SEGMENT_BLOCK_ID};
use varlit::{
    FormatSpec, IntegrityVerification, LazyOpenSource, VarlitBlock, VarlitEmpty, VarlitFile,
    varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 10, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 11, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    text: String,
}

// Written once and then marked dead, so the rewritten file holds no record of
// this block at all.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 12, version = 1, kind = "fixed")]
struct Lone {
    value: u32,
}

varlit_format! {
    pub struct Derived {
        magic: b"VGAPDFR1";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Reading, Note, Lone];
    }
}

#[derive(Clone, Copy, Debug)]
struct Options {
    checkpoint: bool,
    segment: bool,
    digest: bool,
    header_tails: bool,
}

impl Options {
    fn spec(self) -> FormatSpec {
        let policy = Derived::spec()
            .index_policy()
            .with_checkpoint_on_flush(self.checkpoint)
            .with_segment_on_flush(self.segment)
            .with_open_digest_on_flush(self.digest)
            .with_header_tails(self.header_tails);
        Derived::spec().with_index_policy(policy)
    }

    /// The summary a lazy open reads, if the format has one.
    fn lazy_source(self) -> Option<LazyOpenSource> {
        if self.header_tails {
            Some(LazyOpenSource::HeaderTails)
        } else if self.digest {
            Some(LazyOpenSource::Digest)
        } else {
            None
        }
    }

    /// The summary a lazy open reads straight after a rewrite, before any
    /// commit. A rewrite publishes the header tail table cold, because the
    /// table it carried described offsets the new generation does not have;
    /// the next commit fills it in again.
    fn lazy_source_after_rewrite(self) -> Option<LazyOpenSource> {
        if self.header_tails {
            None
        } else {
            self.lazy_source()
        }
    }

    /// A lazy writer keeps no directory, so it is refused wherever a flush
    /// has to serialize one.
    fn allows_lazy_writer(self) -> bool {
        self.lazy_source().is_some() && !self.checkpoint && !self.segment
    }
}

const CHECKPOINT: Options = Options {
    checkpoint: true,
    segment: false,
    digest: false,
    header_tails: false,
};
const SEGMENT: Options = Options {
    checkpoint: false,
    segment: true,
    digest: false,
    header_tails: false,
};
const DIGEST: Options = Options {
    checkpoint: false,
    segment: false,
    digest: true,
    header_tails: false,
};
const SEGMENT_AND_DIGEST: Options = Options {
    checkpoint: false,
    segment: true,
    digest: true,
    header_tails: false,
};
const HEADER_TAILS: Options = Options {
    checkpoint: false,
    segment: false,
    digest: false,
    header_tails: true,
};
fn verifying(spec: FormatSpec) -> FormatSpec {
    spec.with_read_limits(
        spec.read_limits()
            .with_integrity_verification(IntegrityVerification::AtOpen),
    )
}

/// What the file is expected to hold, in file order per block.
#[derive(Clone, Debug, PartialEq)]
struct Contents {
    readings: Vec<u64>,
    notes: Vec<String>,
    lone: Vec<u32>,
}

const ROUNDS: u64 = 6;
const PER_ROUND: u64 = 4;

fn note_text(round: u64) -> String {
    // Lengths differ per round so that no two notes move by the same amount.
    format!("note {round} {}", "x".repeat(round as usize * 37))
}

/// Six commit points of four readings and a note, plus one `Lone`. Returns the
/// record offsets of the readings and of the notes, and the lone record's.
fn build(spec: FormatSpec, path: &Path) -> varlit::Result<(Vec<u64>, Vec<u64>, u64)> {
    let mut file = spec.create(path)?;
    let mut readings = Vec::new();
    let mut notes = Vec::new();
    let mut lone = 0;
    for round in 0..ROUNDS {
        for step in 0..PER_ROUND {
            let value = round * PER_ROUND + step;
            readings.push(file.push_info(&Reading { value })?.record_offset);
        }
        notes.push(
            file.push_info(&Note {
                text: note_text(round),
            })?
            .record_offset,
        );
        if round == 1 {
            lone = file.push_info(&Lone { value: 99 })?.record_offset;
        }
        file.commit()?;
    }
    Ok((readings, notes, lone))
}

/// The readings and notes that are killed, by position in their block.
///
/// Two adjacent readings, so a chain link has to reach past two dropped
/// records; every user record of one commit point, so a segment is left
/// covering only its marker; the newest note, so that block's tail has to
/// fall back to an older record; and the only `Lone`, so its tail disappears.
const DEAD_READINGS: [usize; 6] = [1, 2, 8, 9, 10, 11];
const DEAD_NOTES: [usize; 2] = [2, 5];

fn survivors() -> Contents {
    Contents {
        readings: (0..ROUNDS * PER_ROUND)
            .filter(|value| !DEAD_READINGS.contains(&(*value as usize)))
            .collect(),
        notes: (0..ROUNDS)
            .filter(|round| !DEAD_NOTES.contains(&(*round as usize)))
            .map(note_text)
            .collect(),
        lone: Vec::new(),
    }
}

/// Builds the file, marks the records above dead, and defragments. Returns
/// the handle still open on the published generation.
fn build_and_defragment(spec: FormatSpec, path: &Path) -> varlit::Result<VarlitFile> {
    let (readings, notes, lone) = build(spec, path)?;
    let mut file = VarlitFile::open(spec, path)?;
    for index in DEAD_READINGS {
        file.mark_record_dead(readings[index])?;
    }
    for index in DEAD_NOTES {
        file.mark_record_dead(notes[index])?;
    }
    file.mark_record_dead(lone)?;
    file.commit()?;
    let before = std::fs::metadata(path)?.len();
    let report = file.defragment()?;
    assert_eq!(
        report.records_dropped,
        DEAD_READINGS.len() + DEAD_NOTES.len() + 1
    );
    assert_eq!(report.bytes_before, before);
    assert_eq!(report.bytes_after, std::fs::metadata(path)?.len());
    assert!(report.bytes_after < report.bytes_before);
    Ok(file)
}

macro_rules! contents_of {
    ($file:expr) => {{
        let file = &$file;
        (|| -> varlit::Result<Contents> {
            Ok(Contents {
                readings: crate::pages::all_blocks!(file, Reading)?
                    .iter()
                    .map(|reading| reading.value)
                    .collect(),
                notes: crate::pages::all_blocks!(file, Note)?
                    .iter()
                    .map(|note| note.text.clone())
                    .collect(),
                lone: crate::pages::all_blocks!(file, Lone)?
                    .iter()
                    .map(|lone| lone.value)
                    .collect(),
            })
        })()
    }};
}

/// One index entry, as far as two open routes have to agree on it.
type Shape = (u32, u64, u64, u64, Option<u64>, bool);

fn shape(entry: &varlit::RecordIndexEntry) -> Shape {
    (
        entry.block_id(),
        entry.sequence(),
        entry.record_offset(),
        entry.payload_len(),
        entry.prev_same_block_offset(),
        entry.is_committed(),
    )
}

fn shapes(entries: &[varlit::RecordIndexEntry]) -> Vec<Shape> {
    entries.iter().map(shape).collect()
}

/// The newest record offset of `block_id` according to a full index.
fn tail_in(index: &[Shape], block_id: u32) -> Option<u64> {
    index
        .iter()
        .rev()
        .find(|entry| entry.0 == block_id)
        .map(|entry| entry.2)
}

/// The block chain of `Reading` and of `Note`, walked from the handle's own
/// tails and decoded, oldest first.
fn chains(file: &VarlitFile) -> varlit::Result<(Vec<u64>, Vec<String>)> {
    let mut readings = Vec::new();
    for entry in file.block_chain(Reading::ID)? {
        let mut out = Reading::empty();
        file.read_block_at::<Reading>(entry?.record_offset(), &mut Vec::new(), &mut out)?;
        readings.push(out.value);
    }
    readings.reverse();
    let mut notes = Vec::new();
    for entry in file.block_chain(Note::ID)? {
        let mut out = Note::empty();
        file.read_block_at::<Note>(entry?.record_offset(), &mut Vec::new(), &mut out)?;
        notes.push(out.text);
    }
    notes.reverse();
    Ok((readings, notes))
}

/// Checks every checkpoint in the file against the index: a checkpoint lists
/// every record before it, in order, at the offsets those records now have.
fn assert_checkpoints_describe_the_file(
    file: &VarlitFile,
    entries: &[varlit::RecordIndexEntry],
) -> varlit::Result<usize> {
    const PREFIX: usize = 4 + 2 + 8 + 8;
    const ROW: usize = 73;
    let mut checkpoints = 0;
    for (position, entry) in entries.iter().enumerate() {
        if entry.block_id() != INDEX_BLOCK_ID {
            continue;
        }
        checkpoints += 1;
        let mut payload = Vec::new();
        file.read_payload_into(entry, &mut payload)?;
        let covered = u64::from_le_bytes(payload[6..14].try_into().unwrap());
        let count = u64::from_le_bytes(payload[14..22].try_into().unwrap());
        assert_eq!(covered, entry.record_offset(), "checkpoint covered offset");
        assert_eq!(count as usize, position, "checkpoint entry count");
        assert_eq!(payload.len(), PREFIX + position * ROW);
        for (row, expected) in payload[PREFIX..].as_chunks::<ROW>().0.iter().zip(entries) {
            let block_id = u32::from_le_bytes(row[0..4].try_into().unwrap());
            let sequence = u64::from_le_bytes(row[8..16].try_into().unwrap());
            let record_offset = u64::from_le_bytes(row[16..24].try_into().unwrap());
            let payload_len = u64::from_le_bytes(row[32..40].try_into().unwrap());
            let prev_block = u64::from_le_bytes(row[56..64].try_into().unwrap());
            assert_eq!(
                (block_id, sequence, record_offset, payload_len, prev_block),
                (
                    expected.block_id(),
                    expected.sequence(),
                    expected.record_offset(),
                    expected.payload_len(),
                    expected.prev_same_block_offset().unwrap_or(0),
                ),
                "checkpoint row for the record at {}",
                expected.record_offset(),
            );
        }
    }
    Ok(checkpoints)
}

/// Reads `path` through every open route and compares each with a verifying
/// scan. Returns the scan's index.
fn assert_every_route_agrees(
    options: Options,
    path: &Path,
    expected: &Contents,
    lazy_source: Option<LazyOpenSource>,
) -> varlit::Result<Vec<Shape>> {
    let spec = options.spec();
    let bytes = std::fs::read(path)?;

    // The oracle: a scan that reads and verifies every record.
    let oracle = VarlitFile::open_readonly(verifying(spec), path)?;
    oracle.verify_all()?;
    assert_eq!(&contents_of!(oracle)?, expected, "verifying scan");
    let oracle_entries = crate::pages::all_entries!(oracle);
    let index = shapes(&oracle_entries);
    assert_eq!(
        chains(&oracle)?,
        (expected.readings.clone(), expected.notes.clone())
    );
    for block_id in [Reading::ID, Note::ID, Lone::ID] {
        assert_eq!(
            oracle.block_tail_offset(block_id),
            tail_in(&index, block_id)
        );
    }
    assert_eq!(
        tail_in(&index, Lone::ID).is_some(),
        !expected.lone.is_empty()
    );

    assert_checkpoints_describe_the_file(&oracle, &oracle_entries)?;
    assert_eq!(
        index.iter().any(|entry| entry.0 == SEGMENT_BLOCK_ID),
        options.segment
    );

    // A segment chain that lied about its coverage would be dropped for a scan
    // and every comparison below would still hold, so pin that the chain is
    // the route taken: it frames the segment records and no data record.
    #[cfg(feature = "__test-fault-injection")]
    if options.segment {
        let before = VarlitFile::records_framed();
        let chained = VarlitFile::open_readonly(spec, path)?;
        let framed = VarlitFile::records_framed() - before;
        drop(chained);
        let segments = index
            .iter()
            .filter(|entry| entry.0 == SEGMENT_BLOCK_ID)
            .count() as u64;
        assert!(
            framed >= segments && framed <= segments + 2,
            "the open framed {framed} records for {segments} segments of {} records",
            index.len(),
        );
    }

    // The default read-only open, which takes the segment chain when the
    // format has one, and the explicit scan.
    for (name, file) in [
        ("open_readonly", VarlitFile::open_readonly(spec, path)?),
        (
            "open_readonly_scan",
            VarlitFile::open_readonly_scan(spec, path)?,
        ),
    ] {
        assert_eq!(shapes(&crate::pages::all_entries!(file)), index, "{name}");
        assert_eq!(&contents_of!(file)?, expected, "{name}");
        assert_eq!(
            chains(&file)?,
            (expected.readings.clone(), expected.notes.clone()),
            "{name}"
        );
        file.verify_all()?;
    }

    // The lazy opens. They keep no directory, so the index is walked.
    let (lazy, source) = VarlitFile::open_readonly_lazy_or_scan_with_report(spec, path)?;
    assert_eq!(
        source,
        lazy_source.unwrap_or(LazyOpenSource::FullScan),
        "lazy route"
    );
    let strict = VarlitFile::open_readonly_lazy_with_report(spec, path);
    let mut lazy_handles = vec![("lazy_or_scan", lazy)];
    match lazy_source {
        Some(expected_source) => {
            let (strict, source) = strict?;
            assert_eq!(source, expected_source, "strict lazy route");
            lazy_handles.push(("lazy", strict));
        }
        None => assert!(matches!(
            strict,
            Err(varlit::Error::LazyOpenMetadataUnavailable { .. })
        )),
    }
    for (name, file) in &lazy_handles {
        for block_id in [Reading::ID, Note::ID, Lone::ID] {
            assert_eq!(
                file.block_tail_offset(block_id),
                tail_in(&index, block_id),
                "{name}: tail of block {block_id}"
            );
        }
        assert_eq!(
            chains(file)?,
            (expected.readings.clone(), expected.notes.clone()),
            "{name}"
        );
        assert_eq!(&contents_of!(file)?, expected, "{name}");
        let mut buffer = Vec::new();
        let mut map = file.record_map(&mut buffer)?;
        map.fill()?;
        assert_eq!(shapes(map.entries()), index, "{name}: walked index");
    }
    drop(lazy_handles);

    // The writer opens, one at a time. A clean file is opened without
    // changing a byte.
    type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;
    let writers: [(&str, Open); 4] = [
        ("open", |spec, path| VarlitFile::open(spec, path)),
        ("open_scan", |spec, path| VarlitFile::open_scan(spec, path)),
        ("open_recover", |spec, path| {
            VarlitFile::open_recover(spec, path)
        }),
        ("open verifying", |spec, path| {
            VarlitFile::open(verifying(spec), path)
        }),
    ];
    for (name, open) in writers {
        let file = open(spec, path)?;
        assert_eq!(&contents_of!(file)?, expected, "{name}");
        assert_eq!(shapes(&crate::pages::all_entries!(file)), index, "{name}");
        drop(file);
        assert!(std::fs::read(path)? == bytes, "{name} changed the file");
    }
    if options.allows_lazy_writer() && lazy_source.is_some() {
        let (file, source) = VarlitFile::open_lazy_with_report(spec, path)?;
        assert_eq!(Some(source), lazy_source);
        assert_eq!(&contents_of!(file)?, expected, "open_lazy");
        drop(file);
        assert!(std::fs::read(path)? == bytes, "open_lazy changed the file");
    }
    Ok(index)
}

/// Appends one reading and one note through a fresh writer and commits.
fn append_round(options: Options, path: &Path, value: u64, lazy: bool) -> varlit::Result<()> {
    let spec = options.spec();
    let mut file = if lazy {
        VarlitFile::open_lazy(spec, path)?
    } else {
        VarlitFile::open(spec, path)?
    };
    file.push(&Reading { value })?;
    file.push(&Note {
        text: format!("appended {value}"),
    })?;
    file.commit()?;
    Ok(())
}

fn with_round(mut contents: Contents, value: u64) -> Contents {
    contents.readings.push(value);
    contents.notes.push(format!("appended {value}"));
    contents
}

/// Sequences are unique and the appended records continue after the highest
/// one the rewritten generation held.
fn assert_sequences_are_unique(index: &[Shape]) {
    let mut sequences: Vec<u64> = index.iter().map(|entry| entry.1).collect();
    sequences.sort_unstable();
    let before = sequences.len();
    sequences.dedup();
    assert_eq!(sequences.len(), before, "a record sequence was reused");
}

/// The whole scenario for one set of options: defragment, close, read the
/// published generation, then append through a new writer and read again.
fn defragment_then_reopen(options: Options) -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("defragmented.varlit");
    let file = build_and_defragment(options.spec(), &path)?;
    // Closed with no further append, so the derived records under test are
    // the ones the rewrite produced.
    drop(file);

    let expected = survivors();
    let published = assert_every_route_agrees(
        options,
        &path,
        &expected,
        options.lazy_source_after_rewrite(),
    )?;
    assert_sequences_are_unique(&published);

    append_round(options, &path, 1000, false)?;
    let expected = with_round(expected, 1000);
    let appended = assert_every_route_agrees(options, &path, &expected, options.lazy_source())?;
    assert_eq!(&appended[..published.len()], &published[..]);
    assert_sequences_are_unique(&appended);

    if options.allows_lazy_writer() {
        append_round(options, &path, 2000, true)?;
        let expected = with_round(expected, 2000);
        let again = assert_every_route_agrees(options, &path, &expected, options.lazy_source())?;
        assert_eq!(&again[..appended.len()], &appended[..]);
        assert_sequences_are_unique(&again);
    }
    Ok(())
}

/// The handle that ran the defragment keeps writing: its next commit point
/// has to continue the rewritten generation's segment chain, tails and
/// sequence rather than the ones it held before.
fn defragment_then_keep_writing(options: Options) -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("kept.varlit");
    let mut file = build_and_defragment(options.spec(), &path)?;
    assert_eq!(contents_of!(file)?, survivors());
    file.push(&Reading { value: 1000 })?;
    file.push(&Note {
        text: "appended 1000".into(),
    })?;
    file.commit()?;
    let expected = with_round(survivors(), 1000);
    assert_eq!(contents_of!(file)?, expected);
    drop(file);

    let index = assert_every_route_agrees(options, &path, &expected, options.lazy_source())?;
    assert_sequences_are_unique(&index);

    // A second defragment of the same file has nothing to drop and must
    // publish the same records again.
    let mut file = VarlitFile::open(options.spec(), &path)?;
    let report = file.defragment()?;
    assert_eq!(report.records_dropped, 0);
    assert_eq!(report.bytes_after, report.bytes_before);
    drop(file);
    let again = assert_every_route_agrees(
        options,
        &path,
        &expected,
        options.lazy_source_after_rewrite(),
    )?;
    assert_eq!(again, index);
    Ok(())
}

#[test]
fn a_checkpoint_file_reads_the_same_on_every_route_after_defragment() -> varlit::Result<()> {
    defragment_then_reopen(CHECKPOINT)
}

#[test]
fn a_segment_file_reads_the_same_on_every_route_after_defragment() -> varlit::Result<()> {
    defragment_then_reopen(SEGMENT)
}

#[test]
fn a_digest_file_reads_the_same_on_every_route_after_defragment() -> varlit::Result<()> {
    defragment_then_reopen(DIGEST)
}

#[test]
fn a_segment_and_digest_file_reads_the_same_on_every_route_after_defragment() -> varlit::Result<()>
{
    defragment_then_reopen(SEGMENT_AND_DIGEST)
}

#[test]
fn a_header_tails_file_reads_the_same_on_every_route_after_defragment() -> varlit::Result<()> {
    defragment_then_reopen(HEADER_TAILS)
}

#[test]
fn the_defragmenting_writer_keeps_appending_a_valid_checkpoint_file() -> varlit::Result<()> {
    defragment_then_keep_writing(CHECKPOINT)
}

#[test]
fn the_defragmenting_writer_keeps_appending_a_valid_segment_chain() -> varlit::Result<()> {
    defragment_then_keep_writing(SEGMENT)
}

#[test]
fn the_defragmenting_writer_keeps_appending_a_valid_digest_file() -> varlit::Result<()> {
    defragment_then_keep_writing(DIGEST)
}

#[test]
fn the_defragmenting_writer_keeps_appending_a_valid_header_tails_file() -> varlit::Result<()> {
    defragment_then_keep_writing(HEADER_TAILS)
}
