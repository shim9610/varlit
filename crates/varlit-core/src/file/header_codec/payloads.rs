// User record payloads: preparing, compressing and validating them.

// Included by `header_codec.rs`, whose module it shares.

pub(super) fn prepare_user_record_payload<'a>(
    spec: FormatSpec,
    block_id: u32,
    kind: BlockKind,
    logical_payload: &'a [u8],
) -> Result<StoredPayload<'a>> {
    spec.read_limits.check(
        ReadLimitKey::LogicalPayloadLen,
        u64::try_from(logical_payload.len())
            .map_err(|_| Error::LengthOverflow { value: u64::MAX })?,
    )?;
    let logical_len = logical_payload.len() as u64;
    if record_chunks::chunking_applies(spec, kind, logical_len) {
        return chunked_user_payload(spec, block_id, logical_payload);
    }
    let Some(compression) = variable_compression_for_block(spec, block_id) else {
        return Ok(uncompressed_user_payload(logical_payload));
    };
    if kind != BlockKind::Variable {
        return Ok(uncompressed_user_payload(logical_payload));
    }

    if logical_len > compression.max_uncompressed_len {
        return Err(Error::DecompressedLengthLimitExceeded {
            actual: logical_len,
            limit: compression.max_uncompressed_len,
        });
    }
    if logical_len < compression.min_uncompressed_len {
        return Ok(uncompressed_user_payload(logical_payload));
    }

    let compressed =
        compress_with_algorithm(compression.algorithm, compression.level, logical_payload)?;
    let stored_bytes = match compression.header_mode {
        CompressionHeaderMode::RecordExplicit => {
            encode_compression_envelope(compression, logical_len, &compressed)?
        }
        CompressionHeaderMode::FileExplicit | CompressionHeaderMode::FormatContract => compressed,
    };

    if compression.only_if_smaller && stored_bytes.len() >= logical_payload.len() {
        return Ok(uncompressed_user_payload(logical_payload));
    }

    let uncompressed_len_hint = match u32::try_from(logical_len) {
        Ok(value) => value,
        Err(_) if compression.header_mode == CompressionHeaderMode::RecordExplicit => 0,
        Err(_) => return Err(Error::LengthOverflow { value: logical_len }),
    };
    Ok(StoredPayload {
        flags: RECORD_FLAG_COMPRESSED,
        uncompressed_len_hint,
        bytes: Cow::Owned(stored_bytes),
    })
}

/// [`prepare_user_record_payload`] for a logical payload a writer encoded at
/// `buffer[room..]`, with `room` bytes set aside in front of it.
///
/// A payload stored as plain chunks gets its header and table written into
/// that room and is borrowed where it was encoded, instead of being copied
/// into a new buffer of its own size. Every other payload is prepared exactly
/// as [`prepare_user_record_payload`] prepares it.
pub(super) fn prepare_user_record_payload_in_room<'a>(
    spec: FormatSpec,
    block_id: u32,
    kind: BlockKind,
    buffer: &'a mut [u8],
    room: usize,
) -> Result<StoredPayload<'a>> {
    let logical_len = buffer
        .len()
        .checked_sub(room)
        .ok_or(Error::InvalidCanonicalEncoding(
            "payload room past its buffer",
        ))? as u64;
    if record_chunks::chunking_applies(spec, kind, logical_len)
        && variable_compression_for_block(spec, block_id).is_none()
    {
        spec.read_limits
            .check(ReadLimitKey::LogicalPayloadLen, logical_len)?;
        let start = record_chunks::lay_plain_chunks(buffer, room)?;
        return Ok(StoredPayload {
            flags: RECORD_FLAG_CHUNKED,
            uncompressed_len_hint: 0,
            bytes: Cow::Borrowed(&buffer[start..]),
        });
    }
    prepare_user_record_payload(spec, block_id, kind, &buffer[room..])
}

