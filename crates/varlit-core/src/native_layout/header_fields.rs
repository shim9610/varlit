// File header fields

// Included by `native_layout.rs`, whose module it shares.

fn visit_native_file_header_fields<F>(
    spec: FormatSpec,
    extension_len: u64,
    mut visit: F,
) -> Result<()>
where
    F: FnMut(NativeFileHeaderField) -> Result<()>,
{
    visit(NativeFileHeaderField::Magic)?;
    visit(NativeFileHeaderField::ContainerMarker)?;
    visit(NativeFileHeaderField::FormatVersion)?;
    visit(NativeFileHeaderField::Endian)?;
    visit(NativeFileHeaderField::Flags)?;
    visit(NativeFileHeaderField::SchemaHash)?;
    if native_file_header_has_extension_len(spec, extension_len) {
        visit(NativeFileHeaderField::ExtensionLen)?;
    }
    if extension_len > 0 {
        visit(NativeFileHeaderField::Extensions)?;
    }
    Ok(())
}

fn native_file_header_field(
    spec: FormatSpec,
    field: NativeFileHeaderField,
    extension_len: u64,
) -> NativeField {
    match field {
        NativeFileHeaderField::Magic => NativeField {
            name: "magic",
            ty: NativeFieldType::Bytes {
                len: u64::try_from(spec.magic.len())
                    .expect("native file-header magic length must fit u64"),
            },
            source: NativeFieldSource::Native("magic"),
        },
        NativeFileHeaderField::ContainerMarker => NativeField {
            name: "container_marker",
            ty: NativeFieldType::Bytes { len: 6 },
            source: NativeFieldSource::Native("container_marker"),
        },
        NativeFileHeaderField::FormatVersion => NativeField {
            name: "format_version",
            ty: NativeFieldType::U16,
            source: NativeFieldSource::Native("format_version"),
        },
        NativeFileHeaderField::Endian => NativeField {
            name: "endian",
            ty: NativeFieldType::U8,
            source: NativeFieldSource::Native("endian"),
        },
        NativeFileHeaderField::Flags => NativeField {
            name: "flags",
            ty: NativeFieldType::U8,
            source: NativeFieldSource::LiteralU64(0),
        },
        NativeFileHeaderField::SchemaHash => NativeField {
            name: "schema_hash",
            ty: NativeFieldType::U64,
            source: NativeFieldSource::Native("schema_hash"),
        },
        NativeFileHeaderField::ExtensionLen => NativeField {
            name: "extension_len",
            ty: NativeFieldType::U32,
            source: NativeFieldSource::Native("extension_len"),
        },
        NativeFileHeaderField::Extensions => NativeField {
            name: "extensions",
            ty: NativeFieldType::Bytes { len: extension_len },
            // The region held exactly one block until `header_tails`, and the
            // source name said so. It can now hold two, so the name has to
            // widen — but only for the specs that can carry the second one, so
            // every plan published before this is byte-identical.
            source: NativeFieldSource::Native(if spec.index_policy.header_tails {
                "file_header_extension_region"
            } else {
                "file_explicit_compression_header"
            }),
        },
    }
}

fn native_file_header_field_to_plan(
    spec: FormatSpec,
    field: NativeFileHeaderField,
    extension_len: u64,
) -> LayoutPlanField {
    let native_field = native_file_header_field(spec, field, extension_len);
    LayoutPlanField {
        name: native_field.name.to_string(),
        ty: match field {
            NativeFileHeaderField::Magic => LayoutPlanFieldType::Bytes {
                len: LayoutPlanLen::Fixed(
                    u64::try_from(spec.magic.len())
                        .expect("native file-header magic length must fit u64"),
                ),
            },
            _ => native_field_type_to_plan(native_field.ty),
        },
        source: match field {
            NativeFileHeaderField::Magic => {
                LayoutPlanFieldSource::LiteralBytes(spec.magic.to_vec())
            }
            NativeFileHeaderField::ContainerMarker => {
                LayoutPlanFieldSource::LiteralBytes(native_container_marker_for_plan(spec).to_vec())
            }
            NativeFileHeaderField::Flags => {
                LayoutPlanFieldSource::LiteralU64(u64::from(spec.effective_anchors().flags()))
            }
            _ => native_field_source_to_plan(native_field.source),
        },
        endian: Some(Endian::Little),
    }
}

