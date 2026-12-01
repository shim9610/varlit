// Reading a segment, finalized and anchored values, and numeric encoding of
// layout values.

// Included by `layout.rs`, whose module it shares.

fn read_layout_segment_at(
    spec: FormatSpec,
    cursor: &mut SnapshotCursor,
    descriptor: SegmentDescriptor,
    segment_start: u64,
    file_len: u64,
) -> std::result::Result<LayoutSegmentInfo, LayoutSegmentReadError> {
    let lead_in_len = descriptor_lead_in_len(descriptor)?;
    let footer_len = descriptor_footer_len(descriptor)?;
    spec.read_limits
        .check(ReadLimitKey::MaterializedBytes, lead_in_len)?;
    spec.read_limits
        .check(ReadLimitKey::MaterializedBytes, footer_len)?;
    let after_lead_in = check_layout_scan_extent(spec, segment_start, lead_in_len)?;
    let lead_in_bytes = cursor.read_vec_at(
        segment_start,
        lead_in_len,
        lead_in_len,
        "layout lead-in fields",
    )?;
    let mut position = segment_start;
    let mut relative = 0usize;
    let mut finalized = Vec::new();
    finalized
        .try_reserve_exact(descriptor.lead_in.fields.len())
        .map_err(|_| Error::AllocationFailed {
            resource: "layout finalized fields",
            requested: u64::try_from(descriptor.lead_in.fields.len()).unwrap_or(u64::MAX),
        })?;
    let mut fields = Vec::new();
    fields
        .try_reserve_exact(descriptor.lead_in.fields.len())
        .map_err(|_| Error::AllocationFailed {
            resource: "layout field index",
            requested: layout_fields_resident_bytes(descriptor.lead_in.fields).unwrap_or(u64::MAX),
        })?;
    for field in descriptor.lead_in.fields {
        let value_offset = position;
        let value = read_layout_value_from_slice(&lead_in_bytes, relative, *field, spec.endian)?;
        let stored_value = value.try_clone()?;
        match field.source {
            LayoutFieldSource::LiteralBytes(expected) => match value {
                LayoutValue::Bytes(actual) if actual == expected => {}
                _ => {
                    return Err(Error::LayoutLiteralMismatch {
                        field: field.name,
                        offset: value_offset,
                    }
                    .into());
                }
            },
            LayoutFieldSource::LiteralU64(expected) => {
                if !numeric_u64_matches(&value, expected) {
                    return Err(Error::LayoutLiteralMismatch {
                        field: field.name,
                        offset: value_offset,
                    }
                    .into());
                }
            }
            LayoutFieldSource::LiteralI64(expected) => {
                if !matches!(value, LayoutValue::I64(actual) if actual == expected) {
                    return Err(Error::LayoutLiteralMismatch {
                        field: field.name,
                        offset: value_offset,
                    }
                    .into());
                }
            }
            LayoutFieldSource::Caller => {}
            LayoutFieldSource::Finalize(finalize) => finalized.push((*field, finalize, value)),
        }
        fields.push(LayoutFieldValue {
            name: field.name,
            value: stored_value,
        });
        position =
            position
                .checked_add(field.ty.byte_len())
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "layout field offset",
                })?;
        relative = relative
            .checked_add(usize::try_from(field.ty.byte_len()).map_err(|_| {
                Error::LengthOverflow {
                    value: field.ty.byte_len(),
                }
            })?)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "layout field offset",
            })?;
    }

    let metadata_offset = after_lead_in;
    let raw_offset = finalized_target_absolute(
        &finalized,
        LayoutAnchor::RawRegionStart,
        segment_start,
        after_lead_in,
        None,
    )?;
    let segment_end = finalized_target_absolute(
        &finalized,
        LayoutAnchor::SegmentEnd,
        segment_start,
        after_lead_in,
        Some(raw_offset),
    )?;
    let footer_offset =
        segment_end
            .checked_sub(footer_len)
            .ok_or(Error::LayoutInvalidSegmentBounds {
                offset: segment_start,
            })?;
    if raw_offset < metadata_offset || footer_offset < raw_offset || segment_end < footer_offset {
        return Err(Error::LayoutInvalidSegmentBounds {
            offset: segment_start,
        }
        .into());
    }
    let metadata_len = raw_offset - metadata_offset;
    let raw_len = footer_offset - raw_offset;
    let anchors = Anchors {
        segment_start,
        after_lead_in,
        metadata_start: metadata_offset,
        raw_region_start: raw_offset,
        segment_end,
        footer_start: footer_offset,
        footer_end: segment_end,
    };
    for (field, finalize, value) in finalized {
        let expected = anchor_value(finalize.target, anchors)?
            .checked_sub(anchor_value(finalize.relative_to, anchors)?)
            .ok_or(Error::LayoutInvalidSegmentBounds {
                offset: segment_start,
            })?;
        if !layout_value_matches_offset(value, expected) {
            return Err(Error::LayoutLiteralMismatch {
                field: field.name,
                offset: segment_start,
            }
            .into());
        }
    }
    check_layout_scan_extent(spec, 0, segment_end)?;
    if segment_end > file_len {
        return Err(LayoutSegmentReadError::recoverable(
            Error::LayoutInvalidSegmentBounds {
                offset: segment_start,
            },
        ));
    }
    let footer_fields = if let Some(footer) = descriptor.footer {
        read_footer_layout_fields(cursor, footer.fields, footer_offset, spec.endian, anchors)?
    } else {
        Vec::new()
    };
    Ok(LayoutSegmentInfo {
        name: descriptor.name,
        fields,
        footer_fields,
        segment_start,
        lead_in_len,
        metadata_offset,
        metadata_len,
        raw_offset,
        raw_len,
        footer_offset,
        footer_len,
        segment_end,
    })
}

