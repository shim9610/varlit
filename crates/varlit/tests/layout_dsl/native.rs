// The varlit native presets: effective layout plans and the native file header
// and record layout codecs.

// Included by `layout_dsl.rs`, whose module it shares.

#[test]
fn explicit_varlit_native_preset_preserves_native_bytes() -> varlit::Result<()> {
    let default_path = temp_path("layout_native_default");
    let explicit_path = temp_path("layout_native_explicit");
    cleanup(&default_path);
    cleanup(&explicit_path);

    {
        let mut file = NativeDefaultFormat::create(&default_path)?;
        file.push(&NativePoint { x: 1, y: 2 })?;
        file.flush()?;
    }
    {
        let mut file = NativeExplicitFormat::create(&explicit_path)?;
        file.push(&NativePoint { x: 1, y: 2 })?;
        file.flush()?;
    }

    assert_eq!(
        NativeDefaultFormat::spec().schema_hash(),
        NativeExplicitFormat::spec().schema_hash()
    );
    assert_eq!(read(&default_path)?, read(&explicit_path)?);

    let default_bytes = read(&default_path)?;
    assert_eq!(&default_bytes[0..4], b"NATV");
    assert_eq!(&default_bytes[4..10], b"VARVE1");
    assert_eq!(u16_at(&default_bytes, 10), 1);
    assert_eq!(default_bytes[12], 1);
    assert_eq!(default_bytes[13], DEFAULT_ANCHOR_FLAGS);
    assert_eq!(
        u64_at(&default_bytes, 14),
        NativeDefaultFormat::spec().schema_hash()
    );

    let inspected = NativeDefaultFormat::inspect_layout_file(&default_path)?;
    assert_eq!(inspected.plan.preset, LayoutPreset::VarlitNative);
    assert_eq!(inspected.file_header_len, 22);
    assert_eq!(inspected.segments.len(), 1);
    assert_eq!(
        inspected.segments[0].field("block_id"),
        Some(&LayoutValue::U32(NativePoint::ID))
    );
    assert_eq!(
        inspected.segments[0].field("payload_len"),
        Some(&LayoutValue::U64(8))
    );
    assert_eq!(inspected.segments[0].raw_len, 8);

    cleanup(&default_path);
    cleanup(&explicit_path);
    Ok(())
}

#[test]
fn varlit_native_preset_exposes_effective_layout_plan() {
    let plan = NativeDefaultFormat::spec().effective_layout();
    assert_eq!(plan.parts.len(), 2);

    let LayoutPlanPartKind::FileHeader(header) = &plan.parts[0].kind else {
        panic!("expected native file header");
    };
    assert_eq!(header.name, "VarlitFileHeader");
    assert_eq!(header.fields[0].name, "magic");
    assert_eq!(
        header.fields[0].ty,
        LayoutPlanFieldType::Bytes {
            len: LayoutPlanLen::Fixed(4)
        }
    );
    assert_eq!(
        header.fields[1].source,
        LayoutPlanFieldSource::LiteralBytes(b"VARVE1".to_vec())
    );

    let LayoutPlanPartKind::Segment(segment) = &plan.parts[1].kind else {
        panic!("expected native record segment");
    };
    assert_eq!(segment.name, "VarlitRecord");
    assert_eq!(segment.repeat, SegmentRepeat::UntilEof);
    assert_eq!(segment.lead_in.name, "VarlitRecordHeader");
    assert!(segment.footer.is_none());
    assert_eq!(segment.raw_region.name, "Payload");
    assert!(
        segment
            .lead_in
            .fields
            .iter()
            .any(|field| field.name == "payload_len"
                && matches!(field.source, LayoutPlanFieldSource::Finalize(_)))
    );
}

#[test]
fn varlit3_native_preset_exposes_footer_layout_plan() {
    let plan = NativeFooterFormat::spec().effective_layout();
    let LayoutPlanPartKind::FileHeader(header) = &plan.parts[0].kind else {
        panic!("expected native file header");
    };
    assert_eq!(
        header.fields[1].source,
        LayoutPlanFieldSource::LiteralBytes(b"VARVE3".to_vec())
    );
    assert!(
        header
            .fields
            .iter()
            .any(|field| field.name == "extension_len")
    );

    let LayoutPlanPartKind::Segment(segment) = &plan.parts[1].kind else {
        panic!("expected native record segment");
    };
    let footer = segment.footer.as_ref().expect("VARVE3 footer plan");
    assert_eq!(footer.name, "VarlitRecordFooter");
    assert_eq!(
        footer.fields[0].source,
        LayoutPlanFieldSource::LiteralBytes(b"VRF1".to_vec())
    );
    assert!(
        footer
            .fields
            .iter()
            .any(|field| field.name == "prev_same_block_offset")
    );
}

#[test]
fn native_file_header_layout_codec_preserves_varlit3_extension_len_zero() -> varlit::Result<()> {
    let path = temp_path("native_file_header_codec_v3");
    cleanup(&path);

    {
        let mut file = NativeFooterFormat::create(&path)?;
        file.push(&NativePoint { x: 5, y: 6 })?;
        file.flush()?;
    }

    let bytes = read(&path)?;
    assert_eq!(&bytes[0..5], b"NATV3");
    assert_eq!(&bytes[5..11], b"VARVE3");
    assert_eq!(u16_at(&bytes, 11), 1);
    assert_eq!(bytes[13], 1);
    assert_eq!(bytes[14], DEFAULT_ANCHOR_FLAGS);
    assert_eq!(u64_at(&bytes, 15), NativeFooterFormat::spec().schema_hash());
    assert_eq!(u32_at(&bytes, 23), 0);

    let inspected = NativeFooterFormat::inspect_layout_file(&path)?;
    assert_eq!(inspected.file_header_len, 27);
    assert_eq!(inspected.segments[0].segment_start, 27);

    cleanup(&path);
    Ok(())
}

