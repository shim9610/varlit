// Declared custom layouts: file headers, segment footers, streamed regions,
// typed layout APIs, header variants and value conversions.

// Included by `layout_dsl.rs`, whose module it shares.

#[test]
fn custom_layout_writes_file_header_and_segment_footer() -> varlit::Result<()> {
    let path = temp_path("framed_physical_layout");
    cleanup(&path);

    let fields = [LayoutFieldValue::new("kind", LayoutValue::U32(7))];
    let raw = b"data";

    {
        let mut writer = FramedPhysicalFormat::create_layout_writer(&path)?;
        let info =
            writer.write_segment(SegmentWrite::new("DataSegment", &fields, &[], b"abc", raw))?;
        assert_eq!(info.segment_start, 6);
        assert_eq!(info.lead_in_len, 24);
        assert_eq!(info.metadata_offset, 30);
        assert_eq!(info.raw_offset, 33);
        assert_eq!(info.footer_offset, 37);
        assert_eq!(info.footer_len, 12);
        assert_eq!(info.segment_end, 49);
        assert_eq!(info.field("kind"), Some(&LayoutValue::U32(7)));
        assert_eq!(
            info.footer_field("segment_len"),
            Some(&LayoutValue::U64(43))
        );
        writer.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..4], b"VRV!");
    assert_eq!(u16_at(&bytes, 4), 1);
    assert_eq!(&bytes[6..10], b"SEGM");
    assert_eq!(u32_at(&bytes, 10), 7);
    assert_eq!(i64_at(&bytes, 14), 19);
    assert_eq!(i64_at(&bytes, 22), 3);
    assert_eq!(&bytes[30..33], b"abc");
    assert_eq!(&bytes[33..37], raw);
    assert_eq!(&bytes[37..41], b"END!");
    assert_eq!(u64_at(&bytes, 41), 43);

    let reader = FramedPhysicalFormat::open_layout_reader(&path)?;
    assert_eq!(reader.file_header_len(), 6);
    assert_eq!(reader.segment_count(), 1);
    assert_eq!(
        reader.segment(0)?.expect("segment 0").field("kind"),
        Some(&LayoutValue::U32(7))
    );
    assert_eq!(
        reader
            .segment(0)?
            .expect("segment 0")
            .footer_field("segment_len"),
        Some(&LayoutValue::U64(43))
    );
    assert_eq!(read_bytes(|o| reader.read_metadata_into(0, o))?, b"abc");
    assert_eq!(
        read_bytes(|o| reader.read_metadata_range_into(0, 1, 2, o))?,
        b"bc"
    );
    assert!(matches!(
        read_bytes(|o| reader.read_metadata_range_into(0, 2, 2, o)),
        Err(Error::LayoutInvalidSegmentBounds { .. })
    ));
    assert_eq!(read_bytes(|o| reader.read_raw_into(0, o))?, raw);
    assert_eq!(
        read_bytes(|o| reader.read_raw_range_into(0, 1, 2, o))?,
        b"at"
    );

    let inspected = FramedPhysicalFormat::inspect_layout_file(&path)?;
    assert_eq!(inspected.plan.preset, LayoutPreset::None);
    assert_eq!(inspected.file_header_len, 6);
    let mut from_reader = Vec::new();
    reader.segments_into(&mut from_reader)?;
    assert_eq!(inspected.segments, from_reader);

    cleanup(&path);
    Ok(())
}