fn read_footer_layout_fields(
    cursor: &mut SnapshotCursor,
    descriptors: &[LayoutFieldDescriptor],
    footer_offset: u64,
    endian: Endian,
    anchors: Anchors,
) -> Result<Vec<LayoutFieldValue>> {
    let footer_len = descriptor_fields_len(descriptors)?;
    let bytes = cursor.read_vec_at(
        footer_offset,
        footer_len,
        footer_len,
        "layout footer fields",
    )?;
    let mut position = footer_offset;
    let mut relative = 0usize;
    let mut fields = Vec::new();
    fields
        .try_reserve_exact(descriptors.len())
        .map_err(|_| Error::AllocationFailed {
            resource: "layout field index",
            requested: layout_fields_resident_bytes(descriptors).unwrap_or(u64::MAX),
        })?;
    for field in descriptors {
        let value = read_layout_value_from_slice(&bytes, relative, *field, endian)?;
        let stored_value = value.try_clone()?;
        match field.source {
            LayoutFieldSource::LiteralBytes(expected) => match value {
                LayoutValue::Bytes(actual) if actual == expected => {}
                _ => {
                    return Err(Error::LayoutLiteralMismatch {
                        field: field.name,
                        offset: position,
                    });
                }
            },
            LayoutFieldSource::LiteralU64(expected) => {
                if !numeric_u64_matches(&value, expected) {
                    return Err(Error::LayoutLiteralMismatch {
                        field: field.name,
                        offset: position,
                    });
                }
            }
            LayoutFieldSource::LiteralI64(expected) => {
                if !matches!(value, LayoutValue::I64(actual) if actual == expected) {
                    return Err(Error::LayoutLiteralMismatch {
                        field: field.name,
                        offset: position,
                    });
                }
            }
            LayoutFieldSource::Caller => {}
            LayoutFieldSource::Finalize(_) => {
                let expected = finalized_value(*field, anchors)?;
                if !layout_value_matches_offset_value(value, expected) {
                    return Err(Error::LayoutLiteralMismatch {
                        field: field.name,
                        offset: position,
                    });
                }
            }
        }
        fields.push(LayoutFieldValue {
            name: field.name,
            value: stored_value,
        });
        position =
            position
                .checked_add(field.ty.byte_len())
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "layout footer field offset",
                })?;
        relative = relative
            .checked_add(usize::try_from(field.ty.byte_len()).map_err(|_| {
                Error::LengthOverflow {
                    value: field.ty.byte_len(),
                }
            })?)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "layout footer field offset",
            })?;
    }
    Ok(fields)
}