/// A variable payload longer than one chunk, stored chunked: compressed per
/// chunk when the block's compression policy applies to it (and, with
/// `only_if_smaller`, pays off), as plain chunks otherwise.
fn chunked_user_payload(
    spec: FormatSpec,
    block_id: u32,
    logical_payload: &[u8],
) -> Result<StoredPayload<'static>> {
    let logical_len = logical_payload.len() as u64;
    // The chunk header carries the logical length; the record header's hint
    // stays 0, as an index summary that does not store hints rebuilds it.
    let hint = 0;
    let compression = variable_compression_for_block(spec, block_id);
    if let Some(compression) = compression {
        if logical_len > compression.max_uncompressed_len {
            return Err(Error::DecompressedLengthLimitExceeded {
                actual: logical_len,
                limit: compression.max_uncompressed_len,
            });
        }
        if logical_len >= compression.min_uncompressed_len {
            let compressed = record_chunks::encode_chunked(
                logical_payload,
                Some((compression.algorithm, compression.level)),
            )?;
            let plain_len = logical_len
                + record_chunks::CHUNK_HEADER_LEN
                + record_chunks::CHUNK_ENTRY_LEN * logical_len.div_ceil(record_chunks::CHUNK_LEN);
            if !compression.only_if_smaller || (compressed.len() as u64) < plain_len {
                return Ok(StoredPayload {
                    flags: RECORD_FLAG_CHUNKED | RECORD_FLAG_COMPRESSED,
                    uncompressed_len_hint: hint,
                    bytes: Cow::Owned(compressed),
                });
            }
        }
    }
    Ok(StoredPayload {
        flags: RECORD_FLAG_CHUNKED,
        uncompressed_len_hint: hint,
        bytes: Cow::Owned(record_chunks::encode_chunked(logical_payload, None)?),
    })
}

/// The stored form of a payload that is stored exactly as it was handed in.
///
/// Borrows. The bytes are the caller's and are read, not kept: every caller
/// reborrows `&payload.bytes` into the record writer and drops the
/// `StoredPayload` on the same statement.
pub(super) fn uncompressed_user_payload(logical_payload: &[u8]) -> StoredPayload<'_> {
    StoredPayload {
        flags: 0,
        uncompressed_len_hint: 0,
        bytes: Cow::Borrowed(logical_payload),
    }
}

pub(super) fn record_logical_len_from_parts(
    spec: FormatSpec,
    block_id: u32,
    flags: u16,
    uncompressed_len_hint: u32,
    payload: &[u8],
) -> Result<u64> {
    if flags & RECORD_FLAG_CHUNKED != 0 {
        return Ok(record_chunks::ChunkHeader::decode(payload)?.logical_len);
    }
    if flags & RECORD_FLAG_COMPRESSED == 0 {
        return u64::try_from(payload.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX });
    }
    let compression =
        variable_compression_for_block(spec, block_id).ok_or(Error::InvalidCompressionHeader)?;
    let logical_len = match compression.header_mode {
        CompressionHeaderMode::RecordExplicit => {
            let (_, logical_len, _) = decode_compression_envelope(payload)?;
            logical_len
        }
        CompressionHeaderMode::FileExplicit | CompressionHeaderMode::FormatContract => {
            if uncompressed_len_hint == 0 {
                return Err(Error::InvalidCompressionHeader);
            }
            u64::from(uncompressed_len_hint)
        }
    };
    if logical_len > compression.max_uncompressed_len {
        return Err(Error::DecompressedLengthLimitExceeded {
            actual: logical_len,
            limit: compression.max_uncompressed_len,
        });
    }
    Ok(logical_len)
}

