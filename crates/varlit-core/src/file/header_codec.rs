//! Encoding and decoding the file header, schema manifest, index checkpoints, segment payloads and the header-slot and header-tail regions.
use super::*;

#[cfg(test)]
pub(super) fn encode_index_checkpoint_payload(
    spec: FormatSpec,
    entries: &[RecordIndexEntry],
    covered_offset: u64,
) -> Result<Vec<u8>> {
    const PREFIX_LEN: u64 = 4 + 2 + 8 + 8;
    const ENTRY_LEN: u64 = 4 + 2 + 2 + 8 + 8 + 8 + 8 + 4 + 4 + 8 + 8 + 8 + 1;
    let count = u64::try_from(entries.len()).map_err(|_| Error::ResourceArithmeticOverflow {
        resource: "checkpoint entry count",
    })?;
    let payload_len = count
        .checked_mul(ENTRY_LEN)
        .and_then(|bytes| bytes.checked_add(PREFIX_LEN))
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "checkpoint payload length",
        })?;
    spec.read_limits.check(ReadLimitKey::Records, count)?;
    spec.read_limits.check(
        ReadLimitKey::IndexBytes,
        index_bytes_for_count(entries.len())?,
    )?;
    spec.read_limits
        .check(ReadLimitKey::RecordPayloadLen, payload_len)?;
    spec.read_limits
        .check(ReadLimitKey::LogicalPayloadLen, payload_len)?;
    let capacity =
        usize::try_from(payload_len).map_err(|_| Error::LengthOverflow { value: payload_len })?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(capacity)
        .map_err(|_| Error::AllocationFailed {
            resource: "checkpoint payload",
            requested: payload_len,
        })?;
    payload.extend_from_slice(INDEX_CHECKPOINT_MAGIC);
    payload.extend_from_slice(&INDEX_CHECKPOINT_VERSION.to_le_bytes());
    payload.extend_from_slice(&covered_offset.to_le_bytes());
    payload.extend_from_slice(&count.to_le_bytes());
    for entry in entries {
        push_index_entry_bytes(&mut payload, entry, entry.committed);
    }
    Ok(payload)
}

/// Serializes one index entry in the layout [`read_index_entry_payload`]
/// decodes at checkpoint version 3.
///
/// `committed` is a parameter rather than a field read because the two writers
/// answer it differently: a checkpoint records the writer's live view, while a
/// segment is only ever written once its whole coverage is committed, so it
/// records what a scan of the same bytes would produce.
pub(super) fn push_index_entry_bytes(
    payload: &mut Vec<u8>,
    entry: &RecordIndexEntry,
    committed: bool,
) {
    payload.extend_from_slice(&entry.block_id.to_le_bytes());
    payload.extend_from_slice(&entry.block_version.to_le_bytes());
    payload.extend_from_slice(&entry.flags.to_le_bytes());
    payload.extend_from_slice(&entry.sequence.to_le_bytes());
    payload.extend_from_slice(&entry.record_offset.to_le_bytes());
    payload.extend_from_slice(&entry.payload_offset.to_le_bytes());
    payload.extend_from_slice(&entry.payload_len.to_le_bytes());
    payload.extend_from_slice(&entry.checksum.to_le_bytes());
    payload.extend_from_slice(&entry.uncompressed_len_hint.to_le_bytes());
    payload.extend_from_slice(&entry.footer_offset.unwrap_or(0).to_le_bytes());
    payload.extend_from_slice(&entry.prev_same_block_offset.unwrap_or(0).to_le_bytes());
    payload.extend_from_slice(&entry.prev_same_key_offset.unwrap_or(0).to_le_bytes());
    payload.push(u8::from(committed));
}

/// The payload length a segment record covering `count` entries occupies.
pub(super) fn segment_payload_len(count: u64) -> Result<u64> {
    count
        .checked_mul(SEGMENT_ENTRY_LEN)
        .and_then(|bytes| bytes.checked_add(SEGMENT_PREFIX_LEN))
        .and_then(|bytes| bytes.checked_add(SEGMENT_TRAILER_LEN))
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "segment payload length",
        })
}