fn finalized_target_absolute(
    values: &[(LayoutFieldDescriptor, LayoutFinalize, LayoutValue)],
    target: LayoutAnchor,
    segment_start: u64,
    after_lead_in: u64,
    raw_region_start: Option<u64>,
) -> Result<u64> {
    for (_, finalize, value) in values {
        if finalize.target != target {
            continue;
        }
        let Some(relative) = known_scan_anchor_value(
            finalize.relative_to,
            segment_start,
            after_lead_in,
            raw_region_start,
        ) else {
            continue;
        };
        let absolute = i128::from(relative)
            .checked_add(layout_value_to_i128(value)?)
            .ok_or(Error::LayoutInvalidSegmentBounds {
                offset: segment_start,
            })?;
        if absolute < 0 || absolute > i128::from(u64::MAX) {
            return Err(Error::LayoutInvalidSegmentBounds {
                offset: segment_start,
            });
        }
        return u64::try_from(absolute).map_err(|_| Error::LayoutInvalidSegmentBounds {
            offset: segment_start,
        });
    }
    Err(Error::LayoutInvalidSegmentBounds {
        offset: segment_start,
    })
}

fn known_scan_anchor_value(
    anchor: LayoutAnchor,
    segment_start: u64,
    after_lead_in: u64,
    raw_region_start: Option<u64>,
) -> Option<u64> {
    match anchor {
        LayoutAnchor::SegmentStart => Some(segment_start),
        LayoutAnchor::AfterLeadIn | LayoutAnchor::MetadataStart => Some(after_lead_in),
        LayoutAnchor::RawRegionStart => raw_region_start,
        LayoutAnchor::SegmentEnd | LayoutAnchor::FooterStart | LayoutAnchor::FooterEnd => None,
    }
}

fn layout_value_to_i128(value: &LayoutValue) -> Result<i128> {
    match value {
        LayoutValue::U8(value) => Ok(i128::from(*value)),
        LayoutValue::U16(value) => Ok(i128::from(*value)),
        LayoutValue::U32(value) => Ok(i128::from(*value)),
        LayoutValue::U64(value) => Ok(i128::from(*value)),
        LayoutValue::I64(value) => Ok(i128::from(*value)),
        LayoutValue::Bytes(_) => Err(Error::LayoutInvalidSegmentBounds { offset: 0 }),
    }
}

fn numeric_u64_matches(value: &LayoutValue, expected: u64) -> bool {
    match value {
        LayoutValue::U8(actual) => u64::from(*actual) == expected,
        LayoutValue::U16(actual) => u64::from(*actual) == expected,
        LayoutValue::U32(actual) => u64::from(*actual) == expected,
        LayoutValue::U64(actual) => *actual == expected,
        LayoutValue::I64(actual) => u64::try_from(*actual) == Ok(expected),
        LayoutValue::Bytes(_) => false,
    }
}