#[cfg(feature = "mmap")]
/// The decompressed length a compressed record declares, read from its
/// physical bytes (or the entry's hint) without decompressing, so a reader can
/// admit it against its limits first.
pub(super) fn compressed_logical_len(
    spec: FormatSpec,
    entry: &RecordIndexEntry,
    physical_payload: &[u8],
) -> Result<u64> {
    validate_record_entry(&spec, entry)?;
    if entry.is_chunked() {
        return Ok(record_chunks::ChunkHeader::decode(physical_payload)?.logical_len);
    }
    let compression = variable_compression_for_block(spec, entry.block_id)
        .ok_or(Error::InvalidCompressionHeader)?;
    match compression.header_mode {
        CompressionHeaderMode::RecordExplicit => {
            decode_compression_envelope(physical_payload).map(|(_, len, _)| len)
        }
        CompressionHeaderMode::FileExplicit | CompressionHeaderMode::FormatContract => {
            if entry.uncompressed_len_hint == 0 {
                return Err(Error::InvalidCompressionHeader);
            }
            Ok(u64::from(entry.uncompressed_len_hint))
        }
    }
}

pub(super) fn decode_record_payload(
    spec: FormatSpec,
    entry: &RecordIndexEntry,
    physical_payload: Vec<u8>,
) -> Result<Vec<u8>> {
    if !entry.is_compressed() {
        return Ok(physical_payload);
    }
    validate_record_entry(&spec, entry)?;
    if entry.is_chunked() {
        let max = variable_compression_for_block(spec, entry.block_id)
            .filter(|_| entry.flags & RECORD_FLAG_COMPRESSED != 0)
            .map_or(u64::MAX, |compression| compression.max_uncompressed_len);
        return record_chunks::decode_chunked(&physical_payload, max);
    }
    let compression = variable_compression_for_block(spec, entry.block_id)
        .ok_or(Error::InvalidCompressionHeader)?;
    let (algorithm, expected_len, compressed_payload) = match compression.header_mode {
        CompressionHeaderMode::RecordExplicit => decode_compression_envelope(&physical_payload)?,
        CompressionHeaderMode::FileExplicit | CompressionHeaderMode::FormatContract => {
            if entry.uncompressed_len_hint == 0 {
                return Err(Error::InvalidCompressionHeader);
            }
            (
                compression.algorithm,
                u64::from(entry.uncompressed_len_hint),
                physical_payload.as_slice(),
            )
        }
    };
    if expected_len > compression.max_uncompressed_len {
        return Err(Error::DecompressedLengthLimitExceeded {
            actual: expected_len,
            limit: compression.max_uncompressed_len,
        });
    }
    let decoded = decompress_with_algorithm(algorithm, compressed_payload, expected_len)?;
    let actual_len = decoded.len() as u64;
    if actual_len != expected_len {
        return Err(Error::DecompressedLengthMismatch {
            expected: expected_len,
            actual: actual_len,
        });
    }
    Ok(decoded)
}

pub(super) fn encode_compression_envelope(
    compression: VariableCompression,
    uncompressed_len: u64,
    compressed_payload: &[u8],
) -> Result<Vec<u8>> {
    let capacity =
        compressed_payload
            .len()
            .checked_add(20)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "compression envelope",
            })?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(capacity)
        .map_err(|_| Error::AllocationFailed {
            resource: "compression envelope",
            requested: u64::try_from(capacity).unwrap_or(u64::MAX),
        })?;
    payload.extend_from_slice(COMPRESSION_ENVELOPE_MAGIC);
    payload.push(COMPRESSION_ENVELOPE_VERSION);
    payload.push(compression_algorithm_byte(compression.algorithm));
    payload.push(compression_level_kind_byte(compression.level));
    payload.push(0);
    payload.extend_from_slice(&compression_level_exact(compression.level).to_le_bytes());
    payload.extend_from_slice(&uncompressed_len.to_le_bytes());
    payload.extend_from_slice(compressed_payload);
    Ok(payload)
}

