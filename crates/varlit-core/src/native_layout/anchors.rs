// Record anchors, header and footer field values, and internal record prefixes.

// Included by `native_layout.rs`, whose module it shares.

#[derive(Clone, Copy, Debug)]
struct NativeRecordAnchors {
    raw_region_start: u64,
    footer_start: u64,
}

impl NativeRecordAnchors {
    fn new(record_offset: u64, payload_len: u64, footer_len: u64) -> Result<Self> {
        let raw_region_start = record_offset
            .checked_add(native_record_header_len())
            .ok_or(Error::LayoutInvalidSegmentBounds {
                offset: record_offset,
            })?;
        let footer_start =
            raw_region_start
                .checked_add(payload_len)
                .ok_or(Error::LayoutInvalidSegmentBounds {
                    offset: record_offset,
                })?;
        footer_start
            .checked_add(footer_len)
            .ok_or(Error::LayoutInvalidSegmentBounds {
                offset: record_offset,
            })?;
        Ok(Self {
            raw_region_start,
            footer_start,
        })
    }

    fn value(self, anchor: LayoutAnchor) -> Result<u64> {
        match anchor {
            LayoutAnchor::RawRegionStart => Ok(self.raw_region_start),
            LayoutAnchor::FooterStart => Ok(self.footer_start),
            _ => Err(Error::InvalidFormatSpec(
                "unsupported native record finalize anchor",
            )),
        }
    }
}

fn native_header_value(
    def: NativeRecordFieldDef,
    header: RecordHeaderFields,
    anchors: NativeRecordAnchors,
) -> Result<LayoutValue> {
    match def.role {
        NativeRecordField::BlockId => Ok(LayoutValue::U32(header.block_id)),
        NativeRecordField::BlockVersion => Ok(LayoutValue::U16(header.block_version)),
        NativeRecordField::RecordFlags => Ok(LayoutValue::U16(header.flags)),
        NativeRecordField::Sequence => Ok(LayoutValue::U64(header.sequence)),
        NativeRecordField::PayloadLen => {
            let NativeFieldSource::Finalize(finalize) = def.field.source else {
                return Err(Error::InvalidFormatSpec(
                    "native record payload_len must be a finalize field",
                ));
            };
            let target = anchors.value(finalize.target)?;
            let relative = anchors.value(finalize.relative_to)?;
            Ok(LayoutValue::U64(target.checked_sub(relative).ok_or(
                Error::LayoutInvalidSegmentBounds { offset: target },
            )?))
        }
        NativeRecordField::Checksum => Ok(LayoutValue::U32(header.checksum)),
        NativeRecordField::UncompressedLenHint => {
            Ok(LayoutValue::U32(header.uncompressed_len_hint))
        }
        NativeRecordField::FooterMagic
        | NativeRecordField::FooterVersion
        | NativeRecordField::FooterFlags
        | NativeRecordField::PrevSameBlockOffset
        | NativeRecordField::PrevSameKeyOffset
        | NativeRecordField::FooterCrc32
        | NativeRecordField::FooterReserved => Err(Error::InvalidFormatSpec(
            "footer role in the native record header table",
        )),
    }
}

/// The literal bytes a fixed-width byte field declares, when its declared
/// width agrees with them.
///
/// Both the encoder and the decoder need exactly this, and both used to obtain
/// it by building a `Vec`.
fn literal_bytes_of(field: NativeField) -> Option<&'static [u8]> {
    let NativeFieldSource::LiteralBytes(bytes) = field.source else {
        return None;
    };
    let NativeFieldType::Bytes { len } = field.ty else {
        return None;
    };
    (usize::try_from(len).ok() == Some(bytes.len())).then_some(bytes)
}

/// Writes a literal byte field's own bytes, with the same width check
/// [`write_native_value`] applies to a `LayoutValue::Bytes`.
fn write_literal_bytes_field<W: Write>(writer: &mut W, field: NativeField) -> Result<()> {
    let bytes = literal_bytes_of(field).ok_or(Error::LayoutFieldTypeMismatch(field.name))?;
    writer.write_all(bytes)?;
    Ok(())
}

