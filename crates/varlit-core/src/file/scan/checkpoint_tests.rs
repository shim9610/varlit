// Test-only decoding and validation of index checkpoints.

// Included by `scan.rs`, whose module it shares.

#[cfg(test)]
#[derive(Debug)]
pub(super) struct IndexCheckpoint {
    pub(super) covered_offset: u64,
    pub(super) entries: Vec<RecordIndexEntry>,
}

#[cfg(test)]
pub(super) fn decode_index_checkpoint(
    spec: FormatSpec,
    payload: &[u8],
    file_len: u64,
) -> Result<IndexCheckpoint> {
    const PREFIX_LEN: usize = 4 + 2 + 8 + 8;
    const ENTRY_LEN_V1: usize = 4 + 2 + 2 + 8 + 8 + 8 + 8 + 4;
    const ENTRY_LEN_V2: usize = ENTRY_LEN_V1 + 4;
    const ENTRY_LEN_V3: usize = ENTRY_LEN_V2 + 8 + 8 + 8 + 1;
    if payload.len() < PREFIX_LEN || &payload[..4] != INDEX_CHECKPOINT_MAGIC {
        return Err(Error::InvalidIndexCheckpoint);
    }
    let mut version = [0; 2];
    version.copy_from_slice(&payload[4..6]);
    let checkpoint_version = u16::from_le_bytes(version);
    if checkpoint_version == 0 || checkpoint_version > INDEX_CHECKPOINT_VERSION {
        return Err(Error::InvalidIndexCheckpoint);
    }
    let entry_len = match checkpoint_version {
        1 => ENTRY_LEN_V1,
        2 => ENTRY_LEN_V2,
        3 => ENTRY_LEN_V3,
        _ => return Err(Error::InvalidIndexCheckpoint),
    };
    let mut covered_offset = [0; 8];
    covered_offset.copy_from_slice(&payload[6..14]);
    let covered_offset = u64::from_le_bytes(covered_offset);
    let mut count = [0; 8];
    count.copy_from_slice(&payload[14..22]);
    let count = u64::from_le_bytes(count);
    spec.read_limits.check(ReadLimitKey::Records, count)?;
    let count_usize = usize::try_from(count).map_err(|_| Error::LengthOverflow { value: count })?;
    let resident_bytes = index_bytes_for_count(count_usize)?;
    spec.read_limits
        .check(ReadLimitKey::IndexBytes, resident_bytes)?;
    let expected_len = PREFIX_LEN
        .checked_add(
            count_usize
                .checked_mul(entry_len)
                .ok_or(Error::InvalidIndexCheckpoint)?,
        )
        .ok_or(Error::InvalidIndexCheckpoint)?;
    if payload.len() != expected_len {
        return Err(Error::InvalidIndexCheckpoint);
    }

    let mut position = PREFIX_LEN;
    for _ in 0..count_usize {
        let entry =
            read_index_entry_payload(&payload[position..position + entry_len], checkpoint_version);
        if entry.checked_physical_end()? > file_len {
            return Err(Error::InvalidIndexCheckpoint);
        }
        position += entry_len;
    }

    let mut entries = Vec::new();
    entries
        .try_reserve_exact(count_usize)
        .map_err(|_| Error::AllocationFailed {
            resource: "checkpoint index",
            requested: resident_bytes,
        })?;
    let mut position = PREFIX_LEN;
    for _ in 0..count_usize {
        entries.push(read_index_entry_payload(
            &payload[position..position + entry_len],
            checkpoint_version,
        ));
        position += entry_len;
    }
    Ok(IndexCheckpoint {
        covered_offset,
        entries,
    })
}

/// Bytes of an index checkpoint payload that precede its entry array.
pub(super) const INDEX_CHECKPOINT_PREFIX_LEN: u64 = 4 + 2 + 8 + 8;

