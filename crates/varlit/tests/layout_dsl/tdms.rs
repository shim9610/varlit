// Multi-segment dispatch and TDMS-style layouts: physical lead-in offsets,
// reopen and append, the public-API adapter and corruption refusals.

// Included by `layout_dsl.rs`, whose module it shares.

#[test]
fn multi_segment_layout_dispatches_by_leading_literal_tag() -> varlit::Result<()> {
    let path = temp_path("multi_physical_layout");
    cleanup(&path);

    {
        let mut writer = MultiPhysicalFormat::create_layout_writer(&path)?;
        let control =
            writer.write_control_segment(MultiPhysicalFormatControlSegmentLayoutWrite {
                fields: MultiPhysicalFormatControlSegmentLayoutFields { code: 99 },
                footer_fields: MultiPhysicalFormatControlSegmentLayoutFooterFields,
                metadata: b"control-meta",
                raw: b"",
            })?;
        assert_eq!(control.tag()?, b"CTRL");
        assert_eq!(control.version()?, 1);
        assert_eq!(control.code()?, 99);

        writer.write_data_segment(MultiPhysicalFormatDataSegmentLayoutWrite {
            fields: MultiPhysicalFormatDataSegmentLayoutFields { channel: 7 },
            footer_fields: MultiPhysicalFormatDataSegmentLayoutFooterFields,
            metadata: b"data-a",
            raw: b"aaaa",
        })?;
        writer.write_data_segment(MultiPhysicalFormatDataSegmentLayoutWrite {
            fields: MultiPhysicalFormatDataSegmentLayoutFields { channel: 8 },
            footer_fields: MultiPhysicalFormatDataSegmentLayoutFooterFields,
            metadata: b"data-bb",
            raw: b"bbbbbb",
        })?;

        assert!(matches!(
            writer.write_control_segment(MultiPhysicalFormatControlSegmentLayoutWrite {
                fields: MultiPhysicalFormatControlSegmentLayoutFields { code: 100 },
                footer_fields: MultiPhysicalFormatControlSegmentLayoutFooterFields,
                metadata: b"second",
                raw: b"",
            }),
            Err(Error::LayoutRepeatedOnceSegment { .. })
        ));
        writer.flush()?;
    }

    let reader = MultiPhysicalFormat::open_layout_reader(&path)?;
    assert_eq!(reader.segment_count(), 3);
    assert_eq!(
        reader.segment(0)?.expect("segment 0").name,
        "ControlSegment"
    );
    assert_eq!(reader.segment(1)?.expect("segment 1").name, "DataSegment");
    assert_eq!(reader.segment(2)?.expect("segment 2").name, "DataSegment");
    assert_eq!(read_bytes(|o| reader.read_metadata_into(1, o))?, b"data-a");
    assert_eq!(
        read_bytes(|o| reader.read_data_segment_metadata_into(0, o))?,
        b"data-a"
    );
    assert_eq!(
        read_bytes(|o| reader.read_data_segment_metadata_into(1, o))?,
        b"data-bb"
    );
    assert_eq!(
        read_bytes(|o| reader.read_data_segment_raw_into(0, o))?,
        b"aaaa"
    );
    assert_eq!(
        read_bytes(|o| reader.read_data_segment_raw_into(1, o))?,
        b"bbbbbb"
    );

    let controls = reader.control_segments()?;
    let data = reader.data_segments()?;
    assert_eq!(controls.len(), 1);
    assert_eq!(data.len(), 2);
    assert_eq!(reader.control_segment(0)?.unwrap().code()?, 99);
    assert_eq!(reader.data_segment(0)?.unwrap().channel()?, 7);
    assert_eq!(reader.data_segment(1)?.unwrap().channel()?, 8);
    assert!(reader.data_segment(2)?.is_none());

    cleanup(&path);
    Ok(())
}

