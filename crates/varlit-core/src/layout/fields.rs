// Spec checks, segment descriptors and static, patchable and footer field
// writing and reading.

// Included by `layout.rs`, whose module it shares.

fn checked_subrange(
    base: u64,
    total_len: u64,
    offset: u64,
    len: u64,
    error_offset: u64,
) -> Result<u64> {
    let end = offset
        .checked_add(len)
        .ok_or(Error::LayoutInvalidSegmentBounds {
            offset: error_offset,
        })?;
    if end > total_len {
        return Err(Error::LayoutInvalidSegmentBounds {
            offset: error_offset,
        });
    }
    base.checked_add(offset)
        .ok_or(Error::LayoutInvalidSegmentBounds {
            offset: error_offset,
        })
}

fn ordinary_layout_spec(spec: FormatSpec) -> FormatSpec {
    spec.ordinary_read()
}

/// The limits a custom-layout format must declare before it may be opened.
///
/// `FileLen` is not among them, as at
/// `crate::file::ensure_native_write_limits`: it bounds no allocation, so an
/// undeclared one is no limit and no error. A declared one is enforced at
/// every open and before every segment a writer appends.
fn ensure_layout_open_limits(spec: FormatSpec) -> Result<()> {
    for key in [
        ReadLimitKey::ScanBytes,
        ReadLimitKey::Segments,
        ReadLimitKey::IndexBytes,
    ] {
        spec.read_limits.require(key)?;
    }
    Ok(())
}

fn ensure_layout_writer_create_limits(spec: FormatSpec) -> Result<()> {
    ensure_layout_open_limits(spec)?;
    spec.read_limits.require(ReadLimitKey::RecordPayloadLen)?;
    Ok(())
}

fn ensure_layout_writer_open_limits(spec: FormatSpec) -> Result<()> {
    ensure_layout_open_limits(spec)?;
    spec.read_limits.require(ReadLimitKey::RecordPayloadLen)?;
    Ok(())
}

fn ensure_custom_layout_spec(spec: FormatSpec) -> Result<()> {
    // `none` and `custom` both declare a layout that owns byte zero; they
    // are validated alike and differ in the schema hash alone.
    if spec.layout.preset == LayoutPreset::VarlitNative {
        return Err(Error::InvalidFormatSpec(
            "layout reader/writer requires preset: none or preset: custom",
        ));
    }
    if spec.layout.first_segment().is_none() {
        return Err(Error::InvalidFormatSpec(
            "layout reader/writer requires a segment descriptor",
        ));
    }
    Ok(())
}

fn inspect_native_layout_file<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<LayoutFileInfo> {
    let path = path.as_ref();
    // The declared form of the log, or, for `LogStorage::Auto`, the form
    // the file was written in. The segments are the append log's records;
    // a region keeps its records inside chunks, which this does not lay
    // out.
    let spec = spec.resolve_log_storage_for_open(path);
    if matches!(spec.log_storage(), crate::LogStorage::Region) {
        return Err(Error::InvalidFormatSpec(
            "layout inspection lays out the append log: a file whose log is a log region is not supported",
        ));
    }
    let mut header_file =
        crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), path)?;
    let file_header_len = crate::file::read_file_header(spec, &mut header_file)?;
    let file_header_fields = read_native_file_header_fields(path, spec, file_header_len)?;
    let file = crate::file::VarlitFile::open_readonly(spec, path)?;
    // `index_entries_into`, not `index_entries`: the infallible form swallows a
    // refused `IndexBytes` charge and yields an empty snapshot, which this
    // would report as a file with no segments rather than as a refusal.
    let mut entries = Vec::new();
    file.index_entries_into(&mut entries)?;
    let segments = entries
        .iter()
        .map(native_record_to_layout_segment)
        .collect::<Result<Vec<_>>>()?;
    Ok(LayoutFileInfo {
        plan: spec.effective_layout(),
        file_header_len,
        file_header_fields,
        segments,
    })
}