fn normalize_layout_value(
    field: LayoutFieldDescriptor,
    value: &LayoutValue,
) -> Result<LayoutValue> {
    Ok(match (field.ty, value) {
        (LayoutFieldType::Bytes { len }, LayoutValue::Bytes(bytes))
            if len == bytes.len() as u64 =>
        {
            LayoutValue::Bytes(bytes.try_clone()?)
        }
        (LayoutFieldType::U8, LayoutValue::U8(value)) => LayoutValue::U8(*value),
        (LayoutFieldType::U8, LayoutValue::U64(value)) => LayoutValue::U8(
            u8::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?,
        ),
        (LayoutFieldType::U16, LayoutValue::U8(value)) => LayoutValue::U16(u16::from(*value)),
        (LayoutFieldType::U16, LayoutValue::U16(value)) => LayoutValue::U16(*value),
        (LayoutFieldType::U16, LayoutValue::U64(value)) => LayoutValue::U16(
            u16::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?,
        ),
        (LayoutFieldType::U32, LayoutValue::U8(value)) => LayoutValue::U32(u32::from(*value)),
        (LayoutFieldType::U32, LayoutValue::U16(value)) => LayoutValue::U32(u32::from(*value)),
        (LayoutFieldType::U32, LayoutValue::U32(value)) => LayoutValue::U32(*value),
        (LayoutFieldType::U32, LayoutValue::U64(value)) => LayoutValue::U32(
            u32::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?,
        ),
        (LayoutFieldType::U64, LayoutValue::U8(value)) => LayoutValue::U64(u64::from(*value)),
        (LayoutFieldType::U64, LayoutValue::U16(value)) => LayoutValue::U64(u64::from(*value)),
        (LayoutFieldType::U64, LayoutValue::U32(value)) => LayoutValue::U64(u64::from(*value)),
        (LayoutFieldType::U64, LayoutValue::U64(value)) => LayoutValue::U64(*value),
        (LayoutFieldType::I64, LayoutValue::U8(value)) => LayoutValue::I64(i64::from(*value)),
        (LayoutFieldType::I64, LayoutValue::U16(value)) => LayoutValue::I64(i64::from(*value)),
        (LayoutFieldType::I64, LayoutValue::U32(value)) => LayoutValue::I64(i64::from(*value)),
        (LayoutFieldType::I64, LayoutValue::U64(value)) => LayoutValue::I64(
            i64::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?,
        ),
        (LayoutFieldType::I64, LayoutValue::I64(value)) => LayoutValue::I64(*value),
        _ => return Err(Error::LayoutFieldTypeMismatch(field.name)),
    })
}

fn layout_value_matches_offset(value: LayoutValue, expected: u64) -> bool {
    match value {
        LayoutValue::U64(actual) => actual == expected,
        LayoutValue::I64(actual) => u64::try_from(actual) == Ok(expected),
        _ => numeric_u64_matches(&value, expected),
    }
}

fn layout_value_matches_offset_value(value: LayoutValue, expected: LayoutValue) -> bool {
    match expected {
        LayoutValue::U64(expected) => layout_value_matches_offset(value, expected),
        LayoutValue::I64(expected) => match value {
            LayoutValue::I64(actual) => actual == expected,
            LayoutValue::U64(actual) => i64::try_from(actual) == Ok(expected),
            LayoutValue::U32(actual) => i64::from(actual) == expected,
            LayoutValue::U16(actual) => i64::from(actual) == expected,
            LayoutValue::U8(actual) => i64::from(actual) == expected,
            LayoutValue::Bytes(_) => false,
        },
        _ => value == expected,
    }
}

fn finalized_value(field: LayoutFieldDescriptor, anchors: Anchors) -> Result<LayoutValue> {
    let LayoutFieldSource::Finalize(finalize) = field.source else {
        return Err(Error::InvalidFormatSpec("layout field is not finalized"));
    };
    let target = anchor_value(finalize.target, anchors)?;
    let relative = anchor_value(finalize.relative_to, anchors)?;
    let value = target
        .checked_sub(relative)
        .ok_or(Error::LayoutInvalidSegmentBounds {
            offset: anchors.segment_start,
        })?;
    match field.ty {
        LayoutFieldType::U8 => Ok(LayoutValue::U8(u8::try_from(value).map_err(|_| {
            Error::LayoutInvalidSegmentBounds {
                offset: anchors.segment_start,
            }
        })?)),
        LayoutFieldType::U16 => Ok(LayoutValue::U16(u16::try_from(value).map_err(|_| {
            Error::LayoutInvalidSegmentBounds {
                offset: anchors.segment_start,
            }
        })?)),
        LayoutFieldType::U32 => Ok(LayoutValue::U32(u32::try_from(value).map_err(|_| {
            Error::LayoutInvalidSegmentBounds {
                offset: anchors.segment_start,
            }
        })?)),
        LayoutFieldType::U64 => Ok(LayoutValue::U64(value)),
        LayoutFieldType::I64 => Ok(LayoutValue::I64(i64::try_from(value).map_err(|_| {
            Error::LayoutInvalidSegmentBounds {
                offset: anchors.segment_start,
            }
        })?)),
        _ => Err(Error::LayoutFieldTypeMismatch(field.name)),
    }
}

