//! A segment chain that is well formed and wrong is not believed.
//!
//! An open of a `segment_on_flush` file walks the chain of segment records
//! backwards from the end of the file and never reads a data record, so
//! everything it knows of the log is what the segments say. A segment whose
//! bytes rotted fails its checksum. A segment that verifies and lies - one
//! written by something else - has only the structure of the chain to be
//! caught by: every link's coverage inside the
//! log, links strictly backwards, the oldest reaching the start of the log,
//! each segment right after what it covers, and so on.
//!
//! Each case edits one field of one segment and recomputes that record's
//! checksum. The open must then give exactly what a scan of the same bytes
//! gives, and must have got there by reading the records.

#![cfg(feature = "__test-fault-injection")]

#[path = "support/pages.rs"]
mod pages;

use std::path::Path;

use varlit::__private::SEGMENT_BLOCK_ID;
use varlit::{
    FormatSpec, IntegrityVerification, RecordIndexEntry, VarlitBlock, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 60, version = 1, kind = "fixed")]
struct Line {
    value: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 61, version = 1, kind = "fixed")]
struct Other {
    value: u32,
}

varlit_format! {
    pub struct Unchecked {
        magic: b"GSEGLIE1";
        version: 1;
        endian: little;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        blocks: [Line, Other];
    }
}

fn spec() -> FormatSpec {
    Unchecked::spec()
        .with_index_policy(Unchecked::spec().index_policy().with_segment_on_flush(true))
}

// The segment payload: magic, version, a reserved word, where its coverage
// starts, how many entries it holds and how many records precede them; then
// the entries; then the record's own offset.
const COVERED_START: u64 = 8;
const COUNT: u64 = 16;
const PRECEDING: u64 = 24;
const ENTRIES: u64 = 32;
const ENTRY_LEN: u64 = 73;
// Within one entry.
const ENTRY_BLOCK_ID: u64 = 0;
const ENTRY_SEQUENCE: u64 = 8;
const ENTRY_RECORD_OFFSET: u64 = 16;
const ENTRY_PAYLOAD_LEN: u64 = 32;
const ENTRY_COMMITTED: u64 = 72;
// Within a record footer: the offset of the previous record of the block.
const FOOTER_FLAGS: u64 = 6;
const FOOTER_PREVIOUS: u64 = 8;

const COMMITS: u32 = 4;
const PER_COMMIT: u32 = 3;

type Shape = (u32, u64, u64, u64, bool);

fn shape(entries: &[RecordIndexEntry]) -> Vec<Shape> {
    entries
        .iter()
        .map(|entry| {
            (
                entry.block_id(),
                entry.sequence(),
                entry.record_offset(),
                entry.payload_len(),
                entry.is_committed(),
            )
        })
        .collect()
}

fn lines(file: &VarlitFile) -> varlit::Result<Vec<u32>> {
    Ok(crate::pages::all_blocks!(file, Line)?
        .iter()
        .map(|line| line.value)
        .collect())
}

/// What a handle shows: its index, the values of its lines, how many
/// records of the other block it finds, and where the newest line starts.
type Seen = (Vec<Shape>, Vec<u32>, usize, Option<u64>);

fn seen(file: &VarlitFile) -> varlit::Result<Seen> {
    Ok((
        shape(&crate::pages::all_entries!(file)),
        lines(file)?,
        crate::pages::all_blocks!(file, Other)?.len(),
        file.block_tail_offset(Line::ID),
    ))
}

/// What a scan that reads every record makes of the file.
fn scanned(path: &Path) -> varlit::Result<Seen> {
    let verifying = spec().with_read_limits(
        spec()
            .read_limits()
            .with_integrity_verification(IntegrityVerification::AtOpen),
    );
    seen(&VarlitFile::open_readonly(verifying, path)?)
}

struct Written {
    bytes: Vec<u8>,
    /// The segment records, oldest first.
    segments: Vec<RecordIndexEntry>,
    values: Vec<u32>,
}

fn write(path: &Path) -> varlit::Result<Written> {
    let mut file = spec().create(path)?;
    let mut values = Vec::new();
    for value in 0..COMMITS * PER_COMMIT {
        file.push(&Line { value })?;
        values.push(value);
        if (value + 1) % PER_COMMIT == 0 {
            file.flush()?;
        }
    }
    drop(file);
    let reader = VarlitFile::open_readonly(spec(), path)?;
    let segments: Vec<RecordIndexEntry> = crate::pages::all_entries!(reader)
        .into_iter()
        .filter(|entry| entry.block_id() == SEGMENT_BLOCK_ID)
        .collect();
    assert_eq!(segments.len() as u32, COMMITS);
    Ok(Written {
        bytes: std::fs::read(path)?,
        segments,
        values,
    })
}

