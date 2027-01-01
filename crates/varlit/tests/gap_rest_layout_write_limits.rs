//! A layout writer under `max_file_len` / `max_scan_bytes`: a segment whose
//! lead-in and footer fit but whose metadata, raw region or footer would
//! pass the limit is refused part-way, and the file is put back as it was.

use std::io::Write;
use std::path::Path;

use varlit::{
    Error, LayoutFieldValue, LayoutValue, ReadLimits, SegmentWrite, SegmentWriteStream,
    varlit_format,
};

varlit_format! {
    pub format LimitedFormat {
        magic: b"LIMW";
        version: 1;
        endian: little;
        schema_hash: computed;
        preset: none;

        layout {
            segment Data repeat until_eof {
                lead_in Lead {
                    bytes tag = b"DATA";
                    u32 kind;
                    u64 next = finalize(target = segment_end, relative_to = after_lead_in);
                    u64 raw = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata Metadata;
                raw_region Raw;

                footer Footer {
                    bytes seal = b"DONE";
                    u64 segment_len = finalize(target = segment_end, relative_to = segment_start);
                }
            }
        }
    }
}

const LEAD_IN: u64 = 4 + 4 + 8 + 8;
const FOOTER: u64 = 4 + 8;
/// An empty segment.
const BARE: u64 = LEAD_IN + FOOTER;

fn fields(kind: u32) -> [LayoutFieldValue; 1] {
    [LayoutFieldValue::new("kind", LayoutValue::U32(kind))]
}

fn assert_limit<T>(result: varlit::Result<T>, resource: &'static str) {
    match result {
        Err(Error::LimitExceeded {
            resource: actual, ..
        }) if actual == resource => {}
        Err(other) => panic!("expected the {resource} limit, got {other:?}"),
        Ok(_) => panic!("expected the {resource} limit, the write succeeded"),
    }
}

/// One segment is written, then each oversized segment is refused with the
/// file unchanged, and the writer still takes a segment that fits.
fn refusals_leave_the_file_as_it_was(
    path: &Path,
    limits: fn(u64) -> ReadLimits,
    resource: &'static str,
) -> varlit::Result<()> {
    let spec = LimitedFormat::spec();
    // Room for the first segment, then for a segment with 8 payload bytes.
    let first_len = BARE + 5;
    let limit = first_len + BARE + 8;
    let mut writer = spec.create_layout_writer_with_limits(path, limits(limit))?;
    writer.write_segment(SegmentWrite::new("Data", &fields(1), &[], b"abc", b"de"))?;
    writer.flush()?;
    let before = std::fs::read(path).unwrap();
    assert_eq!(before.len() as u64, first_len);

    // The metadata alone passes the limit.
    assert_limit(
        writer.write_segment(SegmentWrite::new("Data", &fields(2), &[], &[b'm'; 21], b"")),
        resource,
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
    // The metadata fits; the raw region passes the limit.
    assert_limit(
        writer.write_segment(SegmentWrite::new(
            "Data",
            &fields(2),
            &[],
            b"mmmm",
            &[b'r'; 17],
        )),
        resource,
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
    // Both fit the bytes left before the limit; the footer after them does not.
    assert_limit(
        writer.write_segment(SegmentWrite::new(
            "Data",
            &fields(2),
            &[],
            b"mmmm",
            b"rrrrr",
        )),
        resource,
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
    // The same refusal when the payload arrives in pieces.
    assert_limit(
        writer.write_segment_streamed(SegmentWriteStream::new(
            "Data",
            &fields(2),
            &[],
            |out: &mut dyn Write| {
                out.write_all(b"mm")?;
                out.write_all(b"mm")?;
                Ok(())
            },
            |out: &mut dyn Write| {
                for _ in 0..17 {
                    out.write_all(b"r")?;
                }
                Ok(())
            },
        )),
        resource,
    );
    assert_eq!(std::fs::read(path).unwrap(), before);

    // Exactly at the limit is written, and the file reads back whole.
    writer.write_segment(SegmentWrite::new("Data", &fields(3), &[], b"mmmm", b"rrrr"))?;
    writer.flush()?;
    drop(writer);
    let after = std::fs::read(path).unwrap();
    assert_eq!(after.len() as u64, limit);
    assert_eq!(after[..before.len()], before[..]);

    let reader = spec.open_layout_reader_with_limits(path, limits(limit))?;
    assert_eq!(reader.segment_count(), 2);
    let mut out = Vec::new();
    reader.read_metadata_into(0, &mut out)?;
    assert_eq!(out, b"abc");
    reader.read_raw_into(1, &mut out)?;
    assert_eq!(out, b"rrrr");
    assert_eq!(
        reader.segment(1)?.expect("segment 1").field("kind"),
        Some(&LayoutValue::U32(3))
    );
    Ok(())
}

#[test]
fn a_segment_that_passes_the_file_length_limit_part_way_is_rolled_back() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    refusals_leave_the_file_as_it_was(
        &dir.path().join("file-len.bin"),
        |limit| ReadLimits::missing().with_max_file_len(limit),
        "file length",
    )
}

#[test]
fn a_segment_that_passes_the_scan_limit_part_way_is_rolled_back() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    refusals_leave_the_file_as_it_was(
        &dir.path().join("scan.bin"),
        |limit| ReadLimits::missing().with_max_scan_bytes(limit),
        "scan bytes",
    )
}
