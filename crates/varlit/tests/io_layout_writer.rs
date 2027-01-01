//! A layout writer whose write fails at every byte of what it appends: the
//! file goes back to what it was, and the writer takes the same segment
//! afterwards.
//!
//! A segment is written front to back and its finalized fields are then
//! patched in place, below bytes already written, so the kernel's limit
//! cannot fail a patch without failing an earlier write first: a failing
//! patch is not covered here.
#![cfg(target_os = "linux")]

#[path = "support/io_limit.rs"]
mod io_limit;

use std::io::Write;
use std::path::Path;

use io_limit::{is_efbig, isolated, limited};
use varlit::{
    LayoutFieldValue, LayoutValue, LayoutWriter, SegmentWrite, SegmentWriteStream, varlit_format,
};

varlit_format! {
    pub format CutFormat {
        magic: b"IOLW";
        version: 1;
        endian: little;
        schema_hash: computed;
        preset: none;

        layout {
            file_header Head {
                bytes magic = b"IOLWHEAD";
                // Longer than a lock marker, which is written under the same
                // limit before it.
                bytes note0 = b"nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn";
                bytes note1 = b"nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn";
                bytes note2 = b"nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn";
                bytes note3 = b"nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn";
                bytes note4 = b"nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn";
                bytes note5 = b"nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn";
            }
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

fn kind(kind: u32) -> [LayoutFieldValue; 1] {
    [LayoutFieldValue::new("kind", LayoutValue::U32(kind))]
}

fn create(path: &Path) -> varlit::Result<LayoutWriter> {
    LayoutWriter::create(CutFormat::spec(), path)
}

fn first(writer: &mut LayoutWriter) -> varlit::Result<()> {
    writer
        .write_segment(SegmentWrite::new("Data", &kind(1), &[], b"abc", b"de"))
        .map(drop)
}

/// The segment under test, whole or in pieces.
fn second(writer: &mut LayoutWriter, streamed: bool) -> varlit::Result<()> {
    if !streamed {
        return writer
            .write_segment(SegmentWrite::new(
                "Data",
                &kind(2),
                &[],
                b"metadata",
                b"raw bytes",
            ))
            .map(drop);
    }
    writer
        .write_segment_streamed(SegmentWriteStream::new(
            "Data",
            &kind(2),
            &[],
            |out: &mut dyn Write| {
                out.write_all(b"meta")?;
                out.write_all(b"data")?;
                Ok(())
            },
            |out: &mut dyn Write| {
                out.write_all(b"raw ")?;
                out.write_all(b"bytes")?;
                Ok(())
            },
        ))
        .map(drop)
}

fn check(path: &Path, segments: usize) -> varlit::Result<()> {
    let reader = CutFormat::spec().open_layout_reader(path)?;
    assert_eq!(reader.segment_count(), segments);
    let mut out = Vec::new();
    reader.read_raw_into(0, &mut out)?;
    assert_eq!(out, b"de");
    for index in 1..segments {
        reader.read_metadata_into(index, &mut out)?;
        assert_eq!(out, b"metadata");
        reader.read_raw_into(index, &mut out)?;
        assert_eq!(out, b"raw bytes");
        assert_eq!(
            reader.segment(index)?.expect("a segment").field("kind"),
            Some(&LayoutValue::U32(2))
        );
    }
    Ok(())
}

#[test]
fn a_segment_that_cannot_be_written_is_taken_back_whole() {
    isolated(
        "a_segment_that_cannot_be_written_is_taken_back_whole",
        || {
            failed_segments().expect("the trials");
        },
    );
}

fn failed_segments() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("segment.vl");
    for streamed in [false, true] {
        let mut writer = create(&path)?;
        first(&mut writer)?;
        writer.flush()?;
        let before = std::fs::read(&path)?;
        second(&mut writer, streamed)?;
        writer.flush()?;
        drop(writer);
        let whole = std::fs::read(&path)?;
        check(&path, 2)?;

        let mut writer = create(&path)?;
        first(&mut writer)?;
        for cut in before.len()..whole.len() {
            let context = format!("streamed {streamed}, cut at {cut}");
            let failed = limited(cut as u64, || second(&mut writer, streamed));
            assert!(
                failed.as_ref().is_err_and(is_efbig),
                "{context}: {failed:?}"
            );
            assert!(
                std::fs::read(&path)? == before,
                "{context}: bytes were left"
            );
            // The writer is not refusing: its later calls work.
            writer.flush()?;
            writer.sync()?;
        }
        second(&mut writer, streamed)?;
        second(&mut writer, streamed)?;
        writer.sync()?;
        drop(writer);
        assert!(std::fs::read(&path)?[..whole.len()] == whole[..]);
        check(&path, 3)?;
    }
    Ok(())
}

#[test]
fn a_layout_create_that_cannot_write_its_header_fails_and_can_be_repeated() {
    isolated(
        "a_layout_create_that_cannot_write_its_header_fails_and_can_be_repeated",
        || failed_headers().expect("the trials"),
    );
}

fn failed_headers() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("header.vl");
    let marker_path = directory.path().join("header.vl.lock");
    let writer = create(&path)?;
    let marker = std::fs::metadata(&marker_path)?.len();
    drop(writer);
    let header = std::fs::metadata(&path)?.len();
    assert!(marker < header, "{marker} and {header}");
    for cut in 0..header {
        let failed = limited(cut, || create(&path).map(drop));
        assert!(
            failed.as_ref().is_err_and(is_efbig),
            "cut at {cut}: {failed:?}"
        );
        let left = std::fs::metadata(&marker_path).map_or(0, |marker| marker.len());
        assert_eq!(left, 0, "cut at {cut}: a lock marker was left");
        let mut writer = create(&path)?;
        first(&mut writer)?;
        second(&mut writer, false)?;
        writer.sync()?;
        drop(writer);
        check(&path, 2)?;
    }
    Ok(())
}