fn u64_at(bytes: &[u8], at: u64) -> u64 {
    u64::from_le_bytes(bytes[at as usize..][..8].try_into().unwrap())
}

fn put(bytes: &mut [u8], at: u64, value: &[u8]) {
    bytes[at as usize..][..value.len()].copy_from_slice(value);
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in parts.iter().flat_map(|part| part.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

// The record header holds the checksum of the payload and the footer.
const HEADER_CHECKSUM: u64 = 24;
const FOOTER_LEN: u64 = 32;

fn checksum_of(bytes: &[u8], record: &RecordIndexEntry) -> u32 {
    let start = record.payload_offset() as usize;
    let end = (record.footer_offset().unwrap() + FOOTER_LEN) as usize;
    crc32(&[&bytes[start..end]])
}

/// Makes every segment record's checksum match its bytes again.
fn reseal(bytes: &mut [u8], segments: &[RecordIndexEntry]) {
    for segment in segments {
        let checksum = checksum_of(bytes, segment);
        put(
            bytes,
            segment.record_offset() + HEADER_CHECKSUM,
            &checksum.to_le_bytes(),
        );
    }
}

type Open = fn(&Path) -> varlit::Result<VarlitFile>;

const READERS: [(&str, Open); 2] = [
    ("open_readonly", |path| {
        VarlitFile::open_readonly(spec(), path)
    }),
    ("open_readonly_lazy_or_scan", |path| {
        VarlitFile::open_readonly_lazy_or_scan(spec(), path)
    }),
];

/// One field of the file given another value.
struct Lie {
    name: &'static str,
    at: u64,
    value: Vec<u8>,
}

fn lie(name: &'static str, at: u64, value: impl AsRef<[u8]>) -> Lie {
    Lie {
        name,
        at,
        value: value.as_ref().to_vec(),
    }
}

/// Where the fields of a written file's segments are.
struct Fields<'a> {
    written: &'a Written,
}

impl Fields<'_> {
    fn tip(&self) -> &RecordIndexEntry {
        self.written.segments.last().unwrap()
    }
    fn middle(&self) -> &RecordIndexEntry {
        &self.written.segments[1]
    }
    fn oldest(&self) -> &RecordIndexEntry {
        &self.written.segments[0]
    }
    fn payload(&self, segment: &RecordIndexEntry, field: u64) -> u64 {
        segment.payload_offset() + field
    }
    fn entry(&self, segment: &RecordIndexEntry, index: u64, field: u64) -> u64 {
        segment.payload_offset() + ENTRIES + index * ENTRY_LEN + field
    }
    fn footer(&self, segment: &RecordIndexEntry, field: u64) -> u64 {
        segment.footer_offset().expect("a record footer") + field
    }
    fn read(&self, at: u64) -> u64 {
        u64_at(&self.written.bytes, at)
    }
}

/// How an open has to answer a lie.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    /// The chain is refused and the records are read.
    ReadsTheRecords,
    /// The field is not one the open relies on: the chain is walked, and the
    /// handle still shows what the records say.
    ShowsTheRecords,
}

/// Applies each lie to a copy of the file and requires every open to show
/// what a scan of those bytes shows.
fn assert_not_believed(
    dir: &Path,
    written: &Written,
    lies: Vec<Lie>,
    answer: Answer,
    whole: bool,
) -> varlit::Result<()> {
    for Lie { name, at, value } in lies {
        let path = dir.join("lie");
        let mut bytes = written.bytes.clone();
        assert!(
            bytes[at as usize..][..value.len()] != value[..],
            "{name}: the edit changes nothing"
        );
        put(&mut bytes, at, &value);
        reseal(&mut bytes, &written.segments);
        std::fs::write(&path, &bytes)?;

        let expected = scanned(&path)?;
        if whole {
            // The data records are untouched, and the scan reads all of them.
            assert_eq!(expected.1, written.values, "{name}: scan");
        }
        for (route, open) in READERS {
            let before = VarlitFile::records_framed();
            let file = open(&path)?;
            let framed = VarlitFile::records_framed() - before;
            match answer {
                Answer::ReadsTheRecords => assert!(
                    framed > u64::from(2 * COMMITS),
                    "{name}: {route} framed {framed} records: the chain was believed"
                ),
                Answer::ShowsTheRecords => assert!(
                    framed <= u64::from(COMMITS) + 1,
                    "{name}: {route} framed {framed} records"
                ),
            }
            assert!(
                seen(&file)? == expected,
                "{name}: {route} differs from the scan"
            );
            drop(file);
            assert!(std::fs::read(&path)? == bytes, "{name}: {route} wrote");
        }

        // A writer starts from the same index and leaves a file both ways of
        // opening agree on.
        let mut writer = VarlitFile::open(spec(), &path)?;
        assert!(
            seen(&writer)? == expected,
            "{name}: open differs from the scan"
        );
        writer.push(&Line { value: 1000 })?;
        writer.flush()?;
        drop(writer);
        let after = scanned(&path)?;
        let mut values = expected.1.clone();
        values.push(1000);
        assert_eq!(after.1, values, "{name}: after an append");
        for (route, open) in READERS {
            assert!(
                seen(&open(&path)?)? == after,
                "{name}: {route} after an append"
            );
        }
    }
    Ok(())
}