#[test]
fn native_record_layout_codec_preserves_header_and_footer_bytes() -> varlit::Result<()> {
    let path = temp_path("native_layout_codec_v3");
    cleanup(&path);

    {
        let mut file = NativeFooterFormat::create(&path)?;
        file.push(&NativePoint { x: 9, y: 10 })?;
        file.flush()?;
    }

    let bytes = read(&path)?;
    let inspected = NativeFooterFormat::inspect_layout_file(&path)?;
    assert_eq!(inspected.segments.len(), 1);
    let segment = &inspected.segments[0];
    let offset = segment.segment_start as usize;

    assert_eq!(u32_at(&bytes, offset), NativePoint::ID);
    assert_eq!(u16_at(&bytes, offset + 4), 1);
    assert_eq!(u16_at(&bytes, offset + 6), 0);
    assert_eq!(u64_at(&bytes, offset + 8), 0);
    assert_eq!(u64_at(&bytes, offset + 16), 8);
    assert_eq!(u32_at(&bytes, offset + 24), 0);
    assert_eq!(u32_at(&bytes, offset + 28), 0);
    assert_eq!(segment.raw_offset, segment.segment_start + 32);
    assert_eq!(segment.raw_len, 8);

    let footer = segment.footer_offset as usize;
    assert_eq!(&bytes[footer..footer + 4], b"VRF1");
    assert_eq!(u16_at(&bytes, footer + 4), 1);
    assert_eq!(u16_at(&bytes, footer + 6), 0);
    assert_eq!(u64_at(&bytes, footer + 8), 0);
    assert_eq!(u64_at(&bytes, footer + 16), 0);
    assert_eq!(u32_at(&bytes, footer + 24), 0);
    assert_eq!(u32_at(&bytes, footer + 28), 0);

    cleanup(&path);
    Ok(())
}

#[test]
fn native_record_layout_codec_preserves_block_offset_chain_footer() -> varlit::Result<()> {
    let path = temp_path("native_layout_codec_chain");
    cleanup(&path);

    {
        let mut file = NativeChainFormat::create(&path)?;
        file.push(&NativePoint { x: 1, y: 2 })?;
        file.push(&NativePoint { x: 3, y: 4 })?;
        file.flush()?;
    }

    let bytes = read(&path)?;
    let inspected = NativeChainFormat::inspect_layout_file(&path)?;
    assert_eq!(inspected.segments.len(), 2);
    let first = &inspected.segments[0];
    let second = &inspected.segments[1];
    assert_eq!(
        first.footer_field("prev_same_block_offset"),
        Some(&LayoutValue::U64(0))
    );
    assert_eq!(
        second.footer_field("prev_same_block_offset"),
        Some(&LayoutValue::U64(first.segment_start))
    );

    let first_footer = first.footer_offset as usize;
    let second_footer = second.footer_offset as usize;
    assert_eq!(u16_at(&bytes, first_footer + 6), 0);
    assert_eq!(u64_at(&bytes, first_footer + 8), 0);
    assert_eq!(u16_at(&bytes, second_footer + 6), 1);
    assert_eq!(u64_at(&bytes, second_footer + 8), first.segment_start);

    cleanup(&path);
    Ok(())
}

#[test]
fn native_record_layout_codec_rejects_invalid_footer_fields() -> varlit::Result<()> {
    let path = temp_path("native_layout_codec_footer_invalid_base");
    let bad_flags = temp_path("native_layout_codec_footer_bad_flags");
    let bad_reserved = temp_path("native_layout_codec_footer_bad_reserved");
    cleanup(&path);
    cleanup(&bad_flags);
    cleanup(&bad_reserved);

    {
        let mut file = NativeFooterFormat::create(&path)?;
        file.push(&NativePoint { x: 9, y: 10 })?;
        file.flush()?;
    }

    let bytes = read(&path)?;
    let inspected = NativeFooterFormat::inspect_layout_file(&path)?;
    let footer = inspected.segments[0].footer_offset as usize;

    let mut corrupted = bytes.clone();
    corrupted[footer + 6..footer + 8].copy_from_slice(&0x8000u16.to_le_bytes());
    write(&bad_flags, &corrupted)?;
    assert!(matches!(
        NativeFooterFormat::open_readonly(&bad_flags),
        Err(Error::InvalidRecordFooter { .. })
    ));

    let mut corrupted = bytes;
    corrupted[footer + 28..footer + 32].copy_from_slice(&1u32.to_le_bytes());
    write(&bad_reserved, &corrupted)?;
    assert!(matches!(
        NativeFooterFormat::open_readonly(&bad_reserved),
        Err(Error::InvalidRecordFooter { .. })
    ));

    cleanup(&path);
    cleanup(&bad_flags);
    cleanup(&bad_reserved);
    Ok(())
}