#[test]
fn custom_layout_streams_metadata_and_raw_without_prebuffering() -> varlit::Result<()> {
    let path = temp_path("framed_physical_streamed_layout");
    cleanup(&path);

    {
        let mut writer = FramedPhysicalFormat::create_layout_writer(&path)?;
        let info = writer.write_data_segment_streamed(
            FramedPhysicalFormatDataSegmentLayoutFields { kind: 11 },
            FramedPhysicalFormatDataSegmentLayoutFooterFields,
            |out| {
                out.write_all(b"meta-")?;
                out.write_all(b"stream")?;
                Ok(())
            },
            |out| {
                for chunk in [b"raw-" as &[u8], b"stream"] {
                    out.write_all(chunk)?;
                }
                Ok(())
            },
        )?;
        assert_eq!(info.kind()?, 11);
        assert_eq!(info.next_segment_offset()?, 33);
        assert_eq!(info.raw_data_offset()?, 11);
        assert_eq!(info.footer_segment_len()?, 57);
        writer.flush()?;
    }

    let reader = FramedPhysicalFormat::open_layout_reader(&path)?;
    assert_eq!(
        read_bytes(|o| reader.read_data_segment_metadata_into(0, o))?,
        b"meta-stream"
    );
    assert_eq!(
        read_bytes(|o| reader.read_data_segment_raw_into(0, o))?,
        b"raw-stream"
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn custom_layout_report_preserves_complete_prefix_before_truncated_tail() -> varlit::Result<()> {
    let path = temp_path("tdms_physical_report_truncated_tail");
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
            b"complete",
            &f64_bytes(&[1.0]),
        ))?;
        writer.write_segment(SegmentWrite::new(
            "TdmsSegment",
            &fields,
            &[],
            b"tail",
            &f64_bytes(&[2.0, 3.0]),
        ))?;
        writer.flush()?;
    }

    let original_len = read(&path)?.len() as u64;
    OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(original_len - 4)?;

    assert!(matches!(
        TdmsPhysicalFormat::open_layout_reader(&path),
        Err(Error::LayoutInvalidSegmentBounds { .. })
    ));

    let report = TdmsPhysicalFormat::inspect_layout_file_report(&path)?;
    assert!(!report.is_complete());
    assert_eq!(report.segments.len(), 1);
    assert_eq!(
        report.segments[0].field("version"),
        Some(&LayoutValue::U32(4713))
    );
    let tail = report.tail.expect("truncated tail report");
    assert_eq!(tail.offset, report.segments[0].segment_end);
    assert_eq!(tail.file_len, original_len - 4);
    assert_eq!(tail.kind, LayoutTailKind::InvalidSegmentBounds);

    cleanup(&path);
    Ok(())
}

#[test]
fn bmp_style_layout_uses_u32_finalized_offsets() -> varlit::Result<()> {
    let path = temp_path("bmp_style_physical_layout");
    cleanup(&path);

    let pixels = vec![0, 0, 255, 255, 255, 255, 0, 0, 0, 255, 0, 255, 0, 0, 0, 0];

    {
        let mut writer = BmpPhysicalFormat::create_layout_writer(&path)?;
        let info = writer.write_bitmap_image(BmpPhysicalFormatBitmapImageLayoutWrite {
            fields: BmpPhysicalFormatBitmapImageLayoutFields {
                width: 2,
                height: 2,
            },
            footer_fields: BmpPhysicalFormatBitmapImageLayoutFooterFields,
            metadata: b"",
            raw: &pixels,
        })?;
        assert_eq!(info.file_size()?, 70);
        assert_eq!(info.pixel_data_offset()?, 54);
        assert_eq!(info.image_size()?, 16);
        writer.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..2], b"BM");
    assert_eq!(u32_at(&bytes, 2), 70);
    assert_eq!(u32_at(&bytes, 10), 54);
    assert_eq!(u32_at(&bytes, 34), 16);
    assert_eq!(&bytes[54..], pixels.as_slice());

    let reader = BmpPhysicalFormat::open_layout_reader(&path)?;
    let image = reader.bitmap_image(0)?.expect("bitmap image segment");
    assert_eq!(image.signature()?, b"BM");
    assert_eq!(image.file_size()?, 70);
    assert_eq!(image.pixel_data_offset()?, 54);
    assert_eq!(image.width()?, 2);
    assert_eq!(image.height()?, 2);
    assert_eq!(image.image_size()?, 16);
    assert_eq!(
        read_bytes(|o| reader.read_bitmap_image_metadata_into(0, o))?,
        b""
    );
    assert_eq!(
        read_bytes(|o| reader.read_bitmap_image_raw_into(0, o))?,
        pixels
    );
    assert_eq!(
        read_bytes(|o| reader.read_bitmap_image_raw_range_into(0, 8, 3, o))?,
        vec![0, 255, 0]
    );
    assert!(matches!(
        read_bytes(|o| reader.read_bitmap_image_raw_range_into(0, 15, 2, o)),
        Err(Error::LayoutInvalidSegmentBounds { .. })
    ));

    cleanup(&path);
    Ok(())
}

