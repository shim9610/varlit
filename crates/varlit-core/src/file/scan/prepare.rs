// Preparing stream records: user records, tombstones, manifests, sync records
// and the creation nonce.

// Included by `scan.rs`, whose module it shares.

#[derive(Debug)]
pub(crate) struct PreparedStreamRecord {
    pub(crate) bytes: Vec<u8>,
    pub(crate) info: AppendInfo,
    #[cfg(test)]
    pub(crate) checksum: u32,
}

/// What [`prepare_stream_record_into`] knows about the record it just appended
/// to the caller's buffer.
///
/// The same fields as [`PreparedStreamRecord`] with the buffer taken out, plus
/// `len` — because a caller staging several records into one buffer needs to
/// know where this one ended, and `bytes.len()` is the answer it no longer has.
pub(crate) struct PreparedRecordParts {
    pub(crate) len: usize,
    pub(crate) info: AppendInfo,
    #[cfg(test)]
    pub(crate) checksum: u32,
}

/// The owning form, for the callers that want a record and nothing else: the
/// creation nonce, the manifest, a tombstone, the probe. None of them is a hot
/// path, and each allocates exactly the buffer it hands back.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_stream_record(
    spec: FormatSpec,
    block_id: u32,
    block_version: u16,
    flags: u16,
    uncompressed_len_hint: u32,
    payload: &[u8],
    sequence: u64,
    record_offset: u64,
    prev_same_block_offset: Option<u64>,
    prev_same_key_offset: Option<u64>,
) -> Result<PreparedStreamRecord> {
    let mut bytes = Vec::new();
    let parts = prepare_stream_record_into(
        spec,
        block_id,
        block_version,
        flags,
        uncompressed_len_hint,
        payload,
        sequence,
        record_offset,
        prev_same_block_offset,
        prev_same_key_offset,
        &mut bytes,
    )?;
    debug_assert_eq!(bytes.len(), parts.len);
    Ok(PreparedStreamRecord {
        bytes,
        info: parts.info,
        #[cfg(test)]
        checksum: parts.checksum,
    })
}

/// [`prepare_stream_user_record`], staging into the caller's buffer.
///
/// The single-record push path holds one buffer for the life of the writer and
/// clears it per record; the batch path appends record after record into the
/// chunk it is about to write. Both used to take a fresh `Vec` per record from
/// the owning form below, and the batch path then copied it into the chunk
/// buffer and dropped it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_stream_user_record_into<T: VarlitBlock>(
    spec: FormatSpec,
    value: &T,
    sequence: u64,
    record_offset: u64,
    prev_same_block_offset: Option<u64>,
    prev_same_key_offset: Option<u64>,
    out: &mut Vec<u8>,
) -> Result<PreparedRecordParts> {
    let endian = T::ENDIAN.unwrap_or(spec.endian);
    let logical_limit = spec
        .read_limits
        .require(ReadLimitKey::LogicalPayloadLen)?
        .unwrap_or(u64::MAX);
    if T::KIND == BlockKind::Variable && variable_compression_for_block(spec, T::ID).is_some() {
        // A compressed record needs the logical bytes apart from the stored
        // bytes, so it keeps its own staging buffer.
        let logical = encode_to_vec_limited(
            value,
            endian,
            logical_limit,
            ReadLimitKey::LogicalPayloadLen.resource(),
            spec.legacy_positional(),
        )?;
        let stored = prepare_user_record_payload(spec, T::ID, T::KIND, &logical)?;
        return prepare_stream_record_into(
            spec,
            T::ID,
            T::VERSION,
            stored.flags,
            stored.uncompressed_len_hint,
            &stored.bytes,
            sequence,
            record_offset,
            prev_same_block_offset,
            prev_same_key_offset,
            out,
        );
    }
    // Uncompressed: encode the payload straight into `out` behind a header
    // placeholder. On any error `out` is restored to its length on entry.
    let start = out.len();
    out.try_reserve(crate::width::small(RECORD_HEADER_LEN))
        .map_err(|_| Error::AllocationFailed {
            resource: "record buffer",
            requested: RECORD_HEADER_LEN,
        })?;
    out.resize(start + crate::width::small(RECORD_HEADER_LEN), 0);
    let _rule = crate::codec::PositionalRuleScope::enter(spec.legacy_positional());
    let mut encoder = crate::codec::Encoder::new_limited_appending(
        endian,
        logical_limit,
        ReadLimitKey::LogicalPayloadLen.resource(),
        std::mem::take(out),
    );
    let encoded = value.encode_varlit(&mut encoder);
    let (buffer, finished) = encoder.into_buffer_and_result();
    *out = buffer;
    let result = encoded.and(finished).and_then(|()| {
        let logical_len = (out.len() - start - crate::width::small(RECORD_HEADER_LEN)) as u64;
        spec.read_limits
            .check(ReadLimitKey::LogicalPayloadLen, logical_len)?;
        let (flags, hint) = if record_chunks::chunking_applies(spec, T::KIND, logical_len) {
            // A long variable record is stored chunked: re-encode what was
            // just written in place.
            let payload_at = start + crate::width::small(RECORD_HEADER_LEN);
            let chunked = record_chunks::encode_chunked(&out[payload_at..], None)?;
            out.truncate(payload_at);
            out.try_reserve(chunked.len())
                .map_err(|_| Error::AllocationFailed {
                    resource: "record buffer",
                    requested: chunked.len() as u64,
                })?;
            out.extend_from_slice(&chunked);
            // The chunk header carries the length; the hint stays 0.
            (RECORD_FLAG_CHUNKED, 0)
        } else {
            (0, 0)
        };
        finish_stream_record_in_place(
            spec,
            T::ID,
            T::VERSION,
            flags,
            hint,
            sequence,
            record_offset,
            prev_same_block_offset,
            prev_same_key_offset,
            out,
            start,
        )
    });
    if result.is_err() {
        out.truncate(start);
    }
    result
}