/// [`decode_record_payload`] for a compressed record without chunks, into
/// the caller's buffer and through a decompression context the caller
/// keeps: nothing is allocated once both have been used.
pub(super) fn decode_compressed_payload_into(
    spec: FormatSpec,
    entry: &RecordIndexEntry,
    physical_payload: &[u8],
    out: &mut Vec<u8>,
    decompressor: &mut Option<crate::compression_buffers::Decompressor>,
) -> Result<()> {
    validate_record_entry(&spec, entry)?;
    let compression = variable_compression_for_block(spec, entry.block_id)
        .ok_or(Error::InvalidCompressionHeader)?;
    let (algorithm, expected_len, compressed_payload) = match compression.header_mode {
        CompressionHeaderMode::RecordExplicit => decode_compression_envelope(physical_payload)?,
        CompressionHeaderMode::FileExplicit | CompressionHeaderMode::FormatContract => {
            if entry.uncompressed_len_hint == 0 {
                return Err(Error::InvalidCompressionHeader);
            }
            (
                compression.algorithm,
                u64::from(entry.uncompressed_len_hint),
                physical_payload,
            )
        }
    };
    if expected_len > compression.max_uncompressed_len {
        return Err(Error::DecompressedLengthLimitExceeded {
            actual: expected_len,
            limit: compression.max_uncompressed_len,
        });
    }
    let len = usize::try_from(expected_len).map_err(|_| Error::LengthOverflow {
        value: expected_len,
    })?;
    if out.capacity() < len {
        out.clear();
        out.try_reserve_exact(len)
            .map_err(|_| Error::AllocationFailed {
                resource: "decompressed payload",
                requested: expected_len,
            })?;
    }
    out.resize(len, 0);
    match algorithm {
        CompressionAlgorithm::Zstd => {
            if decompressor.is_none() {
                *decompressor = Some(crate::compression_buffers::Decompressor::new()?);
            }
            decompressor
                .as_mut()
                .expect("set above")
                .decompress_into(compressed_payload, out)
        }
    }
}

pub(super) fn decode_compression_envelope(
    payload: &[u8],
) -> Result<(CompressionAlgorithm, u64, &[u8])> {
    const ENVELOPE_PREFIX_LEN: usize = 4 + 1 + 1 + 1 + 1 + 4 + 8;
    if payload.len() < ENVELOPE_PREFIX_LEN || &payload[..4] != COMPRESSION_ENVELOPE_MAGIC {
        return Err(Error::InvalidCompressionHeader);
    }
    if payload[4] != COMPRESSION_ENVELOPE_VERSION || payload[7] != 0 {
        return Err(Error::InvalidCompressionHeader);
    }
    let algorithm = compression_algorithm_from_byte(payload[5])?;
    let level_kind = payload[6];
    let mut level_exact = [0; 4];
    level_exact.copy_from_slice(&payload[8..12]);
    let _level = compression_level_from_parts(level_kind, i32::from_le_bytes(level_exact))?;
    let mut len = [0; 8];
    len.copy_from_slice(&payload[12..20]);
    Ok((
        algorithm,
        u64::from_le_bytes(len),
        &payload[ENVELOPE_PREFIX_LEN..],
    ))
}

pub(super) fn variable_compression(spec: FormatSpec) -> Option<VariableCompression> {
    match spec.compression_policy {
        CompressionPolicy::None => None,
        CompressionPolicy::VariableBlocks(compression) => Some(compression),
    }
}

pub(super) fn variable_compression_for_block(
    spec: FormatSpec,
    block_id: u32,
) -> Option<VariableCompression> {
    spec.block_compression
        .iter()
        .find(|descriptor| descriptor.block_id == block_id)
        .map(|descriptor| descriptor.compression)
        .or_else(|| variable_compression(spec))
}

pub(super) fn uses_file_explicit_compression(spec: FormatSpec) -> bool {
    matches!(
        variable_compression(spec).map(|compression| compression.header_mode),
        Some(CompressionHeaderMode::FileExplicit)
    )
}