/// Runs the two ceilings an index checkpoint declares, from its prefix alone.
///
/// This replaces reading the whole payload and decoding it. `inspect_index_
/// checkpoint` did exactly that on every checkpoint record an open walked past
/// — and then dropped the result on the floor (`let _ = validate_index_
/// checkpoint(...)`), so the entire read, allocation and decode existed to
/// raise `LimitExceeded` from two fields. A checkpoint payload IS the index as
/// of its own position, and checkpoints are geometrically spaced, so that was
/// O(N) entries read and discarded per open of a `checkpoint_on_flush` format.
///
/// `count` sits at bytes 14..22, so the ceilings are decided by 22 bytes. The
/// errors raised are the same ones from the same fields.
pub(super) fn check_index_checkpoint_limits(spec: FormatSpec, prefix: &[u8]) -> Result<()> {
    check_index_checkpoint_limits_for(spec, prefix, true)
}
pub(super) fn check_index_checkpoint_limits_for(
    spec: FormatSpec,
    prefix: &[u8],
    materialize: bool,
) -> Result<()> {
    let prefix_len = crate::width::small(INDEX_CHECKPOINT_PREFIX_LEN);
    if prefix.len() < prefix_len || &prefix[..4] != INDEX_CHECKPOINT_MAGIC {
        // Not a checkpoint this build understands. `decode_index_checkpoint`
        // answered the same shape with a non-limit error, which the caller
        // swallowed, so there is nothing to raise here either.
        return Ok(());
    }
    let mut version = [0; 2];
    version.copy_from_slice(&prefix[4..6]);
    if !(1..=INDEX_CHECKPOINT_VERSION).contains(&u16::from_le_bytes(version)) {
        return Ok(());
    }
    let mut count = [0; 8];
    count.copy_from_slice(&prefix[14..22]);
    let count = u64::from_le_bytes(count);
    spec.read_limits.check(ReadLimitKey::Records, count)?;
    if !materialize {
        return Ok(());
    }
    let count_usize = usize::try_from(count).map_err(|_| Error::LengthOverflow { value: count })?;
    spec.read_limits.check(
        ReadLimitKey::IndexBytes,
        index_bytes_for_count(count_usize)?,
    )
}

pub(super) fn read_index_entry_payload(
    payload: &[u8],
    checkpoint_version: u16,
) -> RecordIndexEntry {
    let mut u32_buf = [0; 4];
    let mut u16_buf = [0; 2];
    let mut u64_buf = [0; 8];

    u32_buf.copy_from_slice(&payload[0..4]);
    let block_id = u32::from_le_bytes(u32_buf);
    u16_buf.copy_from_slice(&payload[4..6]);
    let block_version = u16::from_le_bytes(u16_buf);
    u16_buf.copy_from_slice(&payload[6..8]);
    let flags = u16::from_le_bytes(u16_buf);
    u64_buf.copy_from_slice(&payload[8..16]);
    let sequence = u64::from_le_bytes(u64_buf);
    u64_buf.copy_from_slice(&payload[16..24]);
    let record_offset = u64::from_le_bytes(u64_buf);
    u64_buf.copy_from_slice(&payload[24..32]);
    let payload_offset = u64::from_le_bytes(u64_buf);
    u64_buf.copy_from_slice(&payload[32..40]);
    let payload_len = u64::from_le_bytes(u64_buf);
    u32_buf.copy_from_slice(&payload[40..44]);
    let checksum = u32::from_le_bytes(u32_buf);
    let uncompressed_len_hint = if checkpoint_version >= 2 {
        u32_buf.copy_from_slice(&payload[44..48]);
        u32::from_le_bytes(u32_buf)
    } else {
        0
    };
    let (footer_offset, prev_same_block_offset, prev_same_key_offset, committed) =
        if checkpoint_version >= 3 {
            u64_buf.copy_from_slice(&payload[48..56]);
            let footer_offset = nonzero_offset(u64::from_le_bytes(u64_buf));
            u64_buf.copy_from_slice(&payload[56..64]);
            let prev_same_block_offset = nonzero_offset(u64::from_le_bytes(u64_buf));
            u64_buf.copy_from_slice(&payload[64..72]);
            let prev_same_key_offset = nonzero_offset(u64::from_le_bytes(u64_buf));
            let committed = payload[72] != 0;
            (
                footer_offset,
                prev_same_block_offset,
                prev_same_key_offset,
                committed,
            )
        } else {
            (None, None, None, true)
        };

    RecordIndexEntry {
        block_id,
        block_version,
        flags,
        sequence,
        record_offset,
        payload_offset,
        payload_len,
        checksum,
        uncompressed_len_hint,
        footer_offset,
        prev_same_block_offset,
        prev_same_key_offset,
        // Index-checkpoint entries do not carry the word. That is deliberate
        // rather than an omission: the checkpoint is written once, and the
        // whole point of this field is that it changes afterwards, so a copy
        // stored there could only ever go stale. The record's own footer is the
        // authority, and `fault_record_entry` reads it from there.
        mutable_flags: 0,
        committed,
    }
}