#[test]
fn typed_layout_api_writes_and_reads_tdms_style_segments() -> varlit::Result<()> {
    let path = temp_path("tdms_typed_physical_layout");
    cleanup(&path);

    let metadata = b"typed-objects";
    let raw = f64_bytes(&[2.5, 3.5]);

    {
        let mut writer = TdmsPhysicalFormat::create_layout_writer(&path)?;
        let info = writer.write_tdms_segment(TdmsPhysicalFormatTdmsSegmentLayoutWrite {
            fields: TdmsPhysicalFormatTdmsSegmentLayoutFields {
                toc_mask: 0x1120,
                version: 4713,
            },
            footer_fields: TdmsPhysicalFormatTdmsSegmentLayoutFooterFields,
            metadata,
            raw: &raw,
        })?;
        assert_eq!(info.tag()?, b"TDSm");
        assert_eq!(info.toc_mask()?, 0x1120);
        assert_eq!(info.version()?, 4713);
        assert_eq!(
            info.next_segment_offset()?,
            (metadata.len() + raw.len()) as u64
        );
        assert_eq!(info.raw_data_offset()?, metadata.len() as u64);
        writer.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..4], b"TDSm");
    assert_eq!(u32_at(&bytes, 4), 0x1120);
    assert_eq!(u64_at(&bytes, 12), (metadata.len() + raw.len()) as u64);

    let reader = TdmsPhysicalFormat::open_layout_reader(&path)?;
    let segments = reader.tdms_segments()?;
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].toc_mask()?, 0x1120);
    assert_eq!(segments[0].raw_data_offset()?, metadata.len() as u64);
    assert_eq!(reader.tdms_segment(0)?.unwrap().version()?, 4713);
    assert_eq!(
        read_bytes(|o| reader.read_tdms_segment_metadata_into(0, o))?,
        metadata
    );
    assert_eq!(
        read_bytes(|o| reader.read_tdms_segment_metadata_range_into(0, 6, 7, o))?,
        b"objects"
    );
    assert_eq!(
        read_bytes(|o| reader.read_tdms_segment_raw_into(0, o))?,
        raw
    );
    assert_eq!(
        f64_values(&read_bytes(
            |o| reader.read_tdms_segment_raw_range_into(0, 8, 8, o)
        )?),
        vec![3.5]
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn typed_layout_api_handles_caller_file_header_fields() -> varlit::Result<()> {
    let path = temp_path("typed_header_physical_layout");
    cleanup(&path);

    {
        let mut writer = HeaderCallerPhysicalFormat::create_layout_writer_with_typed_header(
            &path,
            HeaderCallerPhysicalFormatCallerHeaderLayoutFields { kind: 42 },
        )?;
        let info = writer.write_header_data_segment(
            HeaderCallerPhysicalFormatHeaderDataSegmentLayoutWrite {
                fields: HeaderCallerPhysicalFormatHeaderDataSegmentLayoutFields { kind: 7 },
                footer_fields: HeaderCallerPhysicalFormatHeaderDataSegmentLayoutFooterFields,
                metadata: b"m",
                raw: b"raw",
            },
        )?;
        assert_eq!(info.kind()?, 7);
        writer.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..4], b"HDCT");
    assert_eq!(u16_at(&bytes, 4), 42);
    assert_eq!(&bytes[6..10], b"DATA");
    assert_eq!(u32_at(&bytes, 10), 7);

    let reader = HeaderCallerPhysicalFormat::open_layout_reader(&path)?;
    assert_eq!(reader.file_header_len(), 6);
    assert_eq!(reader.file_header_fields().len(), 2);
    assert_eq!(
        reader.file_header_field("kind"),
        Some(&LayoutValue::U16(42))
    );
    let header = reader.file_header();
    assert_eq!(header.signature()?, b"HDCT".to_vec());
    assert_eq!(header.kind()?, 42);
    assert_eq!(header.fields().len(), 2);
    let segment = reader.header_data_segment(0)?.unwrap();
    assert_eq!(segment.kind()?, 7);
    assert_eq!(
        read_bytes(|o| reader.read_header_data_segment_metadata_into(0, o))?,
        b"m"
    );
    assert_eq!(
        read_bytes(|o| reader.read_header_data_segment_raw_into(0, o))?,
        b"raw"
    );

    let inspected = HeaderCallerPhysicalFormat::inspect_layout_file(&path)?;
    assert_eq!(inspected.file_header_len, 6);
    assert_eq!(inspected.file_header_fields.len(), 2);
    assert_eq!(
        inspected.file_header_fields[1],
        LayoutFieldValue::new("kind", LayoutValue::U16(42))
    );

    cleanup(&path);
    Ok(())
}