#[test]
fn multi_segment_layout_dispatches_by_extended_literal_prefix() -> varlit::Result<()> {
    let path = temp_path("same_tag_physical_layout");
    cleanup(&path);

    {
        let mut writer = SameTagPhysicalFormat::create_layout_writer(&path)?;
        writer.write_raw_segment(SameTagPhysicalFormatRawSegmentLayoutWrite {
            fields: SameTagPhysicalFormatRawSegmentLayoutFields,
            footer_fields: SameTagPhysicalFormatRawSegmentLayoutFooterFields,
            metadata: b"raw-meta",
            raw: b"raw",
        })?;
        writer.write_meta_segment(SameTagPhysicalFormatMetaSegmentLayoutWrite {
            fields: SameTagPhysicalFormatMetaSegmentLayoutFields,
            footer_fields: SameTagPhysicalFormatMetaSegmentLayoutFooterFields,
            metadata: b"meta-meta",
            raw: b"meta",
        })?;
        writer.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..4], b"STAG");
    assert_eq!(u16_at(&bytes, 4), 2);

    let reader = SameTagPhysicalFormat::open_layout_reader(&path)?;
    assert_eq!(reader.segment_count(), 2);
    assert_eq!(reader.segment(0)?.expect("segment 0").name, "RawSegment");
    assert_eq!(reader.segment(1)?.expect("segment 1").name, "MetaSegment");
    assert_eq!(
        read_bytes(|o| reader.read_raw_segment_raw_into(0, o))?,
        b"raw"
    );
    assert_eq!(
        read_bytes(|o| reader.read_meta_segment_raw_into(0, o))?,
        b"meta"
    );
    assert_eq!(reader.raw_segment(0)?.unwrap().kind()?, 2);
    assert_eq!(reader.meta_segment(0)?.unwrap().kind()?, 1);

    cleanup(&path);
    Ok(())
}

#[test]
fn multi_segment_layout_rejects_repeated_once_segment_on_scan() -> varlit::Result<()> {
    let path = temp_path("multi_physical_repeated_once_scan");
    cleanup(&path);

    let mut bytes = control_segment_bytes(1, b"first");
    bytes.extend_from_slice(&control_segment_bytes(2, b"second"));
    write(&path, &bytes)?;

    assert!(matches!(
        MultiPhysicalFormat::open_layout_reader(&path),
        Err(Error::LayoutRepeatedOnceSegment { .. })
    ));

    cleanup(&path);
    Ok(())
}

