//! Custom-layout segment dispatch with a segment that declares no literal
//! key: it is the fallback for any lead-in no keyed segment claims. Also the
//! truncation outcomes of dispatch, with and without a fallback.

use std::path::Path;

use varlit::{Error, LayoutFieldValue, LayoutValue, SegmentWrite, varlit_format};

varlit_format! {
    pub format FallbackFormat {
        magic: b"FBAK";
        version: 1;
        endian: little;
        schema_hash: computed;

        layout {
            segment Tagged repeat until_eof {
                lead_in TaggedLeadIn {
                    bytes tag = b"KEYD";
                    u32 channel;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata TaggedMetadata;
                raw_region TaggedRaw;
            }

            // The lead-in starts with a caller field: nothing to dispatch on.
            segment Untagged repeat until_eof {
                lead_in UntaggedLeadIn {
                    u32 code;
                    u16 flavour;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata UntaggedMetadata;
                raw_region UntaggedRaw;
            }
        }
    }
}

varlit_format! {
    pub format KeyedOnlyFormat {
        magic: b"KONL";
        version: 1;
        endian: little;
        schema_hash: computed;

        layout {
            segment First repeat until_eof {
                lead_in FirstLeadIn {
                    bytes tag = b"ONE1";
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata FirstMetadata;
                raw_region FirstRaw;
            }

            segment Second repeat until_eof {
                lead_in SecondLeadIn {
                    bytes tag = b"TWO2";
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata SecondMetadata;
                raw_region SecondRaw;
            }
        }
    }
}

const TAGGED_LEAD_IN: u64 = 4 + 4 + 8 + 8;
const UNTAGGED_LEAD_IN: u64 = 4 + 2 + 8 + 8;

fn read_bytes(fill: impl FnOnce(&mut Vec<u8>) -> varlit::Result<()>) -> varlit::Result<Vec<u8>> {
    let mut out = Vec::new();
    fill(&mut out)?;
    Ok(out)
}

fn tagged(channel: u32) -> [LayoutFieldValue; 1] {
    [LayoutFieldValue::new("channel", LayoutValue::U32(channel))]
}

fn untagged(code: u32, flavour: u16) -> [LayoutFieldValue; 2] {
    [
        LayoutFieldValue::new("code", LayoutValue::U32(code)),
        LayoutFieldValue::new("flavour", LayoutValue::U16(flavour)),
    ]
}

/// Tagged, untagged, tagged, untagged; returns the start of the last one.
fn write_mixed(path: &Path) -> varlit::Result<u64> {
    let mut writer = FallbackFormat::create_layout_writer(path)?;
    writer.write_segment(SegmentWrite::new(
        "Tagged",
        &tagged(7),
        &[],
        b"meta-a",
        b"aaaa",
    ))?;
    let first = writer.write_segment(SegmentWrite::new(
        "Untagged",
        &untagged(41, 2),
        &[],
        b"plain",
        b"pp",
    ))?;
    assert_eq!(first.lead_in_len, UNTAGGED_LEAD_IN);
    let middle =
        writer.write_segment(SegmentWrite::new("Tagged", &tagged(8), &[], b"meta-b", b""))?;
    assert_eq!(middle.lead_in_len, TAGGED_LEAD_IN);
    let last = writer.write_segment(SegmentWrite::new(
        "Untagged",
        &untagged(42, 3),
        &[],
        b"",
        b"tail",
    ))?;
    writer.flush()?;
    Ok(last.segment_start)
}

#[test]
fn a_segment_without_a_key_is_read_where_no_keyed_segment_matches() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.bin");
    write_mixed(&path)?;

    let reader = FallbackFormat::open_layout_reader(&path)?;
    assert_eq!(reader.segment_count(), 4);
    let names: Vec<_> = (0..4)
        .map(|index| reader.segment(index).unwrap().expect("segment").name)
        .collect();
    assert_eq!(names, ["Tagged", "Untagged", "Tagged", "Untagged"]);

    let plain = reader.segment(1)?.expect("segment 1");
    assert_eq!(plain.field("code"), Some(&LayoutValue::U32(41)));
    assert_eq!(plain.field("flavour"), Some(&LayoutValue::U16(2)));
    assert_eq!(read_bytes(|o| reader.read_metadata_into(1, o))?, b"plain");
    assert_eq!(read_bytes(|o| reader.read_raw_into(1, o))?, b"pp");
    let tail = reader.segment(3)?.expect("segment 3");
    assert_eq!(tail.field("code"), Some(&LayoutValue::U32(42)));
    assert_eq!(read_bytes(|o| reader.read_raw_into(3, o))?, b"tail");
    let keyed = reader.segment(2)?.expect("segment 2");
    assert_eq!(keyed.field("channel"), Some(&LayoutValue::U32(8)));
    assert_eq!(read_bytes(|o| reader.read_metadata_into(2, o))?, b"meta-b");
    drop(reader);

    // A writer reopened on the file dispatches the same way and appends.
    let mut writer = FallbackFormat::open_layout_writer(&path)?;
    writer.write_segment(SegmentWrite::new(
        "Untagged",
        &untagged(43, 4),
        &[],
        b"m",
        b"r",
    ))?;
    writer.flush()?;
    drop(writer);
    let reader = FallbackFormat::open_layout_reader(&path)?;
    assert_eq!(reader.segment_count(), 5);
    let appended = reader.segment(4)?.expect("segment 4");
    assert_eq!(appended.name, "Untagged");
    assert_eq!(appended.field("code"), Some(&LayoutValue::U32(43)));
    Ok(())
}

#[test]
fn a_fallback_lead_in_cut_short_is_a_truncated_lead_in() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cut.bin");
    let last = write_mixed(&path)?;
    let whole = std::fs::read(&path).unwrap();
    // Shorter than the keyed segment's tag, then longer than the tag but
    // shorter than the fallback's lead-in.
    for keep in [2, UNTAGGED_LEAD_IN - 1] {
        let cut = &whole[..(last + keep) as usize];
        std::fs::write(&path, cut).unwrap();
        match FallbackFormat::open_layout_reader(&path) {
            Err(Error::LayoutTruncatedLeadIn { offset }) => assert_eq!(offset, last),
            Err(other) => panic!("expected a truncated lead-in, got {other:?}"),
            Ok(_) => panic!("a lead-in of {keep} bytes was read"),
        }
        assert_eq!(std::fs::read(&path).unwrap(), cut);
    }
    Ok(())
}

#[test]
fn a_keyed_lead_in_cut_short_is_a_truncated_lead_in() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keyed-cut.bin");
    let mut writer = KeyedOnlyFormat::create_layout_writer(&path)?;
    writer.write_segment(SegmentWrite::new("First", &[], &[], b"m", b"r"))?;
    writer.write_segment(SegmentWrite::new("Second", &[], &[], b"mm", b"rr"))?;
    writer.flush()?;
    drop(writer);
    let whole = std::fs::read(&path).unwrap();
    let end = whole.len() as u64;
    assert_eq!(
        KeyedOnlyFormat::open_layout_reader(&path)?.segment_count(),
        2
    );

    let open_with_tail = |tail: &[u8]| {
        let mut bytes = whole.clone();
        bytes.extend_from_slice(tail);
        std::fs::write(&path, &bytes).unwrap();
        KeyedOnlyFormat::open_layout_reader(&path).map(|reader| reader.segment_count())
    };
    // Too short to compare with any key.
    assert!(matches!(
        open_with_tail(b"ON"),
        Err(Error::LayoutTruncatedLeadIn { offset }) if offset == end
    ));
    // A whole key whose lead-in the file ends inside.
    assert!(matches!(
        open_with_tail(b"TWO2\0\0\0"),
        Err(Error::LayoutTruncatedLeadIn { offset }) if offset == end
    ));
    // A whole tag no segment declares.
    assert!(matches!(
        open_with_tail(b"NONE\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
        Err(Error::LayoutNoMatchingSegment { offset }) if offset == end
    ));
    Ok(())
}

varlit_format! {
    pub format TwoFallbacksFormat {
        magic: b"FB2X";
        version: 1;
        endian: little;
        schema_hash: computed;

        layout {
            segment Left repeat until_eof {
                lead_in LeftLeadIn {
                    u32 code;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata LeftMetadata;
                raw_region LeftRaw;
            }

            segment Right repeat until_eof {
                lead_in RightLeadIn {
                    u16 code;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata RightMetadata;
                raw_region RightRaw;
            }
        }
    }
}

#[test]
fn a_layout_with_two_segments_without_keys_is_refused_before_any_file_exists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two.bin");
    assert!(matches!(
        TwoFallbacksFormat::spec().validate(),
        Err(Error::InvalidFormatSpec(_))
    ));
    assert!(matches!(
        TwoFallbacksFormat::create_layout_writer(&path).map(|_| ()),
        Err(Error::InvalidFormatSpec(_))
    ));
    assert!(!path.exists(), "a refused create leaves no file");
}