/// The header-taking create variants write the same header the base create
/// does, refuse a create-time limit the header alone exceeds, and refuse a
/// caller value that does not fit the declared field width.
#[test]
fn layout_create_with_header_variants_write_the_header_and_check_it() -> varlit::Result<()> {
    let header = [LayoutFieldValue::new("kind", LayoutValue::U16(42))];
    let spec = HeaderCallerPhysicalFormat::spec();
    let unbounded = spec.with_read_limits(varlit::ReadLimits::trusted_unbounded());
    let roomy = varlit::ReadLimits::missing().with_max_scan_bytes(1024);
    // The header is 6 bytes, so a 5-byte scan ceiling refuses the create.
    let header_too_long = varlit::ReadLimits::missing().with_max_scan_bytes(5);

    let path = temp_path("header_create_variants");
    type Create = fn(
        varlit::FormatSpec,
        &PathBuf,
        &[LayoutFieldValue],
        varlit::ReadLimits,
    ) -> varlit::Result<varlit::LayoutWriter>;
    let creates: [(&str, Create); 6] = [
        (
            "spec.create_layout_writer_with_header_and_limits",
            |s, p, f, l| s.create_layout_writer_with_header_and_limits(p, f, l),
        ),
        (
            "spec.create_layout_writer_with_header_and_resource_limits",
            |s, p, f, l| s.create_layout_writer_with_header_and_resource_limits(p, f, l),
        ),
        ("LayoutWriter::create_with_header", |s, p, f, _| {
            varlit::LayoutWriter::create_with_header(s, p, f)
        }),
        (
            "LayoutWriter::create_with_header_and_limits",
            |s, p, f, l| varlit::LayoutWriter::create_with_header_and_limits(s, p, f, l),
        ),
        (
            "LayoutWriter::create_with_header_and_resource_limits",
            |s, p, f, l| varlit::LayoutWriter::create_with_header_and_resource_limits(s, p, f, l),
        ),
        (
            "LayoutWriter::create_with_header_trusted_unbounded",
            |s, p, f, _| {
                varlit::LayoutWriter::create_with_header_trusted_unbounded(
                    s.with_read_limits(varlit::ReadLimits::trusted_unbounded()),
                    p,
                    f,
                )
            },
        ),
    ];
    for (name, create) in creates {
        cleanup(&path);
        let mut writer = create(spec, &path, &header, roomy)?;
        writer.flush()?;
        drop(writer);
        let bytes = read(&path)?;
        assert_eq!(&bytes[0..4], b"HDCT", "{name}");
        assert_eq!(u16_at(&bytes, 4), 42, "{name}");
        let reader = varlit::LayoutReader::open(spec, &path)?;
        assert_eq!(
            reader.file_header_field("kind"),
            Some(&LayoutValue::U16(42)),
            "{name}"
        );
    }

    cleanup(&path);
    assert!(matches!(
        spec.create_layout_writer_with_header_and_limits(&path, &header, header_too_long),
        Err(Error::LimitExceeded {
            resource: "scan bytes",
            actual: 6,
            limit: 5
        })
    ));
    assert!(matches!(
        varlit::LayoutWriter::create_with_header_and_limits(spec, &path, &header, header_too_long),
        Err(Error::LimitExceeded { .. })
    ));
    // A replacing limit loosens a spec that would refuse.
    let tight = spec.with_read_limits(header_too_long);
    drop(tight.create_layout_writer_with_header_and_resource_limits(&path, &header, roomy)?);
    drop(
        varlit::LayoutWriter::create_with_header_and_resource_limits(tight, &path, &header, roomy)?,
    );
    // Only the trusted route takes an unbounded spec.
    assert!(matches!(
        unbounded.create_layout_writer_with_header(&path, &header),
        Err(Error::TrustedUnboundedRequiresExplicitApi { .. })
    ));
    drop(unbounded.create_layout_writer_with_header_trusted_unbounded(&path, &header)?);
    assert_eq!(u16_at(&read(&path)?, 4), 42);

    // `kind` is a u16: a wider value is accepted only while it fits.
    cleanup(&path);
    drop(spec.create_layout_writer_with_header(
        &path,
        &[LayoutFieldValue::new("kind", LayoutValue::U64(65_535))],
    )?);
    assert_eq!(u16_at(&read(&path)?, 4), 65_535);
    cleanup(&path);
    assert!(matches!(
        spec.create_layout_writer_with_header(
            &path,
            &[LayoutFieldValue::new("kind", LayoutValue::U64(65_536))],
        ),
        Err(Error::LayoutFieldTypeMismatch("kind"))
    ));
    cleanup(&path);
    Ok(())
}