#[test]
fn tdms_style_layout_writes_physical_leadin_offsets_and_raw_region() -> varlit::Result<()> {
    let path = temp_path("tdms_physical_layout");
    cleanup(&path);

    let metadata = b"objects-and-properties";
    let raw = f64_bytes(&[0.25, 0.50, 0.75]);
    let fields = [
        LayoutFieldValue::new("toc_mask", LayoutValue::U32(0x1110)),
        LayoutFieldValue::new("version", LayoutValue::U32(4713)),
    ];

    {
        let mut writer = TdmsPhysicalFormat::create_layout_writer(&path)?;
        let info = writer.write_segment(SegmentWrite::new(
            "TdmsSegment",
            &fields,
            &[],
            metadata,
            &raw,
        ))?;
        assert_eq!(info.segment_start, 0);
        assert_eq!(info.lead_in_len, 28);
        assert_eq!(info.metadata_offset, 28);
        assert_eq!(info.raw_offset, 28 + metadata.len() as u64);
        assert_eq!(
            info.segment_end,
            28 + metadata.len() as u64 + raw.len() as u64
        );
        writer.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..4], b"TDSm");
    assert_eq!(u32_at(&bytes, 4), 0x1110);
    assert_eq!(u32_at(&bytes, 8), 4713);
    assert_eq!(u64_at(&bytes, 12), (metadata.len() + raw.len()) as u64);
    assert_eq!(u64_at(&bytes, 20), metadata.len() as u64);
    let raw_start = 28 + metadata.len();
    assert_eq!(&bytes[28..raw_start], metadata);
    assert_eq!(&bytes[raw_start..], raw);
    assert_eq!(f64_values(&bytes[raw_start..]), vec![0.25, 0.50, 0.75]);

    let reader = TdmsPhysicalFormat::open_layout_reader(&path)?;
    assert_eq!(reader.segment_count(), 1);
    let segment = &reader.segment(0)?.expect("segment 0");
    assert_eq!(segment.field("toc_mask"), Some(&LayoutValue::U32(0x1110)));
    assert_eq!(segment.field("version"), Some(&LayoutValue::U32(4713)));
    assert_eq!(
        segment.field("next_segment_offset"),
        Some(&LayoutValue::U64((metadata.len() + raw.len()) as u64))
    );
    assert_eq!(
        segment.field("raw_data_offset"),
        Some(&LayoutValue::U64(metadata.len() as u64))
    );
    assert_eq!(segment.metadata_len, metadata.len() as u64);
    assert_eq!(segment.raw_len, raw.len() as u64);
    assert_eq!(read_bytes(|o| reader.read_metadata_into(0, o))?, metadata);
    assert_eq!(
        read_bytes(|o| reader.read_metadata_range_into(0, 0, 7, o))?,
        b"objects"
    );
    assert_eq!(read_bytes(|o| reader.read_raw_into(0, o))?, raw);
    assert_eq!(
        f64_values(&read_bytes(
            |o| reader.read_tdms_segment_raw_range_into(0, 8, 8, o)
        )?),
        vec![0.50]
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn tdms_style_layout_reopens_and_appends_multiple_segments() -> varlit::Result<()> {
    let path = temp_path("tdms_physical_append");
    cleanup(&path);
    let fields = [
        LayoutFieldValue::new("toc_mask", LayoutValue::U32(0x1108)),
        LayoutFieldValue::new("version", LayoutValue::U32(4713)),
    ];

    {
        let mut writer = TdmsPhysicalFormat::create_layout_writer(&path)?;
        writer.write_segment(SegmentWrite::new(
            "TdmsSegment",
            &fields,
            &[],
            b"meta-a",
            &f64_bytes(&[1.0, 2.0]),
        ))?;
        writer.flush()?;
    }

    {
        let mut writer = TdmsPhysicalFormat::open_layout_writer(&path)?;
        writer.write_segment(SegmentWrite::new(
            "TdmsSegment",
            &fields,
            &[],
            b"meta-bb",
            &f64_bytes(&[3.0]),
        ))?;
        writer.flush()?;
    }

    let reader = TdmsPhysicalFormat::open_layout_reader(&path)?;
    assert_eq!(reader.segment_count(), 2);
    assert_eq!(read_bytes(|o| reader.read_metadata_into(0, o))?, b"meta-a");
    assert_eq!(
        f64_values(&read_bytes(|o| reader.read_raw_into(0, o))?),
        vec![1.0, 2.0]
    );
    assert_eq!(read_bytes(|o| reader.read_metadata_into(1, o))?, b"meta-bb");
    assert_eq!(
        f64_values(&read_bytes(|o| reader.read_raw_into(1, o))?),
        vec![3.0]
    );
    assert_eq!(
        reader.segment(1)?.expect("segment 1").field("toc_mask"),
        Some(&LayoutValue::U32(0x1108))
    );
    assert_eq!(
        reader.segment(1)?.expect("segment 1").segment_start,
        reader.segment(0)?.expect("segment 0").segment_end
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn tdms_physical_adapter_can_encode_metadata_and_raw_with_public_api() -> varlit::Result<()> {
    let path = temp_path("tdms_physical_adapter");
    cleanup(&path);

    let first_metadata = TdmsCompatMetadata {
        objects: vec![
            TdmsCompatObject {
                path: s("/"),
                raw_data_index: TdmsRawDataIndex::None,
                properties: vec![TdmsCompatProperty::String {
                    name: s("title"),
                    value: s("Varlit physical adapter smoke"),
                }],
            },
            TdmsCompatObject {
                path: s("/'Measured Data'"),
                raw_data_index: TdmsRawDataIndex::None,
                properties: Vec::new(),
            },
            TdmsCompatObject {
                path: s("/'Measured Data'/'Amplitude'"),
                raw_data_index: TdmsRawDataIndex::New {
                    data_type: TDMS_TYPE_DOUBLE_FLOAT,
                    dimensions: 1,
                    values: 4,
                },
                properties: vec![
                    TdmsCompatProperty::String {
                        name: s("unit"),
                        value: s("V"),
                    },
                    TdmsCompatProperty::F64 {
                        name: s("wf_increment"),
                        value: 0.001,
                    },
                ],
            },
        ],
    };
    let second_metadata = TdmsCompatMetadata {
        objects: vec![TdmsCompatObject {
            path: s("/'Measured Data'/'Amplitude'"),
            raw_data_index: TdmsRawDataIndex::New {
                data_type: TDMS_TYPE_DOUBLE_FLOAT,
                dimensions: 1,
                values: 2,
            },
            properties: vec![TdmsCompatProperty::I64 {
                name: s("sample_count"),
                value: 6,
            }],
        }],
    };
    let first_metadata_bytes = encode_tdms_compat_metadata(&first_metadata);
    let second_metadata_bytes = encode_tdms_compat_metadata(&second_metadata);
    let first_raw = f64_bytes(&[0.10, 0.20, 0.30, 0.40]);
    let second_raw = f64_bytes(&[0.50, 0.60]);

    {
        let mut writer = TdmsPhysicalFormat::create_layout_writer(&path)?;
        writer.write_tdms_segment(TdmsPhysicalFormatTdmsSegmentLayoutWrite {
            fields: TdmsPhysicalFormatTdmsSegmentLayoutFields {
                toc_mask: TDMS_TOC_METADATA | TDMS_TOC_NEW_OBJECT_LIST | TDMS_TOC_RAW_DATA,
                version: TDMS_VERSION,
            },
            footer_fields: TdmsPhysicalFormatTdmsSegmentLayoutFooterFields,
            metadata: &first_metadata_bytes,
            raw: &first_raw,
        })?;
        writer.write_tdms_segment(TdmsPhysicalFormatTdmsSegmentLayoutWrite {
            fields: TdmsPhysicalFormatTdmsSegmentLayoutFields {
                toc_mask: TDMS_TOC_METADATA | TDMS_TOC_RAW_DATA,
                version: TDMS_VERSION,
            },
            footer_fields: TdmsPhysicalFormatTdmsSegmentLayoutFooterFields,
            metadata: &second_metadata_bytes,
            raw: &second_raw,
        })?;
        writer.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..4], b"TDSm");

    let reader = TdmsPhysicalFormat::open_layout_reader(&path)?;
    let segments = reader.tdms_segments()?;
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].tag()?, b"TDSm");
    assert_eq!(segments[0].version()?, TDMS_VERSION);
    assert_eq!(
        segments[0].next_segment_offset()?,
        (first_metadata_bytes.len() + first_raw.len()) as u64
    );
    assert_eq!(
        segments[0].raw_data_offset()?,
        first_metadata_bytes.len() as u64
    );
    assert_eq!(
        segments[1].next_segment_offset()?,
        (second_metadata_bytes.len() + second_raw.len()) as u64
    );
    assert_eq!(
        segments[1].raw_data_offset()?,
        second_metadata_bytes.len() as u64
    );

    let decoded_first = decode_tdms_compat_metadata(&read_bytes(|o| {
        reader.read_tdms_segment_metadata_into(0, o)
    })?);
    let decoded_second = decode_tdms_compat_metadata(&read_bytes(|o| {
        reader.read_tdms_segment_metadata_into(1, o)
    })?);
    assert_eq!(decoded_first, first_metadata);
    assert_eq!(decoded_second, second_metadata);
    assert_eq!(
        f64_values(&read_bytes(|o| reader.read_tdms_segment_raw_into(0, o))?),
        vec![0.10, 0.20, 0.30, 0.40]
    );
    assert_eq!(
        f64_values(&read_bytes(|o| reader.read_tdms_segment_raw_into(1, o))?),
        vec![0.50, 0.60]
    );
    assert_eq!(segments[1].segment_start(), segments[0].segment_end());

    cleanup(&path);
    Ok(())
}