pub(super) fn uses_format_contract_compression(spec: FormatSpec) -> bool {
    matches!(
        variable_compression(spec).map(|compression| compression.header_mode),
        Some(CompressionHeaderMode::FormatContract)
    )
}

#[inline]
pub(super) fn validate_record_entry(spec: &FormatSpec, entry: &RecordIndexEntry) -> Result<()> {
    let unknown_flags = entry.flags & !RECORD_KNOWN_FLAGS;
    if unknown_flags != 0 {
        return Err(Error::UnknownRecordFlags(unknown_flags));
    }
    // Only matrix storage may leave its payload out of the record checksum.
    if (entry.flags & RECORD_FLAG_IN_PLACE != 0) != (entry.block_id == MATRIX_TILE_BLOCK_ID) {
        return Err(Error::InvalidCanonicalEncoding(
            "in-place record flag disagrees with block id",
        ));
    }
    if entry.block_id >= RESERVED_BLOCK_ID_START || entry.flags & RECORD_FLAG_INTERNAL != 0 {
        validate_internal_record_entry(entry)?;
    }
    if !entry.is_compressed() {
        return Ok(());
    }
    validate_compressed_record_entry(*spec, entry)
}

// Borrow the policy through the common validator: taking FormatSpec by value
// can copy the whole structure before the branch even when this cold helper is never
// called. Compressed records retain every policy check below.
#[cold]
#[inline(never)]
fn validate_compressed_record_entry(spec: FormatSpec, entry: &RecordIndexEntry) -> Result<()> {
    if entry.flags & RECORD_FLAG_INTERNAL != 0 || entry.block_id >= RESERVED_BLOCK_ID_START {
        return Err(Error::InvalidCompressionHeader);
    }
    let descriptor = spec
        .block(entry.block_id)
        .ok_or(Error::UnregisteredBlock(entry.block_id))?;
    if descriptor.kind != BlockKind::Variable {
        return Err(Error::InvalidCompressionHeader);
    }
    if entry.flags & RECORD_FLAG_CHUNKED != 0 && entry.flags & RECORD_FLAG_COMPRESSED == 0 {
        // Plain chunks: a variable record of any format.
        return Ok(());
    }
    let compression = variable_compression_for_block(spec, entry.block_id)
        .ok_or(Error::InvalidCompressionHeader)?;
    ensure_compression_algorithm_available(compression.algorithm)
}

// Control-record versions belong to a cold path. Keeping the version table out
// of the common user-record validator preserves its small, inlineable shape.
#[cold]
#[inline(never)]
fn validate_internal_record_entry(entry: &RecordIndexEntry) -> Result<()> {
    let reserved = entry.block_id >= RESERVED_BLOCK_ID_START;
    if reserved != (entry.flags & RECORD_FLAG_INTERNAL != 0) {
        return Err(Error::InvalidCanonicalEncoding(
            "record internal flag disagrees with block id",
        ));
    }
    if reserved {
        let supported = match entry.block_id {
            INDEX_BLOCK_ID => (1..=INDEX_CHECKPOINT_VERSION).contains(&entry.block_version),
            MANIFEST_BLOCK_ID => (1..=MANIFEST_PAYLOAD_VERSION).contains(&entry.block_version),
            TOMBSTONE_BLOCK_ID
            | OP_BLOCK_ID
            | METADATA_BLOCK_ID
            | COMMIT_BLOCK_ID
            | CREATION_NONCE_BLOCK_ID
            | SEGMENT_BLOCK_ID
            | MATRIX_CHUNK_BLOCK_ID
            | OPEN_DIGEST_BLOCK_ID => entry.block_version == 1,
            MATRIX_TILE_BLOCK_ID => MATRIX_TILE_BLOCK_VERSIONS.contains(&entry.block_version),
            _ => true, // Preserve unknown internal extensions without interpreting them.
        };
        if !supported {
            return Err(Error::InvalidCanonicalEncoding(
                "unsupported internal record version",
            ));
        }
    }
    Ok(())
}