/// The `LayoutValue` accessors widen losslessly and refuse anything that
/// would not fit, or that is not a number at all.
#[test]
fn layout_value_conversions_widen_and_refuse_out_of_range() -> varlit::Result<()> {
    let mismatch = |result: varlit::Result<u64>| {
        assert!(
            matches!(result, Err(Error::LayoutFieldTypeMismatch("f"))),
            "{result:?}"
        );
    };

    // to_u8: every source that fits, every source that does not.
    assert_eq!(LayoutValue::U8(7).to_u8("f")?, 7);
    assert_eq!(LayoutValue::U16(255).to_u8("f")?, 255);
    assert_eq!(LayoutValue::U32(1).to_u8("f")?, 1);
    assert_eq!(LayoutValue::U64(2).to_u8("f")?, 2);
    assert_eq!(LayoutValue::I64(3).to_u8("f")?, 3);
    mismatch(LayoutValue::U16(256).to_u8("f").map(u64::from));
    mismatch(LayoutValue::U32(256).to_u8("f").map(u64::from));
    mismatch(LayoutValue::U64(256).to_u8("f").map(u64::from));
    mismatch(LayoutValue::I64(-1).to_u8("f").map(u64::from));
    mismatch(LayoutValue::Bytes(vec![1]).to_u8("f").map(u64::from));

    // to_u16
    assert_eq!(LayoutValue::U8(7).to_u16("f")?, 7);
    assert_eq!(LayoutValue::U32(65_535).to_u16("f")?, 65_535);
    mismatch(LayoutValue::U32(65_536).to_u16("f").map(u64::from));
    mismatch(LayoutValue::U64(65_536).to_u16("f").map(u64::from));
    mismatch(LayoutValue::I64(-1).to_u16("f").map(u64::from));

    // to_u32
    assert_eq!(LayoutValue::U16(9).to_u32("f")?, 9);
    assert_eq!(LayoutValue::I64(10).to_u32("f")?, 10);
    mismatch(
        LayoutValue::U64(u64::from(u32::MAX) + 1)
            .to_u32("f")
            .map(u64::from),
    );
    mismatch(LayoutValue::I64(-1).to_u32("f").map(u64::from));

    // to_u64
    assert_eq!(LayoutValue::U32(u32::MAX).to_u64("f")?, u64::from(u32::MAX));
    assert_eq!(LayoutValue::I64(i64::MAX).to_u64("f")?, i64::MAX as u64);
    mismatch(LayoutValue::I64(-1).to_u64("f"));
    mismatch(LayoutValue::Bytes(Vec::new()).to_u64("f"));

    // to_i64
    assert_eq!(LayoutValue::U8(1).to_i64("f")?, 1);
    assert_eq!(LayoutValue::U16(2).to_i64("f")?, 2);
    assert_eq!(LayoutValue::U32(3).to_i64("f")?, 3);
    assert_eq!(LayoutValue::U64(i64::MAX as u64).to_i64("f")?, i64::MAX);
    assert!(matches!(
        LayoutValue::U64(i64::MAX as u64 + 1).to_i64("f"),
        Err(Error::LayoutFieldTypeMismatch("f"))
    ));

    // to_bytes only accepts bytes.
    assert_eq!(LayoutValue::Bytes(vec![1, 2]).to_bytes("f")?, vec![1, 2]);
    assert!(matches!(
        LayoutValue::U8(1).to_bytes("f"),
        Err(Error::LayoutFieldTypeMismatch("f"))
    ));
    Ok(())
}

#[test]
fn custom_layout_declaration_defaults_to_byte_zero_physical_layout() -> varlit::Result<()> {
    let path = temp_path("implicit_physical_layout");
    cleanup(&path);

    assert_eq!(
        ImplicitPhysicalFormat::spec().layout().preset,
        LayoutPreset::None
    );
    {
        let mut writer = ImplicitPhysicalFormat::create_layout_writer(&path)?;
        writer.write_implicit_segment(ImplicitPhysicalFormatImplicitSegmentLayoutWrite {
            fields: ImplicitPhysicalFormatImplicitSegmentLayoutFields { kind: 9 },
            footer_fields: ImplicitPhysicalFormatImplicitSegmentLayoutFooterFields,
            metadata: b"",
            raw: b"abc",
        })?;
        writer.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..4], b"IMPL");
    assert_eq!(u32_at(&bytes, 4), 9);
    assert_eq!(&bytes[24..27], b"abc");
    assert_eq!(
        ImplicitPhysicalFormat::open_layout_reader(&path)?.segment_count(),
        1
    );

    cleanup(&path);
    Ok(())
}