fn native_file_header_write_value(
    spec: FormatSpec,
    field: NativeFileHeaderField,
    marker: &[u8; 6],
    extensions: &[u8],
) -> Result<LayoutValue> {
    Ok(match field {
        NativeFileHeaderField::Magic => LayoutValue::Bytes(spec.magic.to_vec()),
        NativeFileHeaderField::ContainerMarker => LayoutValue::Bytes(marker.to_vec()),
        NativeFileHeaderField::FormatVersion => LayoutValue::U16(spec.version),
        NativeFileHeaderField::Endian => LayoutValue::U8(spec.endian.to_byte()),
        NativeFileHeaderField::Flags => {
            LayoutValue::U8(spec.effective_anchors().validate()?.flags())
        }
        NativeFileHeaderField::SchemaHash => LayoutValue::U64(spec.schema_hash),
        NativeFileHeaderField::ExtensionLen => {
            let len =
                u32::try_from(extensions.len()).map_err(|_| Error::InvalidCompressionHeader)?;
            LayoutValue::U32(len)
        }
        NativeFileHeaderField::Extensions => LayoutValue::Bytes(extensions.to_vec()),
    })
}

/// The container a marker names, as its `VARVE` spelling, and whether it is
/// the unframed `VARVE` family (files of 0.13 and earlier, and formats with no
/// variable block in a positional slot) rather than the framed `VARVF` one.
fn native_marker_from_bytes(bytes: &[u8]) -> Result<([u8; 6], bool)> {
    let pairs = [
        (CONTAINER_MARKER_V1, CONTAINER_MARKER_FRAMED_V1),
        (CONTAINER_MARKER_V2, CONTAINER_MARKER_FRAMED_V2),
        (CONTAINER_MARKER_V3, CONTAINER_MARKER_FRAMED_V3),
    ];
    for (unframed, framed) in pairs {
        if bytes == unframed {
            return Ok((*unframed, true));
        }
        if bytes == framed {
            return Ok((*unframed, false));
        }
    }
    Err(Error::UnsupportedContainer)
}

fn native_container_marker_for_extensions(
    spec: FormatSpec,
    extension_len: u64,
) -> &'static [u8; 6] {
    let legacy = spec.legacy_positional();
    if spec.spec_needs_record_footer() {
        if legacy {
            CONTAINER_MARKER_V3
        } else {
            CONTAINER_MARKER_FRAMED_V3
        }
    } else if extension_len == 0 {
        if legacy {
            CONTAINER_MARKER_V1
        } else {
            CONTAINER_MARKER_FRAMED_V1
        }
    } else if legacy {
        CONTAINER_MARKER_V2
    } else {
        CONTAINER_MARKER_FRAMED_V2
    }
}

fn native_container_marker_for_plan(spec: FormatSpec) -> &'static [u8; 6] {
    native_container_marker_for_extensions(spec, native_file_header_plan_extension_len(spec))
}

/// The extension region length the plan publishes, which must be the length the
/// writer actually emits.
///
/// It is derived here rather than taken from `file_header_extensions` because
/// the plan is infallible and that function is not; every term must therefore
/// be a length the writer agrees with. `header_tails_region_len` is the writer's
/// own derivation, imported rather than restated — restating it is what made
/// the plan describe a header short by the whole `VBTT` region.
fn native_file_header_plan_extension_len(spec: FormatSpec) -> u64 {
    let compression = if native_uses_file_explicit_compression(spec) {
        FILE_EXPLICIT_COMPRESSION_HEADER_LEN
    } else {
        0
    };
    compression
        .saturating_add(crate::file::header_tails_region_len(spec))
        .saturating_add(crate::file::liveness_region_len(spec))
        .saturating_add(crate::format::header_slots_region_len(spec))
        .saturating_add(crate::published_end::region_len_for(spec))
}