/// The owning form. Only the in-crate probe and the unit tests below want a
/// record they can hold; every production path stages through
/// [`prepare_stream_user_record_into`].
#[cfg(test)]
pub(crate) fn prepare_stream_user_record<T: VarlitBlock>(
    spec: FormatSpec,
    value: &T,
    sequence: u64,
    record_offset: u64,
    prev_same_block_offset: Option<u64>,
    prev_same_key_offset: Option<u64>,
) -> Result<PreparedStreamRecord> {
    let endian = T::ENDIAN.unwrap_or(spec.endian);
    let logical_limit = spec
        .read_limits
        .require(ReadLimitKey::LogicalPayloadLen)?
        .unwrap_or(u64::MAX);
    let logical = encode_to_vec_limited(
        value,
        endian,
        logical_limit,
        ReadLimitKey::LogicalPayloadLen.resource(),
        spec.legacy_positional(),
    )?;
    let stored = prepare_user_record_payload(spec, T::ID, T::KIND, &logical)?;
    prepare_stream_record(
        spec,
        T::ID,
        T::VERSION,
        stored.flags,
        stored.uncompressed_len_hint,
        &stored.bytes,
        sequence,
        record_offset,
        prev_same_block_offset,
        prev_same_key_offset,
    )
}

pub(crate) fn prepare_stream_tombstone_record<T: VarlitKeyedBlock>(
    spec: FormatSpec,
    key: &T::Key,
    sequence: u64,
    record_offset: u64,
    prev_same_block_offset: Option<u64>,
    prev_same_key_offset: Option<u64>,
) -> Result<PreparedStreamRecord> {
    let payload = encode_internal_key_payload::<T>(spec, key)?;
    prepare_stream_record(
        spec,
        TOMBSTONE_BLOCK_ID,
        1,
        RECORD_FLAG_INTERNAL,
        0,
        &payload,
        sequence,
        record_offset,
        prev_same_block_offset,
        prev_same_key_offset,
    )
}

pub(crate) fn prepare_stream_manifest_record(
    spec: FormatSpec,
    sequence: u64,
    record_offset: u64,
) -> Result<PreparedStreamRecord> {
    let payload = encode_schema_manifest(spec)?;
    prepare_stream_record(
        spec,
        MANIFEST_BLOCK_ID,
        1,
        RECORD_FLAG_INTERNAL,
        0,
        &payload,
        sequence,
        record_offset,
        None,
        None,
    )
}

/// Produces a fresh 128-bit creation nonce for a stream primary.
///
/// Same uniqueness-not-secrecy contract as the matrix creation nonce: it only
/// has to differ between two `create` calls, including two that reuse the same
/// OS file object.
pub(crate) fn fresh_stream_creation_nonce() -> [u8; MATRIX_CREATION_NONCE_LEN] {
    fresh_matrix_creation_nonce()
}

/// Frames the creation-nonce record.
///
/// The nonce lives *inside the primary* because that is the only place an
/// equal-length in-place rewrite cannot preserve: a nonce in the sidecar, the
/// writer-lock file or any companion file survives the rewrite and detects
/// nothing. It is written exactly once, at create, as the first record of the
/// log, so it costs nothing per append.
///
/// The payload is the bare 16-byte nonce under a dedicated reserved block id
/// rather than a keyed metadata envelope. That keeps the record at the smallest
/// possible size, so it fits inside any payload limit that admits a 16-byte
/// user record and needs no exemption from the caller's read limits.
/// Appends a sync marker record to `out`, the writer's staging buffer; see
/// [`crate::sync_marker`].
pub(crate) fn prepare_stream_sync_record_into(
    spec: FormatSpec,
    payload: &[u8],
    sequence: u64,
    record_offset: u64,
    out: &mut Vec<u8>,
) -> Result<PreparedRecordParts> {
    prepare_stream_record_into(
        spec,
        crate::sync_marker::SYNC_BLOCK_ID,
        1,
        RECORD_FLAG_INTERNAL,
        0,
        payload,
        sequence,
        record_offset,
        None,
        None,
        out,
    )
}