#[test]
fn an_untouched_chain_is_walked_without_reading_a_data_record() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("good");
    let written = write(&path)?;

    // The checksum this file recomputes after each edit is the one the
    // writer stored.
    let mut resealed = written.bytes.clone();
    reseal(&mut resealed, &written.segments);
    assert!(resealed == written.bytes);

    let expected = scanned(&path)?;
    assert_eq!(expected.1, written.values);
    let before = VarlitFile::records_framed();
    let file = VarlitFile::open_readonly(spec(), &path)?;
    assert_eq!(VarlitFile::records_framed() - before, u64::from(COMMITS));
    assert!(seen(&file)? == expected);
    Ok(())
}

#[test]
fn a_segment_that_lies_about_its_header_or_coverage_is_not_believed() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let written = write(&dir.path().join("good"))?;
    let at = Fields { written: &written };
    let (tip, middle, oldest) = (at.tip(), at.middle(), at.oldest());
    let second_record = at.read(at.entry(tip, 1, ENTRY_RECORD_OFFSET));
    let oldest_start = at.read(at.payload(oldest, COVERED_START));
    let lies = vec![
        lie(
            "the newest names another version",
            at.payload(tip, 4),
            9u16.to_le_bytes(),
        ),
        lie(
            "the newest sets its reserved word",
            at.payload(tip, 6),
            1u16.to_le_bytes(),
        ),
        lie(
            "an older one names another version",
            at.payload(middle, 4),
            9u16.to_le_bytes(),
        ),
        lie(
            "an older one sets its reserved word",
            at.payload(middle, 6),
            1u16.to_le_bytes(),
        ),
        lie(
            "coverage starting inside the file header",
            at.payload(tip, COVERED_START),
            8u64.to_le_bytes(),
        ),
        lie(
            "coverage starting at zero",
            at.payload(tip, COVERED_START),
            0u64.to_le_bytes(),
        ),
        lie(
            "coverage starting after the segment itself",
            at.payload(tip, COVERED_START),
            (tip.record_offset() + 1).to_le_bytes(),
        ),
        lie(
            "coverage that leaves out its first record",
            at.payload(tip, COVERED_START),
            second_record.to_le_bytes(),
        ),
        lie(
            "coverage reaching back over the segment before it",
            at.payload(tip, COVERED_START),
            middle.record_offset().to_le_bytes(),
        ),
        lie(
            "the oldest starting after the start of the log",
            at.payload(oldest, COVERED_START),
            (oldest_start + 1).to_le_bytes(),
        ),
    ];
    assert_not_believed(dir.path(), &written, lies, Answer::ReadsTheRecords, true)
}

#[test]
fn a_segment_whose_link_does_not_lead_back_is_not_believed() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let written = write(&dir.path().join("good"))?;
    let at = Fields { written: &written };
    let (tip, middle) = (at.tip(), at.middle());
    let first_record = at.read(at.entry(tip, 0, ENTRY_RECORD_OFFSET));
    // The link is the footer's offset of the previous record of the block.
    assert_eq!(
        at.read(at.footer(tip, FOOTER_PREVIOUS)),
        written.segments[2].record_offset()
    );
    let lies = vec![
        lie(
            "a link into the file header",
            at.footer(tip, FOOTER_PREVIOUS),
            8u64.to_le_bytes(),
        ),
        lie(
            "a link that skips a segment",
            at.footer(tip, FOOTER_PREVIOUS),
            middle.record_offset().to_le_bytes(),
        ),
        lie(
            "a link to a data record",
            at.footer(tip, FOOTER_PREVIOUS),
            first_record.to_le_bytes(),
        ),
    ];
    assert_not_believed(dir.path(), &written, lies, Answer::ReadsTheRecords, true)?;

    // These three the scan itself objects to: it ends the file's contents at
    // the segment. The chain must not show more than that.
    let lies = vec![
        lie(
            "a link to itself",
            at.footer(tip, FOOTER_PREVIOUS),
            tip.record_offset().to_le_bytes(),
        ),
        lie(
            "a link forwards",
            at.footer(tip, FOOTER_PREVIOUS),
            (tip.record_offset() + 8).to_le_bytes(),
        ),
        lie(
            "an older one with no link",
            at.footer(middle, FOOTER_FLAGS),
            0u16.to_le_bytes(),
        ),
    ];
    assert_not_believed(dir.path(), &written, lies, Answer::ReadsTheRecords, false)
}