#[cfg(test)]
pub(super) fn validate_index_checkpoint<'a>(
    header_len: u64,
    file_len: u64,
    checkpoint_record: &RecordIndexEntry,
    checkpoint: &IndexCheckpoint,
    observed_prefix_len: usize,
    observed_prefix: impl Iterator<Item = &'a RecordIndexEntry>,
) -> Result<()> {
    if checkpoint.covered_offset != checkpoint_record.record_offset
        || checkpoint.covered_offset < header_len
        || checkpoint.covered_offset > file_len
    {
        return Err(Error::InvalidIndexCheckpoint);
    }
    if checkpoint.entries.len() != observed_prefix_len
        || !checkpoint.entries.iter().zip(observed_prefix).all(
            |(checkpoint_entry, observed_entry)| {
                record_headers_match(checkpoint_entry, observed_entry)
            },
        )
    {
        return Err(Error::InvalidIndexCheckpoint);
    }

    // The records a checkpoint covers are contiguous, because the append log
    // is. `<` accepted a *gap* between one record's end and the next record's
    // start, so a one-entry checkpoint could claim `covered_offset` far past
    // the record it listed and validate: every record in between is on disk,
    // absent from the checkpoint, and therefore absent from `index_entries()`
    // and from every typed read. `!=` is the check that was meant, and the
    // terminal equality below closes the same hole at the far end - without it
    // the gap simply moves to after the last entry.
    let mut previous_offset = header_len;
    for entry in &checkpoint.entries {
        let expected_payload_offset = entry
            .record_offset
            .checked_add(RECORD_HEADER_LEN)
            .ok_or(Error::InvalidIndexCheckpoint)?;
        if entry.record_offset < header_len
            || entry.record_offset != previous_offset
            || entry.payload_offset != expected_payload_offset
            || entry.record_offset == checkpoint_record.record_offset
        {
            return Err(Error::InvalidIndexCheckpoint);
        }
        let physical_end = entry
            .checked_physical_end()
            .map_err(|_| Error::InvalidIndexCheckpoint)?;
        if physical_end > checkpoint.covered_offset || physical_end > file_len {
            return Err(Error::InvalidIndexCheckpoint);
        }
        previous_offset = physical_end;
    }
    if previous_offset != checkpoint.covered_offset {
        return Err(Error::InvalidIndexCheckpoint);
    }
    Ok(())
}

pub(super) fn record_headers_match(left: &RecordIndexEntry, right: &RecordIndexEntry) -> bool {
    left.block_id == right.block_id
        && left.block_version == right.block_version
        && left.flags == right.flags
        && left.sequence == right.sequence
        && left.record_offset == right.record_offset
        && left.payload_offset == right.payload_offset
        && left.payload_len == right.payload_len
        && left.checksum == right.checksum
        && left.uncompressed_len_hint == right.uncompressed_len_hint
        && left.footer_offset == right.footer_offset
        && left.prev_same_block_offset == right.prev_same_block_offset
        && left.prev_same_key_offset == right.prev_same_key_offset
        && left.committed == right.committed
}