pub(crate) fn prepare_stream_creation_nonce_record(
    spec: FormatSpec,
    creation_id: [u8; MATRIX_CREATION_NONCE_LEN],
    sequence: u64,
    record_offset: u64,
) -> Result<PreparedStreamRecord> {
    prepare_stream_record(
        spec,
        CREATION_NONCE_BLOCK_ID,
        1,
        RECORD_FLAG_INTERNAL,
        0,
        &creation_id,
        sequence,
        record_offset,
        None,
        None,
    )
}

/// Appends one encoded record to `out` and returns what the writer needs to
/// know about it.
///
/// **Appends rather than replaces**, which is what lets the batch path stage a
/// whole chunk through one buffer: each record lands directly where it will be
/// written from, instead of into a per-record `Vec` that is copied into the
/// chunk and dropped.
///
/// This used to build that per-record `Vec` itself — `try_reserve_exact` plus
/// three `extend_from_slice` — so continuous append allocated once per record,
/// on the path the project's design policy names as sacred.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_stream_record_into(
    spec: FormatSpec,
    block_id: u32,
    block_version: u16,
    flags: u16,
    uncompressed_len_hint: u32,
    payload: &[u8],
    sequence: u64,
    record_offset: u64,
    prev_same_block_offset: Option<u64>,
    prev_same_key_offset: Option<u64>,
    out: &mut Vec<u8>,
) -> Result<PreparedRecordParts> {
    let start = out.len();
    let staged = crate::width::small(RECORD_HEADER_LEN)
        .checked_add(payload.len())
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "record buffer length",
        })?;
    // `try_reserve`, not `_exact`: `out` outlives this record.
    out.try_reserve(staged)
        .map_err(|_| Error::AllocationFailed {
            resource: "record buffer",
            requested: staged as u64,
        })?;
    out.resize(start + crate::width::small(RECORD_HEADER_LEN), 0);
    out.extend_from_slice(payload);
    let result = finish_stream_record_in_place(
        spec,
        block_id,
        block_version,
        flags,
        uncompressed_len_hint,
        sequence,
        record_offset,
        prev_same_block_offset,
        prev_same_key_offset,
        out,
        start,
    );
    if result.is_err() {
        out.truncate(start);
    }
    result
}

/// Completes a record staged at `out[start..]` as a zeroed header followed by
/// its payload: validates the limits, computes the footer and checksum, writes
/// the header in place and appends the footer. The caller restores `out` to
/// `start` on error.
#[allow(clippy::too_many_arguments)]
fn finish_stream_record_in_place(
    spec: FormatSpec,
    block_id: u32,
    block_version: u16,
    flags: u16,
    uncompressed_len_hint: u32,
    sequence: u64,
    record_offset: u64,
    prev_same_block_offset: Option<u64>,
    prev_same_key_offset: Option<u64>,
    out: &mut Vec<u8>,
    start: usize,
) -> Result<PreparedRecordParts> {
    let payload_start = start + crate::width::small(RECORD_HEADER_LEN);
    let prev_same_block_offset = spec
        .index_policy
        .block_offset_chain
        .then_some(prev_same_block_offset)
        .flatten();
    let prev_same_key_offset = spec
        .index_policy
        .keyed_offset_chain
        .then_some(prev_same_key_offset)
        .flatten();
    let payload = &out[payload_start..];
    let payload_len =
        u64::try_from(payload.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
    spec.read_limits
        .check(ReadLimitKey::RecordPayloadLen, payload_len)?;
    let logical_len =
        record_logical_len_from_parts(spec, block_id, flags, uncompressed_len_hint, payload)?;
    spec.read_limits
        .check(ReadLimitKey::LogicalPayloadLen, logical_len)?;
    let payload_offset =
        record_offset
            .checked_add(RECORD_HEADER_LEN)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "file length",
            })?;
    let payload_end =
        payload_offset
            .checked_add(payload_len)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "file length",
            })?;
    let encoded_footer = if spec.spec_needs_record_footer() {
        Some(encode_record_footer(RecordFooterFields {
            prev_same_block_offset,
            prev_same_key_offset,
            mutable_flags: 0,
        })?)
    } else {
        None
    };
    let footer = encoded_footer.as_ref().map_or(&[][..], |bytes| &bytes[..]);
    let _record_end =
        payload_end
            .checked_add(footer.len() as u64)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "file length",
            })?;
    let header = RecordHeaderFields {
        block_id,
        block_version,
        flags,
        sequence,
        payload_len,
        checksum: 0,
        uncompressed_len_hint,
    };
    let checksum = checksum_record_fields(spec, record_offset, header, payload, footer)?;
    let header = encode_native_record_header(
        RecordHeaderFields { checksum, ..header },
        record_offset,
        record_footer_len(spec),
    )?;
    let total_len = out.len() - start + footer.len();
    out.try_reserve(footer.len())
        .map_err(|_| Error::AllocationFailed {
            resource: "record buffer",
            requested: footer.len() as u64,
        })?;
    out[start..payload_start].copy_from_slice(&header);
    out.extend_from_slice(footer);
    Ok(PreparedRecordParts {
        len: total_len,
        #[cfg(test)]
        checksum,
        info: AppendInfo {
            sequence,
            record_offset,
            payload_offset,
            payload_len,
            footer_offset: (!footer.is_empty()).then_some(payload_end),
            prev_same_block_offset,
            prev_same_key_offset,
            committed: true,
        },
    })
}