fn read_native_file_header_fields(
    path: &Path,
    spec: FormatSpec,
    file_header_len: u64,
) -> Result<Vec<LayoutFieldValue>> {
    let mut file =
        crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), path)?;
    let header_len = usize::try_from(file_header_len).map_err(|_| Error::LengthOverflow {
        value: file_header_len,
    })?;
    let mut bytes = vec![0; header_len];
    file.read_exact(&mut bytes)?;
    let mut position = 0usize;
    let mut fields = Vec::new();

    let magic_len = spec.magic.len();
    fields.push(LayoutFieldValue {
        name: "magic",
        value: LayoutValue::Bytes(take_bytes(&bytes, &mut position, magic_len)?.to_vec()),
    });
    fields.push(LayoutFieldValue {
        name: "container_marker",
        value: LayoutValue::Bytes(take_bytes(&bytes, &mut position, 6)?.to_vec()),
    });
    fields.push(LayoutFieldValue {
        name: "format_version",
        value: LayoutValue::U16(read_u16_from_header(&bytes, &mut position)?),
    });
    fields.push(LayoutFieldValue {
        name: "endian",
        value: LayoutValue::U8(*take_bytes(&bytes, &mut position, 1)?.first().ok_or(
            Error::LayoutTruncatedHeader {
                offset: position as u64,
            },
        )?),
    });
    fields.push(LayoutFieldValue {
        name: "flags",
        value: LayoutValue::U8(*take_bytes(&bytes, &mut position, 1)?.first().ok_or(
            Error::LayoutTruncatedHeader {
                offset: position as u64,
            },
        )?),
    });
    fields.push(LayoutFieldValue {
        name: "schema_hash",
        value: LayoutValue::U64(read_u64_from_header(&bytes, &mut position)?),
    });

    if position < bytes.len() {
        let extension_len = read_u32_from_header(&bytes, &mut position)?;
        fields.push(LayoutFieldValue {
            name: "extension_len",
            value: LayoutValue::U32(extension_len),
        });
        if extension_len > 0 {
            let extension_len =
                usize::try_from(extension_len).map_err(|_| Error::LengthOverflow {
                    value: u64::from(extension_len),
                })?;
            fields.push(LayoutFieldValue {
                name: "extensions",
                value: LayoutValue::Bytes(
                    take_bytes(&bytes, &mut position, extension_len)?.to_vec(),
                ),
            });
        }
    }

    Ok(fields)
}

fn take_bytes<'a>(bytes: &'a [u8], position: &mut usize, len: usize) -> Result<&'a [u8]> {
    let end = position
        .checked_add(len)
        .ok_or(Error::LayoutTruncatedHeader {
            offset: *position as u64,
        })?;
    if end > bytes.len() {
        return Err(Error::LayoutTruncatedHeader {
            offset: *position as u64,
        });
    }
    let value = &bytes[*position..end];
    *position = end;
    Ok(value)
}

fn read_u16_from_header(bytes: &[u8], position: &mut usize) -> Result<u16> {
    let mut value = [0; 2];
    value.copy_from_slice(take_bytes(bytes, position, 2)?);
    Ok(u16::from_le_bytes(value))
}

fn read_u32_from_header(bytes: &[u8], position: &mut usize) -> Result<u32> {
    let mut value = [0; 4];
    value.copy_from_slice(take_bytes(bytes, position, 4)?);
    Ok(u32::from_le_bytes(value))
}

fn read_u64_from_header(bytes: &[u8], position: &mut usize) -> Result<u64> {
    let mut value = [0; 8];
    value.copy_from_slice(take_bytes(bytes, position, 8)?);
    Ok(u64::from_le_bytes(value))
}

fn native_record_to_layout_segment(
    entry: &crate::file::RecordIndexEntry,
) -> Result<LayoutSegmentInfo> {
    let segment_end = entry.checked_physical_end()?;
    let footer_offset = entry.footer_offset.unwrap_or(segment_end);
    let footer_len = if entry.footer_offset.is_some() {
        crate::file::RECORD_FOOTER_LEN
    } else {
        0
    };
    let mut footer_fields = Vec::new();
    if entry.footer_offset.is_some() {
        footer_fields.push(LayoutFieldValue {
            name: "prev_same_block_offset",
            value: LayoutValue::U64(entry.prev_same_block_offset.unwrap_or(0)),
        });
        footer_fields.push(LayoutFieldValue {
            name: "prev_same_key_offset",
            value: LayoutValue::U64(entry.prev_same_key_offset.unwrap_or(0)),
        });
    }
    Ok(LayoutSegmentInfo {
        name: "VarlitRecord",
        fields: vec![
            LayoutFieldValue {
                name: "block_id",
                value: LayoutValue::U32(entry.block_id),
            },
            LayoutFieldValue {
                name: "block_version",
                value: LayoutValue::U16(entry.block_version),
            },
            LayoutFieldValue {
                name: "flags",
                value: LayoutValue::U16(entry.flags),
            },
            LayoutFieldValue {
                name: "sequence",
                value: LayoutValue::U64(entry.sequence),
            },
            LayoutFieldValue {
                name: "payload_len",
                value: LayoutValue::U64(entry.payload_len),
            },
            LayoutFieldValue {
                name: "checksum",
                value: LayoutValue::U32(entry.checksum),
            },
            LayoutFieldValue {
                name: "uncompressed_len_hint",
                value: LayoutValue::U32(entry.uncompressed_len_hint),
            },
        ],
        footer_fields,
        segment_start: entry.record_offset,
        lead_in_len: crate::file::RECORD_HEADER_LEN,
        metadata_offset: entry.payload_offset,
        metadata_len: 0,
        raw_offset: entry.payload_offset,
        raw_len: entry.payload_len,
        footer_offset,
        footer_len,
        segment_end,
    })
}