/// Serializes one segment: the records a single commit point added, and the
/// segment record's own start offset as the closing trailer.
/// Encodes a segment's entry array from a stream.
///
/// `ExactSizeIterator` because the payload length is charged and reserved
/// before the first entry is written — the count has to be known, and a
/// `skip(start)` over the index knows it without the index being a slice.
pub(super) fn encode_segment_payload(
    spec: FormatSpec,
    entries: impl ExactSizeIterator<Item = Result<RecordIndexEntry>>,
    covered_start: u64,
    preceding_records: u64,
    record_offset: u64,
) -> Result<Vec<u8>> {
    let count = u64::try_from(entries.len()).map_err(|_| Error::ResourceArithmeticOverflow {
        resource: "segment entry count",
    })?;
    let payload_len = segment_payload_len(count)?;
    spec.read_limits.check(ReadLimitKey::Records, count)?;
    spec.read_limits
        .check(ReadLimitKey::RecordPayloadLen, payload_len)?;
    spec.read_limits
        .check(ReadLimitKey::LogicalPayloadLen, payload_len)?;
    let capacity =
        usize::try_from(payload_len).map_err(|_| Error::LengthOverflow { value: payload_len })?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(capacity)
        .map_err(|_| Error::AllocationFailed {
            resource: "segment payload",
            requested: payload_len,
        })?;
    payload.extend_from_slice(SEGMENT_MAGIC);
    payload.extend_from_slice(&SEGMENT_VERSION.to_le_bytes());
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.extend_from_slice(&covered_start.to_le_bytes());
    payload.extend_from_slice(&count.to_le_bytes());
    payload.extend_from_slice(&preceding_records.to_le_bytes());
    for entry in entries {
        // A segment is written only after every record it covers is committed,
        // so this is not the writer's live `committed` bit - which stays false
        // for a data record under a marker policy - but what a scan of these
        // same bytes reports. The two open paths must agree entry for entry.
        push_index_entry_bytes(&mut payload, &entry?, true);
    }
    payload.extend_from_slice(&record_offset.to_le_bytes());
    Ok(payload)
}

/// One segment, as read back from its record.
#[derive(Debug)]
pub(super) struct DecodedSegment {
    /// File offset of the first record this segment covers.
    pub(super) covered_start: u64,
    /// Records in the file before `covered_start`.
    pub(super) preceding_records: u64,
    pub(super) entries: Vec<RecordIndexEntry>,
}

/// What the chain walk's first pass reads out of a segment's fixed prefix.
///
/// Only `covered_start`: the pass exists to check that the links join up, and
/// `preceding_records` is checked in pass two against the index actually built,
/// where it means something. Reading it here would be a number compared to
/// nothing.
#[derive(Clone, Copy, Debug)]
pub(super) struct SegmentPrefix {
    pub(super) covered_start: u64,
}

/// Decodes only the fixed prefix, which is everything the chain walk's first
/// pass needs to check that the links join up.
pub(super) fn decode_segment_prefix(prefix: &[u8]) -> Result<SegmentPrefix> {
    let prefix_len = crate::width::small(SEGMENT_PREFIX_LEN);
    if prefix.len() < prefix_len || &prefix[..4] != SEGMENT_MAGIC {
        return Err(Error::InvalidIndexSegment);
    }
    let mut u16_buf = [0; 2];
    u16_buf.copy_from_slice(&prefix[4..6]);
    if u16::from_le_bytes(u16_buf) != SEGMENT_VERSION {
        return Err(Error::InvalidIndexSegment);
    }
    u16_buf.copy_from_slice(&prefix[6..8]);
    if u16::from_le_bytes(u16_buf) != 0 {
        return Err(Error::InvalidIndexSegment);
    }
    let mut u64_buf = [0; 8];
    u64_buf.copy_from_slice(&prefix[8..16]);
    Ok(SegmentPrefix {
        covered_start: u64::from_le_bytes(u64_buf),
    })
}