/// Whether this open may take the segment chain instead of the record scan.
///
/// Two exclusions, and both are about what the scan does that the walk does
/// not. A **recovery** scan verifies every record and truncates on the
/// mismatch; that evidence is the point of the open, and a walk that reads no
/// data record cannot produce it. [`IntegrityVerification::AtOpen`] asks for
/// the same verification of every record for the same reason. Under either,
/// the walk would be answering a cheaper question than the one asked.
/// What an open recovers from the file, beyond the resident index itself.
///
/// The index is filtered — a non-resident block's records are on disk and not
/// in it — so two things that used to be derived *from* the index cannot be any
/// more, and are carried out of the walk instead.
#[derive(Debug)]
pub(super) struct ScannedIndex {
    pub(super) frames_verified: bool,
    pub(super) boundaries: Option<resident_index::BoundaryProof>,
    pub(super) minimum_sequence: Option<u64>,
    minimum_sequence_at_commit: Option<u64>,
    sequences_increasing: bool,
    /// The highest sequence any record in the file carries, resident or not.
    ///
    /// `SequenceState::from_index` took the maximum in the resident index. With
    /// a non-resident block that maximum is stale, and the writer would re-issue
    /// sequence numbers already on disk — silently, and for exactly the block
    /// the option exists to serve. Sequences are file-global and gapless, so
    /// the high-water mark has to come from every record.
    pub(super) sequence_high_water: Option<u64>,
    /// The high-water mark as of the newest commit marker.
    ///
    /// A writer open discards everything after that marker, so those sequences
    /// go with it and may be re-issued — which is what the pre-H1 behaviour did
    /// by taking the maximum of the already-truncated index. Every non-resident
    /// survivor sits at or before the marker, so this bounds them all; the one
    /// record that survives *past* the marker is the trailing segment, and it
    /// is resident, so the final entry list covers it.
    pub(super) sequence_high_water_at_commit: Option<u64>,
    // One table retains the last offset and the value before its first update
    // after a commit. Advancing the commit epoch is O(1), even for many block
    // IDs and frequent markers; no whole-map clone is needed.
    newest: ScanTails,
    commit_epoch: u64,
    records: u64,
    record_limit: Option<u64>,
    /// Where the last record the walk accepted physically ends, resident or
    /// not.
    ///
    /// The fourth thing derived from a filtered list, and the one that did not
    /// get this treatment until now. `open_readonly` used to bind its snapshot
    /// to the last *resident* entry's end, so under a markerless policy that
    /// ends on a non-resident block the snapshot stopped before every record of
    /// that block — not merely before the tail. `block_chain` is the published
    /// way to reach a non-resident block and it walks through the snapshot, so
    /// the whole chain became unreachable through a read-only handle.
    ///
    /// It is deliberately NOT `file.len()?`: a torn trailing record
    /// must still leave the snapshot at the end of the last *complete* record,
    /// which is a fact only the scan has.
    pub(super) physical_end: Option<u64>,
    /// The same, as of the newest commit marker.
    ///
    /// A marker format discards everything after that marker, and a read-only
    /// handle must not expose records a writer open would delete. Uncommitted
    /// non-resident records past the marker are dropped with it, which is what
    /// stops this from becoming "the physical end of the file".
    pub(super) physical_end_at_commit: Option<u64>,
    /// Resident records before where this scan started, when it started at an
    /// anchor's summary rather than at the log start. The scan buffer holds
    /// only the records after it.
    pub(super) base_records: usize,
    /// The segment cursor the anchor's summary carried, for when no segment
    /// record follows the anchor.
    pub(super) base_segment: Option<(u64, u64)>,
}