fn anchor_value(anchor: LayoutAnchor, anchors: Anchors) -> Result<u64> {
    Ok(match anchor {
        LayoutAnchor::SegmentStart => anchors.segment_start,
        LayoutAnchor::AfterLeadIn => anchors.after_lead_in,
        LayoutAnchor::MetadataStart => anchors.metadata_start,
        LayoutAnchor::RawRegionStart => anchors.raw_region_start,
        LayoutAnchor::SegmentEnd => anchors.segment_end,
        LayoutAnchor::FooterStart => anchors.footer_start,
        LayoutAnchor::FooterEnd => anchors.footer_end,
    })
}

fn write_layout_value<W: Write>(
    writer: &mut W,
    field: LayoutFieldDescriptor,
    value: &LayoutValue,
    format_endian: Endian,
) -> Result<()> {
    match (&field.ty, value) {
        (LayoutFieldType::Bytes { len }, LayoutValue::Bytes(bytes))
            if *len == bytes.len() as u64 =>
        {
            writer.write_all(bytes)?;
            Ok(())
        }
        (LayoutFieldType::U8, LayoutValue::U8(value)) => {
            writer.write_all(&[*value])?;
            Ok(())
        }
        _ => write_numeric(writer, field, value, format_endian),
    }
}

fn write_numeric<W: Write>(
    writer: &mut W,
    field: LayoutFieldDescriptor,
    value: &LayoutValue,
    format_endian: Endian,
) -> Result<()> {
    let endian = field.endian.unwrap_or(format_endian);
    match (field.ty, value) {
        (LayoutFieldType::U8, LayoutValue::U64(value)) => {
            let value =
                u8::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?;
            writer.write_all(&[value])?;
            Ok(())
        }
        (LayoutFieldType::U16, LayoutValue::U16(value)) => write_u16(writer, *value, endian),
        (LayoutFieldType::U16, LayoutValue::U64(value)) => {
            let value =
                u16::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?;
            write_u16(writer, value, endian)
        }
        (LayoutFieldType::U32, LayoutValue::U32(value)) => write_u32(writer, *value, endian),
        (LayoutFieldType::U32, LayoutValue::U64(value)) => {
            let value =
                u32::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?;
            write_u32(writer, value, endian)
        }
        (LayoutFieldType::U64, LayoutValue::U64(value)) => write_u64(writer, *value, endian),
        (LayoutFieldType::I64, LayoutValue::I64(value)) => write_i64(writer, *value, endian),
        (LayoutFieldType::U16, LayoutValue::U8(value)) => {
            write_u16(writer, u16::from(*value), endian)
        }
        (LayoutFieldType::U32, LayoutValue::U8(value)) => {
            write_u32(writer, u32::from(*value), endian)
        }
        (LayoutFieldType::U32, LayoutValue::U16(value)) => {
            write_u32(writer, u32::from(*value), endian)
        }
        (LayoutFieldType::U64, LayoutValue::U8(value)) => {
            write_u64(writer, u64::from(*value), endian)
        }
        (LayoutFieldType::U64, LayoutValue::U16(value)) => {
            write_u64(writer, u64::from(*value), endian)
        }
        (LayoutFieldType::U64, LayoutValue::U32(value)) => {
            write_u64(writer, u64::from(*value), endian)
        }
        (LayoutFieldType::I64, LayoutValue::U8(value)) => {
            write_i64(writer, i64::from(*value), endian)
        }
        (LayoutFieldType::I64, LayoutValue::U16(value)) => {
            write_i64(writer, i64::from(*value), endian)
        }
        (LayoutFieldType::I64, LayoutValue::U32(value)) => {
            write_i64(writer, i64::from(*value), endian)
        }
        (LayoutFieldType::I64, LayoutValue::U64(value)) => {
            let value =
                i64::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?;
            write_i64(writer, value, endian)
        }
        _ => Err(Error::LayoutFieldTypeMismatch(field.name)),
    }
}