pub(super) fn decode_segment_payload(
    spec: FormatSpec,
    payload: &[u8],
    record_offset: u64,
    file_len: u64,
) -> Result<DecodedSegment> {
    let prefix_len = crate::width::small(SEGMENT_PREFIX_LEN);
    let trailer_len = crate::width::small(SEGMENT_TRAILER_LEN);
    let entry_len = crate::width::small(SEGMENT_ENTRY_LEN);
    if payload.len() < prefix_len + trailer_len || &payload[..4] != SEGMENT_MAGIC {
        return Err(Error::InvalidIndexSegment);
    }
    let mut u16_buf = [0; 2];
    u16_buf.copy_from_slice(&payload[4..6]);
    if u16::from_le_bytes(u16_buf) != SEGMENT_VERSION {
        return Err(Error::InvalidIndexSegment);
    }
    u16_buf.copy_from_slice(&payload[6..8]);
    if u16::from_le_bytes(u16_buf) != 0 {
        return Err(Error::InvalidIndexSegment);
    }
    let mut u64_buf = [0; 8];
    u64_buf.copy_from_slice(&payload[8..16]);
    let covered_start = u64::from_le_bytes(u64_buf);
    u64_buf.copy_from_slice(&payload[16..24]);
    let count = u64::from_le_bytes(u64_buf);
    u64_buf.copy_from_slice(&payload[24..32]);
    let preceding_records = u64::from_le_bytes(u64_buf);
    // The trailer is what let this record be found from EOF at all; if it does
    // not name this record, the bytes at EOF were not this record's.
    u64_buf.copy_from_slice(&payload[payload.len() - trailer_len..]);
    if u64::from_le_bytes(u64_buf) != record_offset {
        return Err(Error::InvalidIndexSegment);
    }

    spec.read_limits.check(ReadLimitKey::Records, count)?;
    let count_usize = usize::try_from(count).map_err(|_| Error::LengthOverflow { value: count })?;
    let resident_bytes = index_bytes_for_count(count_usize)?;
    spec.read_limits
        .check(ReadLimitKey::IndexBytes, resident_bytes)?;
    let expected_len = usize::try_from(segment_payload_len(count)?)
        .map_err(|_| Error::LengthOverflow { value: count })?;
    if payload.len() != expected_len {
        return Err(Error::InvalidIndexSegment);
    }

    let mut entries = Vec::new();
    entries
        .try_reserve_exact(count_usize)
        .map_err(|_| Error::AllocationFailed {
            resource: "segment index",
            requested: resident_bytes,
        })?;
    let mut position = prefix_len;
    for _ in 0..count_usize {
        let entry = read_index_entry_payload(
            &payload[position..position + entry_len],
            INDEX_CHECKPOINT_VERSION,
        );
        if entry.checked_physical_end()? > file_len {
            return Err(Error::InvalidIndexSegment);
        }
        // A segment never covers another segment: they are written last, so
        // the record after one is the first record of the next segment. A
        // chain that claimed otherwise could hide records between two links.
        if entry.block_id == SEGMENT_BLOCK_ID {
            return Err(Error::InvalidIndexSegment);
        }
        entries.push(entry);
        position += entry_len;
    }
    Ok(DecodedSegment {
        covered_start,
        preceding_records,
        entries,
    })
}

pub(super) fn encode_schema_manifest(spec: FormatSpec) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&MANIFEST_PAYLOAD_VERSION.to_le_bytes());
    payload.extend_from_slice(&spec.version.to_le_bytes());
    payload.push(spec.endian.to_byte());
    payload.extend_from_slice(&spec.schema_hash.to_le_bytes());
    payload.push(index_policy_byte(spec.index_policy));
    payload.push(integrity_policy_byte(spec.integrity_policy));
    payload.push(recovery_policy_byte(spec.recovery_policy));
    payload.push(manifest_policy_byte(spec.manifest_policy));
    payload.push(commit_policy_byte(spec.commit_policy));
    match spec.extension {
        Some(extension) => {
            payload.push(1);
            let extension = extension.as_bytes();
            let extension_len =
                u16::try_from(extension.len()).map_err(|_| Error::InvalidSchemaManifest)?;
            payload.extend_from_slice(&extension_len.to_le_bytes());
            payload.extend_from_slice(extension);
        }
        None => payload.push(0),
    }
    encode_manifest_compression_policy(&mut payload, spec.compression_policy);
    let block_count = u32::try_from(spec.blocks.len()).map_err(|_| Error::InvalidSchemaManifest)?;
    payload.extend_from_slice(&block_count.to_le_bytes());
    for block in spec.blocks {
        payload.extend_from_slice(&block.id.to_le_bytes());
        payload.extend_from_slice(&block.version.to_le_bytes());
        payload.push(block_kind_byte(block.kind));
        let name = block.name.as_bytes();
        let name_len = u16::try_from(name.len()).map_err(|_| Error::InvalidSchemaManifest)?;
        payload.extend_from_slice(&name_len.to_le_bytes());
        payload.extend_from_slice(name);
        let field_count =
            u32::try_from(block.fields.len()).map_err(|_| Error::InvalidSchemaManifest)?;
        payload.extend_from_slice(&field_count.to_le_bytes());
        for field in block.fields {
            payload.extend_from_slice(&field.id.to_le_bytes());
            payload.push(wire_type_byte(field.wire_type));
            payload.push(field_presence_byte(field.presence));
            let name = field.name.as_bytes();
            let name_len = u16::try_from(name.len()).map_err(|_| Error::InvalidSchemaManifest)?;
            payload.extend_from_slice(&name_len.to_le_bytes());
            payload.extend_from_slice(name);
        }
    }
    Ok(payload)
}