#[test]
fn a_segment_that_lies_about_its_entries_is_not_believed() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let written = write(&dir.path().join("good"))?;
    let at = Fields { written: &written };
    let (tip, middle, oldest) = (at.tip(), at.middle(), at.oldest());
    let count = at.read(at.payload(tip, COUNT));
    assert_eq!(count, u64::from(PER_COMMIT) + 1, "three lines and a marker");
    let second_record = at.read(at.entry(tip, 1, ENTRY_RECORD_OFFSET));
    let lies = vec![
        lie(
            "one record more before it than there are",
            at.payload(middle, PRECEDING),
            (at.read(at.payload(middle, PRECEDING)) + 1).to_le_bytes(),
        ),
        lie(
            "one record fewer before it than there are",
            at.payload(tip, PRECEDING),
            (at.read(at.payload(tip, PRECEDING)) - 1).to_le_bytes(),
        ),
        lie(
            "one entry more than it holds",
            at.payload(tip, COUNT),
            (count + 1).to_le_bytes(),
        ),
        lie(
            "one entry fewer than it holds",
            at.payload(tip, COUNT),
            (count - 1).to_le_bytes(),
        ),
        lie(
            "more entries than any file holds",
            at.payload(tip, COUNT),
            u64::MAX.to_le_bytes(),
        ),
        lie(
            "an entry that is a segment",
            at.entry(tip, 1, ENTRY_BLOCK_ID),
            SEGMENT_BLOCK_ID.to_le_bytes(),
        ),
        lie(
            "an entry ending past the end of the file",
            at.entry(tip, 1, ENTRY_PAYLOAD_LEN),
            (1u64 << 40).to_le_bytes(),
        ),
        lie(
            "an entry whose end overflows",
            at.entry(tip, 1, ENTRY_PAYLOAD_LEN),
            u64::MAX.to_le_bytes(),
        ),
        lie(
            "an entry shorter than its record",
            at.entry(tip, 1, ENTRY_PAYLOAD_LEN),
            3u64.to_le_bytes(),
        ),
        lie(
            "an entry one byte after its record",
            at.entry(tip, 1, ENTRY_RECORD_OFFSET),
            (second_record + 1).to_le_bytes(),
        ),
        lie(
            "a first entry one byte before its record",
            at.entry(middle, 0, ENTRY_RECORD_OFFSET),
            (at.read(at.entry(middle, 0, ENTRY_RECORD_OFFSET)) - 1).to_le_bytes(),
        ),
        lie(
            "two entries of one segment with one sequence",
            at.entry(tip, 1, ENTRY_SEQUENCE),
            at.read(at.entry(tip, 0, ENTRY_SEQUENCE)).to_le_bytes(),
        ),
        lie(
            "an entry with the sequence of an older record",
            at.entry(tip, 1, ENTRY_SEQUENCE),
            at.read(at.entry(oldest, 0, ENTRY_SEQUENCE)).to_le_bytes(),
        ),
    ];
    assert_not_believed(dir.path(), &written, lies, Answer::ReadsTheRecords, true)
}

#[test]
fn an_entry_that_misnames_its_record_does_not_change_what_a_handle_shows() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let written = write(&dir.path().join("good"))?;
    let at = Fields { written: &written };
    let tip = at.tip();
    let lies = vec![
        lie(
            "a line entered as another block",
            at.entry(tip, 1, ENTRY_BLOCK_ID),
            Other::ID.to_le_bytes(),
        ),
        lie(
            "a line entered as a block the format does not declare",
            at.entry(tip, 1, ENTRY_BLOCK_ID),
            999u32.to_le_bytes(),
        ),
        lie(
            "a line entered as uncommitted",
            at.entry(tip, 1, ENTRY_COMMITTED),
            [0u8],
        ),
        lie(
            "a commit marker entered as uncommitted",
            at.entry(tip, u64::from(PER_COMMIT), ENTRY_COMMITTED),
            [0u8],
        ),
    ];
    assert_not_believed(dir.path(), &written, lies, Answer::ShowsTheRecords, true)
}