#[test]
fn tdms_style_layout_rejects_corrupt_physical_segments() -> varlit::Result<()> {
    let bad_tag = temp_path("tdms_bad_tag");
    let truncated = temp_path("tdms_truncated");
    let bad_bounds = temp_path("tdms_bad_bounds");
    cleanup(&bad_tag);
    cleanup(&truncated);
    cleanup(&bad_bounds);

    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"BAD!");
    bytes.extend_from_slice(&0x1110u32.to_le_bytes());
    bytes.extend_from_slice(&4713u32.to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    write(&bad_tag, &bytes)?;
    assert!(matches!(
        TdmsPhysicalFormat::open_layout_reader(&bad_tag),
        Err(Error::LayoutLiteralMismatch { .. })
    ));

    write(&truncated, b"TDSm")?;
    assert!(matches!(
        TdmsPhysicalFormat::open_layout_reader(&truncated),
        Err(Error::LayoutTruncatedLeadIn { .. })
    ));

    for (next_offset, raw_offset) in [(4, 8), (u64::MAX, 0), (0, u64::MAX)] {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"TDSm");
        bytes.extend_from_slice(&0x1110u32.to_le_bytes());
        bytes.extend_from_slice(&4713u32.to_le_bytes());
        bytes.extend_from_slice(&next_offset.to_le_bytes());
        bytes.extend_from_slice(&raw_offset.to_le_bytes());
        bytes.extend_from_slice(&[0; 8]);
        write(&bad_bounds, &bytes)?;
        let opened = catch_unwind(|| TdmsPhysicalFormat::open_layout_reader(&bad_bounds));
        assert!(opened.is_ok(), "hostile layout offset caused a panic");
        assert!(matches!(
            opened.expect("checked above"),
            Err(Error::LayoutInvalidSegmentBounds { .. })
                | Err(Error::ResourceArithmeticOverflow { .. })
        ));
    }

    cleanup(&bad_tag);
    cleanup(&truncated);
    cleanup(&bad_bounds);
    Ok(())
}