fn native_footer_value(
    def: NativeRecordFieldDef,
    footer: RecordFooterFields,
) -> Result<LayoutValue> {
    match def.role {
        NativeRecordField::FooterMagic => {
            let NativeFieldSource::LiteralBytes(bytes) = def.field.source else {
                return Err(Error::InvalidFormatSpec(
                    "native record footer magic must be a literal",
                ));
            };
            Ok(LayoutValue::Bytes(bytes.to_vec()))
        }
        NativeRecordField::FooterVersion | NativeRecordField::FooterCrc32 => {
            let NativeFieldSource::LiteralU64(value) = def.field.source else {
                return Err(Error::InvalidFormatSpec(
                    "native record footer constant must be a literal",
                ));
            };
            Ok(LayoutValue::U64(value))
        }
        // The one field of a written record that is not fixed at append time.
        // `LivenessPolicy::None` never sets a bit here, so it stays the literal
        // zero it has always been and the encoded footer is byte-identical.
        NativeRecordField::FooterReserved => Ok(LayoutValue::U64(u64::from(footer.mutable_flags))),
        NativeRecordField::FooterFlags => {
            let mut flags = 0u16;
            if footer.prev_same_block_offset.is_some() {
                flags |= crate::file::RECORD_FOOTER_FLAG_PREV_SAME_BLOCK;
            }
            if footer.prev_same_key_offset.is_some() {
                flags |= crate::file::RECORD_FOOTER_FLAG_PREV_SAME_KEY;
            }
            Ok(LayoutValue::U16(flags))
        }
        NativeRecordField::PrevSameBlockOffset => {
            Ok(LayoutValue::U64(footer.prev_same_block_offset.unwrap_or(0)))
        }
        NativeRecordField::PrevSameKeyOffset => {
            Ok(LayoutValue::U64(footer.prev_same_key_offset.unwrap_or(0)))
        }
        NativeRecordField::BlockId
        | NativeRecordField::BlockVersion
        | NativeRecordField::RecordFlags
        | NativeRecordField::Sequence
        | NativeRecordField::PayloadLen
        | NativeRecordField::Checksum
        | NativeRecordField::UncompressedLenHint => Err(Error::InvalidFormatSpec(
            "header role in the native record footer table",
        )),
    }
}

fn validate_footer_offset(
    flags: u16,
    flag: u16,
    value: u64,
    record_offset: u64,
    footer_offset: u64,
) -> Result<Option<u64>> {
    match flags & flag {
        0 if value == 0 => Ok(None),
        set if set == flag && value != 0 && value < record_offset => Ok(Some(value)),
        _ => Err(Error::InvalidRecordFooter {
            offset: footer_offset,
        }),
    }
}

pub(crate) fn decode_native_internal_key_envelope(
    payload: &[u8],
    target_block_id: u32,
) -> Result<Option<&[u8]>> {
    let (target, key_len) = decode_internal_prefix(payload)?;
    let key_end =
        checked_internal_payload_end(INTERNAL_PREFIX_LEN, key_len, "internal key payload range")?;
    ensure_internal_payload_consumed(key_end, payload.len())?;
    let key = payload
        .get(INTERNAL_PREFIX_LEN..key_end)
        .ok_or(Error::UnexpectedEof)?;
    if target != target_block_id {
        return Ok(None);
    }
    Ok(Some(key))
}

pub(crate) fn decode_native_internal_op_envelope(
    payload: &[u8],
    target_block_id: u32,
) -> Result<Option<(&[u8], &[u8])>> {
    let (target, key_len) = decode_internal_prefix(payload)?;
    let key_end =
        checked_internal_payload_end(INTERNAL_PREFIX_LEN, key_len, "internal op key range")?;
    let op_len_end = key_end
        .checked_add(8)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "internal op length range",
        })?;
    if op_len_end > payload.len() {
        return Err(Error::UnexpectedEof);
    }
    let key = payload
        .get(INTERNAL_PREFIX_LEN..key_end)
        .ok_or(Error::UnexpectedEof)?;
    let op_len = read_internal_u64(payload, key_end)?;
    let op_end = checked_internal_payload_end(op_len_end, op_len, "internal op payload range")?;
    ensure_internal_payload_consumed(op_end, payload.len())?;
    let op = payload
        .get(op_len_end..op_end)
        .ok_or(Error::UnexpectedEof)?;
    if target != target_block_id {
        return Ok(None);
    }
    Ok(Some((key, op)))
}

fn decode_internal_prefix(payload: &[u8]) -> Result<(u32, u64)> {
    if payload.len() < INTERNAL_PREFIX_LEN {
        return Err(Error::UnexpectedEof);
    }
    Ok((
        read_internal_u32(payload, 0)?,
        read_internal_u64(payload, 4)?,
    ))
}

fn read_internal_u32(payload: &[u8], offset: usize) -> Result<u32> {
    let end = offset
        .checked_add(4)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "internal u32 range",
        })?;
    let bytes = payload.get(offset..end).ok_or(Error::UnexpectedEof)?;
    Ok(u32::from_le_bytes(
        bytes.try_into().map_err(|_| Error::UnexpectedEof)?,
    ))
}

fn read_internal_u64(payload: &[u8], offset: usize) -> Result<u64> {
    let end = offset
        .checked_add(8)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "internal u64 range",
        })?;
    let bytes = payload.get(offset..end).ok_or(Error::UnexpectedEof)?;
    Ok(u64::from_le_bytes(
        bytes.try_into().map_err(|_| Error::UnexpectedEof)?,
    ))
}

fn checked_internal_payload_end(
    start: usize,
    encoded_len: u64,
    resource: &'static str,
) -> Result<usize> {
    let len =
        usize::try_from(encoded_len).map_err(|_| Error::LengthOverflow { value: encoded_len })?;
    start
        .checked_add(len)
        .ok_or(Error::ResourceArithmeticOverflow { resource })
}

fn ensure_internal_payload_consumed(end: usize, payload_len: usize) -> Result<()> {
    if end > payload_len {
        return Err(Error::UnexpectedEof);
    }
    if end < payload_len {
        return Err(Error::TrailingBytes {
            remaining: payload_len - end,
        });
    }
    Ok(())
}