fn native_file_header_has_extension_len(spec: FormatSpec, extension_len: u64) -> bool {
    spec.spec_needs_record_footer() || extension_len > 0
}

fn native_uses_file_explicit_compression(spec: FormatSpec) -> bool {
    matches!(
        spec.compression_policy,
        CompressionPolicy::VariableBlocks(compression)
            if compression.header_mode == CompressionHeaderMode::FileExplicit
    )
}

fn native_fields_to_plan(fields: &[NativeRecordFieldDef]) -> Vec<LayoutPlanField> {
    fields
        .iter()
        .map(|def| LayoutPlanField {
            name: def.field.name.to_string(),
            ty: native_field_type_to_plan(def.field.ty),
            source: native_field_source_to_plan(def.field.source),
            endian: Some(Endian::Little),
        })
        .collect()
}

fn native_field_type_to_plan(ty: NativeFieldType) -> LayoutPlanFieldType {
    match ty {
        NativeFieldType::Bytes { len } => LayoutPlanFieldType::Bytes {
            len: LayoutPlanLen::Fixed(len),
        },
        NativeFieldType::U8 => LayoutPlanFieldType::U8,
        NativeFieldType::U16 => LayoutPlanFieldType::U16,
        NativeFieldType::U32 => LayoutPlanFieldType::U32,
        NativeFieldType::U64 => LayoutPlanFieldType::U64,
    }
}

fn native_field_source_to_plan(source: NativeFieldSource) -> LayoutPlanFieldSource {
    match source {
        NativeFieldSource::LiteralBytes(bytes) => {
            LayoutPlanFieldSource::LiteralBytes(bytes.to_vec())
        }
        NativeFieldSource::LiteralU64(value) => LayoutPlanFieldSource::LiteralU64(value),
        NativeFieldSource::Caller => LayoutPlanFieldSource::Caller,
        NativeFieldSource::Native(name) => LayoutPlanFieldSource::Native(name),
        NativeFieldSource::Finalize(finalize) => LayoutPlanFieldSource::Finalize(finalize),
    }
}

fn write_native_value<W: Write>(
    writer: &mut W,
    field: NativeField,
    value: &LayoutValue,
) -> Result<()> {
    match (field.ty, value) {
        (NativeFieldType::Bytes { len }, LayoutValue::Bytes(bytes))
            if usize::try_from(len).ok() == Some(bytes.len()) =>
        {
            writer.write_all(bytes)?;
            Ok(())
        }
        (NativeFieldType::U8, LayoutValue::U8(value)) => {
            writer.write_all(&[*value])?;
            Ok(())
        }
        (NativeFieldType::U8, LayoutValue::U64(value)) => {
            let value =
                u8::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?;
            writer.write_all(&[value])?;
            Ok(())
        }
        (NativeFieldType::U16, LayoutValue::U16(value)) => {
            writer.write_all(&value.to_le_bytes())?;
            Ok(())
        }
        (NativeFieldType::U16, LayoutValue::U64(value)) => {
            let value =
                u16::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?;
            writer.write_all(&value.to_le_bytes())?;
            Ok(())
        }
        (NativeFieldType::U32, LayoutValue::U32(value)) => {
            writer.write_all(&value.to_le_bytes())?;
            Ok(())
        }
        (NativeFieldType::U32, LayoutValue::U64(value)) => {
            let value =
                u32::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field.name))?;
            writer.write_all(&value.to_le_bytes())?;
            Ok(())
        }
        (NativeFieldType::U64, LayoutValue::U64(value)) => {
            writer.write_all(&value.to_le_bytes())?;
            Ok(())
        }
        _ => Err(Error::LayoutFieldTypeMismatch(field.name)),
    }
}