fn read_layout_value_from_slice(
    bytes: &[u8],
    offset: usize,
    field: LayoutFieldDescriptor,
    format_endian: Endian,
) -> Result<LayoutValue> {
    let endian = field.endian.unwrap_or(format_endian);
    let field_len = usize::try_from(field.ty.byte_len()).map_err(|_| Error::LengthOverflow {
        value: field.ty.byte_len(),
    })?;
    let end = offset
        .checked_add(field_len)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "layout field range",
        })?;
    let field_bytes = bytes.get(offset..end).ok_or(Error::UnexpectedEof)?;
    Ok(match field.ty {
        LayoutFieldType::Bytes { len } => {
            let mut value = Vec::new();
            value
                .try_reserve_exact(field_len)
                .map_err(|_| Error::AllocationFailed {
                    resource: "layout field bytes",
                    requested: len,
                })?;
            value.extend_from_slice(field_bytes);
            LayoutValue::Bytes(value)
        }
        LayoutFieldType::U8 => LayoutValue::U8(field_bytes[0]),
        LayoutFieldType::U16 => {
            let bytes = field_bytes.try_into().map_err(|_| Error::UnexpectedEof)?;
            LayoutValue::U16(match endian {
                Endian::Little => u16::from_le_bytes(bytes),
                Endian::Big => u16::from_be_bytes(bytes),
            })
        }
        LayoutFieldType::U32 => {
            let bytes = field_bytes.try_into().map_err(|_| Error::UnexpectedEof)?;
            LayoutValue::U32(match endian {
                Endian::Little => u32::from_le_bytes(bytes),
                Endian::Big => u32::from_be_bytes(bytes),
            })
        }
        LayoutFieldType::U64 => {
            let bytes = field_bytes.try_into().map_err(|_| Error::UnexpectedEof)?;
            LayoutValue::U64(match endian {
                Endian::Little => u64::from_le_bytes(bytes),
                Endian::Big => u64::from_be_bytes(bytes),
            })
        }
        LayoutFieldType::I64 => {
            let bytes = field_bytes.try_into().map_err(|_| Error::UnexpectedEof)?;
            LayoutValue::I64(match endian {
                Endian::Little => i64::from_le_bytes(bytes),
                Endian::Big => i64::from_be_bytes(bytes),
            })
        }
    })
}

fn write_zeroes(file: &mut File, len: u64) -> Result<()> {
    let zeroes = [0; 64];
    let mut written = 0u64;
    while written < len {
        let chunk_len = usize::try_from((len - written).min(zeroes.len() as u64))
            .map_err(|_| Error::LengthOverflow { value: len })?;
        file.write_all(&zeroes[..chunk_len])?;
        written = written
            .checked_add(u64::try_from(chunk_len).unwrap_or(u64::MAX))
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "layout zero-fill length",
            })?;
    }
    Ok(())
}

fn write_u16<W: Write>(writer: &mut W, value: u16, endian: Endian) -> Result<()> {
    let bytes = match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    };
    writer.write_all(&bytes)?;
    Ok(())
}

fn write_u32<W: Write>(writer: &mut W, value: u32, endian: Endian) -> Result<()> {
    let bytes = match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    };
    writer.write_all(&bytes)?;
    Ok(())
}

fn write_u64<W: Write>(writer: &mut W, value: u64, endian: Endian) -> Result<()> {
    let bytes = match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    };
    writer.write_all(&bytes)?;
    Ok(())
}

fn write_i64<W: Write>(writer: &mut W, value: i64, endian: Endian) -> Result<()> {
    let bytes = match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    };
    writer.write_all(&bytes)?;
    Ok(())
}
