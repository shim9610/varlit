//! Writing files of a custom layout: segments of any size, given whole or in
//! pieces, segments that are refused or whose callback fails, syncs and
//! reopens, against what a reader must then find.

use std::io::Write;
use std::path::Path;

use varlit::{
    Error, LayoutFieldValue, LayoutReader, LayoutSegmentInfo, LayoutValue, LayoutWriter,
    SegmentWrite, SegmentWriteStream,
};

use crate::FuzzLayoutFormat;

struct Segment {
    info: LayoutSegmentInfo,
    kind: u32,
    metadata: Vec<u8>,
    raw: Vec<u8>,
}

fn bytes(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|at| (at as u8).wrapping_mul(31) ^ seed)
        .collect()
}

/// A length the input picks: mostly short, some past a buffer.
fn length(pick: u8) -> usize {
    match pick {
        0..=199 => usize::from(pick),
        200..=249 => usize::from(pick - 199) * 577,
        _ => usize::from(pick - 249) * 40_000,
    }
}

fn check(path: &Path, segments: &[Segment]) {
    let reader = LayoutReader::open(FuzzLayoutFormat::spec(), path).expect("a reader");
    assert_eq!(reader.segments().count(), segments.len());
    let mut out = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let info = reader
            .segments()
            .nth(index)
            .expect("a segment")
            .expect("a readable segment");
        assert_eq!(info, segment.info, "segment {index}");
        let kind = info
            .fields
            .iter()
            .find(|field| field.name == "kind")
            .expect("the kind");
        assert_eq!(kind.value, LayoutValue::U32(segment.kind));
        reader
            .read_metadata_into(index, &mut out)
            .expect("the metadata");
        assert!(out == segment.metadata, "metadata of segment {index}");
        reader
            .read_raw_into(index, &mut out)
            .expect("the raw bytes");
        assert!(out == segment.raw, "raw bytes of segment {index}");
    }
}

/// Runs one history of four-byte operations.
pub fn run(data: &[u8]) {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let path = dir.path().join("layout.bin");
    let spec = FuzzLayoutFormat::spec();
    let mut writer = LayoutWriter::create(spec, &path).expect("a new file");
    let mut segments: Vec<Segment> = Vec::new();
    for (step, operation) in data.as_chunks::<4>().0.iter().take(24).enumerate() {
        let [op, a, b, c] = *operation;
        let kind = u32::from_le_bytes([c, a, b, step as u8]);
        let (metadata, raw) = (bytes(a ^ c, length(a)), bytes(b ^ c, length(b)));
        let fields = [LayoutFieldValue::new("kind", LayoutValue::U32(kind))];
        let len = || std::fs::metadata(&path).expect("the file").len();
        let before = len();
        match op % 8 {
            0..=3 => {
                let written = if op % 8 < 2 {
                    writer.write_segment(SegmentWrite::new("Data", &fields, &[], &metadata, &raw))
                } else {
                    let step = usize::from(c) + 1;
                    writer.write_segment_streamed(SegmentWriteStream::new(
                        "Data",
                        &fields,
                        &[],
                        |out: &mut dyn Write| {
                            for piece in metadata.chunks(step) {
                                out.write_all(piece)?;
                            }
                            Ok(())
                        },
                        |out: &mut dyn Write| {
                            for piece in raw.chunks(step) {
                                out.write_all(piece)?;
                            }
                            Ok(())
                        },
                    ))
                };
                match written {
                    Ok(info) => {
                        assert_eq!(info.segment_start, before);
                        assert_eq!(info.metadata_len, metadata.len() as u64);
                        assert_eq!(info.raw_len, raw.len() as u64);
                        segments.push(Segment {
                            info,
                            kind,
                            metadata,
                            raw,
                        });
                    }
                    // The format's own limits: the file stays as it was.
                    Err(Error::LimitExceeded { .. }) => assert_eq!(len(), before),
                    Err(error) => panic!("a segment was refused: {error:?}"),
                }
            }
            4 => {
                // A callback that writes a part and fails.
                let cut = usize::from(c) % (raw.len() + 1);
                let failed = writer.write_segment_streamed(SegmentWriteStream::new(
                    "Data",
                    &fields,
                    &[],
                    |out: &mut dyn Write| Ok(out.write_all(&metadata)?),
                    |out: &mut dyn Write| {
                        out.write_all(&raw[..cut])?;
                        Err(Error::InvalidCanonicalEncoding("the callback failed"))
                    },
                ));
                assert!(failed.is_err(), "a failed callback wrote a segment");
                assert_eq!(len(), before, "a failed segment left bytes");
            }
            5 => {
                // Fields that do not fit the declaration: missing, of another
                // type, out of range.
                let wrong = [LayoutFieldValue::new(
                    "kind",
                    LayoutValue::Bytes(vec![a; 4]),
                )];
                let (name, given): (_, &[LayoutFieldValue]) = match a % 4 {
                    0 => ("Data", &[]),
                    1 => ("Data", &wrong),
                    2 => ("Other", &fields),
                    _ => (
                        "Data",
                        &[LayoutFieldValue::new("kind", LayoutValue::I64(-1))],
                    ),
                };
                let refused =
                    writer.write_segment(SegmentWrite::new(name, given, &[], &metadata, &raw));
                assert!(refused.is_err(), "fields that do not fit were written");
                assert_eq!(len(), before, "a refused segment left bytes");
            }
            6 => {
                if a % 2 == 0 {
                    writer.flush().expect("a flush");
                } else {
                    writer.sync().expect("a sync");
                }
                check(&path, &segments);
            }
            _ => {
                drop(writer);
                writer = LayoutWriter::open(spec, &path).expect("a reopened writer");
            }
        }
    }
    writer.sync().expect("a sync");
    drop(writer);
    check(&path, &segments);
}

/// Histories for the corpus and the tests.
pub fn seeds() -> Vec<(String, Vec<u8>)> {
    (0..12u8)
        .map(|seed| {
            let data = (0..12u8)
                .flat_map(|step| [seed + step, step * 23, seed * 21 + step, seed ^ step])
                .collect();
            (format!("history-{seed}"), data)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_kind_of_operation() {
        for (_, data) in super::seeds() {
            super::run(&data);
        }
    }
}