/// Reads a byte field and hands it to `visit` without keeping it: a header's
/// byte fields are a few bytes long and are only compared, so they are read
/// onto the stack. `None` for a field that is not bytes.
fn with_native_bytes<R: Read, T>(
    reader: &mut R,
    field: NativeField,
    visit: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<Option<T>> {
    const INLINE: usize = 64;
    let NativeFieldType::Bytes { len } = field.ty else {
        // Consumed all the same, as the general read does.
        read_native_value(reader, field)?;
        return Ok(None);
    };
    let len = usize::try_from(len).map_err(|_| Error::LengthOverflow { value: len })?;
    if len > INLINE {
        return match read_native_value(reader, field)? {
            LayoutValue::Bytes(bytes) => visit(&bytes).map(Some),
            _ => Ok(None),
        };
    }
    let mut bytes = [0u8; INLINE];
    reader.read_exact(&mut bytes[..len])?;
    visit(&bytes[..len]).map(Some)
}

fn read_native_value<R: Read>(reader: &mut R, field: NativeField) -> Result<LayoutValue> {
    Ok(match field.ty {
        NativeFieldType::Bytes { len } => {
            let len = usize::try_from(len).map_err(|_| Error::LengthOverflow { value: len })?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(len)
                .map_err(|_| Error::AllocationFailed {
                    resource: "native layout byte field",
                    requested: u64::try_from(len).unwrap_or(u64::MAX),
                })?;
            bytes.resize(len, 0);
            reader.read_exact(&mut bytes)?;
            LayoutValue::Bytes(bytes)
        }
        NativeFieldType::U8 => {
            let mut bytes = [0; 1];
            reader.read_exact(&mut bytes)?;
            LayoutValue::U8(bytes[0])
        }
        NativeFieldType::U16 => {
            let mut bytes = [0; 2];
            reader.read_exact(&mut bytes)?;
            LayoutValue::U16(u16::from_le_bytes(bytes))
        }
        NativeFieldType::U32 => {
            let mut bytes = [0; 4];
            reader.read_exact(&mut bytes)?;
            LayoutValue::U32(u32::from_le_bytes(bytes))
        }
        NativeFieldType::U64 => {
            let mut bytes = [0; 8];
            reader.read_exact(&mut bytes)?;
            LayoutValue::U64(u64::from_le_bytes(bytes))
        }
    })
}

fn value_as_u8(field: &'static str, value: &LayoutValue) -> Result<u8> {
    match value {
        LayoutValue::U8(value) => Ok(*value),
        LayoutValue::U64(value) => {
            u8::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
        }
        _ => Err(Error::LayoutFieldTypeMismatch(field)),
    }
}

fn value_as_u16(field: &'static str, value: &LayoutValue) -> Result<u16> {
    match value {
        LayoutValue::U8(value) => Ok(u16::from(*value)),
        LayoutValue::U16(value) => Ok(*value),
        LayoutValue::U64(value) => {
            u16::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
        }
        _ => Err(Error::LayoutFieldTypeMismatch(field)),
    }
}

fn value_as_u32(field: &'static str, value: &LayoutValue) -> Result<u32> {
    match value {
        LayoutValue::U8(value) => Ok(u32::from(*value)),
        LayoutValue::U16(value) => Ok(u32::from(*value)),
        LayoutValue::U32(value) => Ok(*value),
        LayoutValue::U64(value) => {
            u32::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
        }
        _ => Err(Error::LayoutFieldTypeMismatch(field)),
    }
}

fn value_as_u64(field: &'static str, value: &LayoutValue) -> Result<u64> {
    match value {
        LayoutValue::U8(value) => Ok(u64::from(*value)),
        LayoutValue::U16(value) => Ok(u64::from(*value)),
        LayoutValue::U32(value) => Ok(u64::from(*value)),
        LayoutValue::U64(value) => Ok(*value),
        _ => Err(Error::LayoutFieldTypeMismatch(field)),
    }
}