fn segment_descriptor(spec: FormatSpec, name: &str) -> Result<SegmentDescriptor> {
    spec.layout
        .parts
        .iter()
        .find_map(|part| match part.kind {
            LayoutPartKind::Segment(segment) if segment.name == name => Some(segment),
            _ => None,
        })
        .ok_or_else(|| Error::LayoutSegmentMissing(name.to_string()))
}

fn segment_descriptors(spec: FormatSpec) -> Result<Vec<SegmentDescriptor>> {
    let segments: Vec<_> = spec
        .layout
        .parts
        .iter()
        .filter_map(|part| match part.kind {
            LayoutPartKind::Segment(segment) => Some(segment),
            _ => None,
        })
        .collect();
    if segments.is_empty() {
        return Err(Error::InvalidFormatSpec("missing layout segment"));
    }
    Ok(segments)
}

fn initial_segment_counts(spec: FormatSpec) -> Result<Vec<SegmentCount>> {
    Ok(segment_descriptors(spec)?
        .into_iter()
        .map(|segment| SegmentCount {
            name: segment.name,
            count: 0,
        })
        .collect())
}

fn descriptor_lead_in_len(segment: SegmentDescriptor) -> Result<u64> {
    descriptor_fields_len(segment.lead_in.fields)
}

fn descriptor_footer_len(segment: SegmentDescriptor) -> Result<u64> {
    segment
        .footer
        .map(|footer| descriptor_fields_len(footer.fields))
        .unwrap_or(Ok(0))
}

fn descriptor_fields_len(fields: &[LayoutFieldDescriptor]) -> Result<u64> {
    fields.iter().try_fold(0u64, |acc, field| {
        acc.checked_add(field.ty.byte_len())
            .ok_or(Error::InvalidFormatSpec("layout fields length overflow"))
    })
}

fn ensure_no_unexpected_fields_for(
    descriptors: &[LayoutFieldDescriptor],
    fields: &[LayoutFieldValue],
) -> Result<()> {
    for (index, field) in fields.iter().enumerate() {
        for other in &fields[(index + 1)..] {
            if field.name == other.name {
                return Err(Error::InvalidFormatSpec("duplicate layout caller field"));
            }
        }
        let expected = descriptors.iter().any(|descriptor| {
            descriptor.name == field.name && matches!(descriptor.source, LayoutFieldSource::Caller)
        });
        if !expected {
            return Err(Error::LayoutFieldUnexpected(field.name.to_string()));
        }
    }
    Ok(())
}

fn prevalidate_patchable_layout_fields(
    descriptors: &[LayoutFieldDescriptor],
    fields: &[LayoutFieldValue],
    endian: Endian,
) -> Result<()> {
    ensure_no_unexpected_fields_for(descriptors, fields)?;
    descriptor_fields_len(descriptors)?;
    let mut sink = io::sink();
    for field in descriptors {
        match field.source {
            LayoutFieldSource::LiteralBytes(bytes) => {
                if !matches!(field.ty, LayoutFieldType::Bytes { len } if len == bytes.len() as u64)
                {
                    return Err(Error::LayoutFieldTypeMismatch(field.name));
                }
            }
            LayoutFieldSource::LiteralU64(value) => {
                write_layout_value(&mut sink, *field, &LayoutValue::U64(value), endian)?;
            }
            LayoutFieldSource::LiteralI64(value) => {
                write_layout_value(&mut sink, *field, &LayoutValue::I64(value), endian)?;
            }
            LayoutFieldSource::Caller => {
                let value = caller_field_value(fields, field.name)?;
                write_layout_value(&mut sink, *field, value, endian)?;
            }
            LayoutFieldSource::Finalize(_) => {
                if matches!(field.ty, LayoutFieldType::Bytes { .. }) {
                    return Err(Error::LayoutFieldTypeMismatch(field.name));
                }
            }
        }
    }
    Ok(())
}

fn caller_field_value<'a>(
    fields: &'a [LayoutFieldValue],
    name: &'static str,
) -> Result<&'a LayoutValue> {
    fields
        .iter()
        .find(|field| field.name == name)
        .map(|field| &field.value)
        .ok_or(Error::LayoutFieldMissing(name))
}