pub(super) fn compression_algorithm_byte(algorithm: CompressionAlgorithm) -> u8 {
    match algorithm {
        CompressionAlgorithm::Zstd => 1,
    }
}

pub(super) fn compression_algorithm_from_byte(value: u8) -> Result<CompressionAlgorithm> {
    match value {
        1 => Ok(CompressionAlgorithm::Zstd),
        other => Err(Error::UnsupportedCompressionAlgorithm(other)),
    }
}

pub(super) fn compression_level_kind_byte(level: CompressionLevel) -> u8 {
    match level {
        CompressionLevel::Fast => 1,
        CompressionLevel::Default => 2,
        CompressionLevel::Best => 3,
        CompressionLevel::Exact(_) => 4,
    }
}

pub(super) fn compression_level_exact(level: CompressionLevel) -> i32 {
    match level {
        CompressionLevel::Fast | CompressionLevel::Default | CompressionLevel::Best => 0,
        CompressionLevel::Exact(value) => value,
    }
}

pub(super) fn compression_level_from_parts(kind: u8, exact: i32) -> Result<CompressionLevel> {
    match kind {
        1 => Ok(CompressionLevel::Fast),
        2 => Ok(CompressionLevel::Default),
        3 => Ok(CompressionLevel::Best),
        4 => Ok(CompressionLevel::Exact(exact)),
        _ => Err(Error::InvalidCompressionHeader),
    }
}

pub(super) fn compression_header_mode_byte(mode: CompressionHeaderMode) -> u8 {
    match mode {
        CompressionHeaderMode::RecordExplicit => 1,
        CompressionHeaderMode::FileExplicit => 2,
        CompressionHeaderMode::FormatContract => 3,
    }
}

pub(super) fn compression_header_mode_from_byte(value: u8) -> Result<CompressionHeaderMode> {
    match value {
        1 => Ok(CompressionHeaderMode::RecordExplicit),
        2 => Ok(CompressionHeaderMode::FileExplicit),
        3 => Ok(CompressionHeaderMode::FormatContract),
        _ => Err(Error::InvalidCompressionHeader),
    }
}

#[cfg(feature = "compression-zstd")]
pub(super) fn ensure_compression_algorithm_available(
    algorithm: CompressionAlgorithm,
) -> Result<()> {
    match algorithm {
        CompressionAlgorithm::Zstd => Ok(()),
    }
}

#[cfg(not(feature = "compression-zstd"))]
pub(super) fn ensure_compression_algorithm_available(
    _algorithm: CompressionAlgorithm,
) -> Result<()> {
    Err(Error::CompressionFeatureDisabled)
}

#[cfg(feature = "compression-zstd")]
pub(super) fn compress_with_algorithm(
    algorithm: CompressionAlgorithm,
    level: CompressionLevel,
    payload: &[u8],
) -> Result<Vec<u8>> {
    match algorithm {
        CompressionAlgorithm::Zstd => {
            let mut compressor = crate::compression_buffers::Compressor::new(level)?;
            compressor.compress(payload)?;
            Ok(compressor.into_buffer())
        }
    }
}

#[cfg(not(feature = "compression-zstd"))]
pub(super) fn compress_with_algorithm(
    algorithm: CompressionAlgorithm,
    _level: CompressionLevel,
    _payload: &[u8],
) -> Result<Vec<u8>> {
    ensure_compression_algorithm_available(algorithm)?;
    unreachable!("compression algorithm availability returned Ok without a backend")
}

#[cfg(feature = "compression-zstd")]
pub(super) fn decompress_with_algorithm(
    algorithm: CompressionAlgorithm,
    payload: &[u8],
    expected_len: u64,
) -> Result<Vec<u8>> {
    let capacity = usize::try_from(expected_len).map_err(|_| Error::LengthOverflow {
        value: expected_len,
    })?;
    match algorithm {
        CompressionAlgorithm::Zstd => crate::compression_buffers::decompress(payload, capacity),
    }
}

#[cfg(not(feature = "compression-zstd"))]
pub(super) fn decompress_with_algorithm(
    algorithm: CompressionAlgorithm,
    _payload: &[u8],
    _expected_len: u64,
) -> Result<Vec<u8>> {
    ensure_compression_algorithm_available(algorithm)?;
    unreachable!("compression algorithm availability returned Ok without a backend")
}

include!("header_codec/manifest.rs");
include!("header_codec/payloads.rs");
include!("header_codec/extensions.rs");
include!("header_codec/slots.rs");