#[test]
fn custom_layout_rejects_corrupt_declared_file_header_and_footer() -> varlit::Result<()> {
    let bad_header = temp_path("custom_bad_file_header");
    let good_footer = temp_path("custom_good_footer");
    let bad_footer = temp_path("custom_bad_footer");
    cleanup(&bad_header);
    cleanup(&good_footer);
    cleanup(&bad_footer);

    let mut header_bytes = Vec::new();
    header_bytes.extend_from_slice(b"BADC");
    header_bytes.extend_from_slice(&42u16.to_le_bytes());
    write(&bad_header, &header_bytes)?;
    assert!(matches!(
        HeaderCallerPhysicalFormat::open_layout_reader(&bad_header),
        Err(Error::LayoutLiteralMismatch { .. })
    ));

    {
        let mut writer = FramedPhysicalFormat::create_layout_writer(&good_footer)?;
        writer.write_data_segment(FramedPhysicalFormatDataSegmentLayoutWrite {
            fields: FramedPhysicalFormatDataSegmentLayoutFields { kind: 7 },
            footer_fields: FramedPhysicalFormatDataSegmentLayoutFooterFields,
            metadata: b"abc",
            raw: b"data",
        })?;
        writer.flush()?;
    }

    let mut bytes = read(&good_footer)?;
    let footer_offset = FramedPhysicalFormat::open_layout_reader(&good_footer)?
        .segment(0)?
        .expect("segment 0")
        .footer_offset as usize;
    bytes[footer_offset..footer_offset + 4].copy_from_slice(b"BAD!");
    write(&bad_footer, &bytes)?;
    assert!(matches!(
        FramedPhysicalFormat::open_layout_reader(&bad_footer),
        Err(Error::LayoutLiteralMismatch { .. })
    ));

    cleanup(&bad_header);
    cleanup(&good_footer);
    cleanup(&bad_footer);
    Ok(())
}