fn write_static_layout_fields<W: Write>(
    file: &mut W,
    descriptors: &[LayoutFieldDescriptor],
    fields: &[LayoutFieldValue],
    endian: Endian,
) -> Result<()> {
    ensure_no_unexpected_fields_for(descriptors, fields)?;
    for field in descriptors {
        match field.source {
            LayoutFieldSource::LiteralBytes(bytes) => file.write_all(bytes)?,
            LayoutFieldSource::LiteralU64(value) => {
                write_numeric(file, *field, &LayoutValue::U64(value), endian)?;
            }
            LayoutFieldSource::LiteralI64(value) => {
                write_numeric(file, *field, &LayoutValue::I64(value), endian)?;
            }
            LayoutFieldSource::Caller => {
                let value = caller_field_value(fields, field.name)?;
                write_layout_value(file, *field, value, endian)?;
            }
            LayoutFieldSource::Finalize(_) => {
                return Err(Error::InvalidFormatSpec(
                    "layout file_header cannot contain finalized fields",
                ));
            }
        }
    }
    Ok(())
}

fn write_patchable_layout_fields(
    file: &mut File,
    descriptors: &[LayoutFieldDescriptor],
    fields: &[LayoutFieldValue],
    endian: Endian,
    patches: &mut Vec<Patch>,
) -> Result<()> {
    for field in descriptors {
        let offset = file.stream_position()?;
        match field.source {
            LayoutFieldSource::LiteralBytes(bytes) => file.write_all(bytes)?,
            LayoutFieldSource::LiteralU64(value) => {
                write_numeric(file, *field, &LayoutValue::U64(value), endian)?;
            }
            LayoutFieldSource::LiteralI64(value) => {
                write_numeric(file, *field, &LayoutValue::I64(value), endian)?;
            }
            LayoutFieldSource::Caller => {
                let value = caller_field_value(fields, field.name)?;
                write_layout_value(file, *field, value, endian)?;
            }
            LayoutFieldSource::Finalize(_) => {
                write_zeroes(file, field.ty.byte_len())?;
                patches.push(Patch {
                    offset,
                    field: *field,
                });
            }
        }
    }
    Ok(())
}

fn collect_written_layout_values(
    descriptors: &[LayoutFieldDescriptor],
    caller_fields: &[LayoutFieldValue],
    anchors: Anchors,
) -> Result<Vec<LayoutFieldValue>> {
    descriptors
        .iter()
        .map(|field| {
            let value = match field.source {
                LayoutFieldSource::LiteralBytes(bytes) => LayoutValue::Bytes(bytes.to_vec()),
                LayoutFieldSource::LiteralU64(value) => {
                    normalize_layout_value(*field, &LayoutValue::U64(value))?
                }
                LayoutFieldSource::LiteralI64(value) => {
                    normalize_layout_value(*field, &LayoutValue::I64(value))?
                }
                LayoutFieldSource::Caller => {
                    normalize_layout_value(*field, caller_field_value(caller_fields, field.name)?)?
                }
                LayoutFieldSource::Finalize(_) => finalized_value(*field, anchors)?,
            };
            Ok(LayoutFieldValue {
                name: field.name,
                value,
            })
        })
        .collect()
}

fn read_file_header(spec: FormatSpec, snapshot: &SnapshotFile) -> Result<LayoutFileHeaderRead> {
    let Some(header) = spec.layout.file_header() else {
        spec.read_limits.check(ReadLimitKey::ScanBytes, 0)?;
        spec.read_limits.check(ReadLimitKey::IndexBytes, 0)?;
        return Ok(LayoutFileHeaderRead {
            len: 0,
            fields: Vec::new(),
            index_bytes: 0,
        });
    };
    let header_len = file_header_len(header)?;
    let index_bytes = layout_fields_resident_bytes(header.fields)?;
    spec.read_limits
        .check(ReadLimitKey::ScanBytes, header_len)?;
    spec.read_limits
        .check(ReadLimitKey::IndexBytes, index_bytes)?;
    spec.read_limits
        .check(ReadLimitKey::MaterializedBytes, header_len)?;
    if snapshot.len() < header_len {
        return Err(Error::LayoutTruncatedHeader { offset: 0 });
    }
    let fields = read_static_layout_fields(snapshot, header.fields, 0, spec.endian)?;
    Ok(LayoutFileHeaderRead {
        len: header_len,
        fields,
        index_bytes,
    })
}

fn file_header_len(header: FileHeaderDescriptor) -> Result<u64> {
    descriptor_fields_len(header.fields)
}

fn read_static_layout_fields(
    snapshot: &SnapshotFile,
    descriptors: &[LayoutFieldDescriptor],
    start_offset: u64,
    endian: Endian,
) -> Result<Vec<LayoutFieldValue>> {
    let byte_len = descriptor_fields_len(descriptors)?;
    let bytes = snapshot.read_vec_at(
        start_offset,
        byte_len,
        byte_len,
        "layout file-header fields",
    )?;
    let mut position = start_offset;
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
                return Err(Error::InvalidFormatSpec(
                    "layout file_header cannot contain finalized fields",
                ));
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
    Ok(fields)
}
