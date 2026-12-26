// File header extensions and the header tails region.

// Included by `header_codec.rs`, whose module it shares.

/// The extension region a stream writer creates: the spec's own, plus the
/// `VPUB` published-end block when the spec does not already carry it. A
/// stream writer moves it after each durable sync; it is the boundary stream
/// recovery verifies the sync-marker chain onward from. Files created by a
/// native handle of the same format are unchanged, byte for byte.
pub(crate) fn stream_file_header_extensions(spec: FormatSpec) -> Result<Vec<u8>> {
    let mut payload = file_header_extensions(spec)?;
    if !crate::published_end::applies_to(spec) {
        payload.extend_from_slice(PUBLISHED_END_MAGIC);
        payload.extend_from_slice(&crate::width::small32(PUBLISHED_END_PAYLOAD_LEN).to_le_bytes());
        payload.extend_from_slice(&crate::published_end::empty_payload());
    }
    Ok(payload)
}

pub(crate) fn file_header_extensions(spec: FormatSpec) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    if let Some(compression) = variable_compression(spec)
        && compression.header_mode == CompressionHeaderMode::FileExplicit
    {
        payload.extend_from_slice(FILE_COMPRESSION_MAGIC);
        payload.push(FILE_COMPRESSION_VERSION);
        payload.push(compression_algorithm_byte(compression.algorithm));
        payload.push(compression_level_kind_byte(compression.level));
        payload.push(u8::from(compression.only_if_smaller));
        payload.extend_from_slice(&compression_level_exact(compression.level).to_le_bytes());
        payload.extend_from_slice(&compression.min_uncompressed_len.to_le_bytes());
        payload.extend_from_slice(&compression.max_uncompressed_len.to_le_bytes());
    }
    if spec.index_policy.header_tails {
        payload.extend_from_slice(&encode_cold_header_tails_region(spec)?);
    }
    if spec.liveness_policy == LivenessPolicy::FooterFlags {
        payload.extend_from_slice(&encode_liveness_block(0));
    }
    // Appended last, so every format that declares no region produces exactly
    // the bytes it produced before this existed.
    if spec.header_slots.is_declared() {
        payload.extend_from_slice(&encode_empty_header_slots_region(spec)?);
    }
    // The published end, last of all, for formats whose records become
    // visible at commit markers: a durable commit's marker must not be
    // adopted before its barrier returns. Under the other policies a record
    // is visible once written, by contract, so nothing waits on a barrier. A
    // file without the block (written before it existed) is read to its end,
    // as it always was.
    if crate::published_end::applies_to(spec) {
        payload.extend_from_slice(PUBLISHED_END_MAGIC);
        payload.extend_from_slice(&crate::width::small32(PUBLISHED_END_PAYLOAD_LEN).to_le_bytes());
        payload.extend_from_slice(&crate::published_end::empty_payload());
    }
    Ok(payload)
}

/// How many `(block_id, tail_offset)` entries one slot holds.
///
/// Fixed by the declaration, because the region's length is fixed at create and
/// the block set is fixed at compile time. This is the only reason the region
/// can be a constant-length in-place write at all.
pub(super) fn header_tails_capacity(spec: FormatSpec) -> usize {
    spec.blocks.len() + HEADER_TAILS_RESERVED_ENTRIES
}

pub(super) fn header_tails_slot_len(capacity: usize) -> Option<usize> {
    capacity
        .checked_mul(HEADER_TAILS_ENTRY_LEN)?
        .checked_add(HEADER_TAILS_SLOT_HEADER_LEN)?
        .checked_add(HEADER_TAILS_SLOT_TRAILER_LEN)
}

/// The framed length of the `VBTT` block a spec would write, or zero for a spec
/// that declares no region.
///
/// **One derivation, and the layout plan is the third consumer.** The encoder
/// below produces the region and the bound above refuses an over-large one;
/// `native_layout`'s published plan has to report the same number, because
/// `FormatSpec::effective_layout` is where a tool outside this crate learns
/// where the file header ends and the first record begins. Deriving it twice is
/// what let the plan describe a header short by the whole region.
///
/// Saturating rather than fallible, because the plan is infallible and a
/// saturated length is honest where a zero would read as "there is no region".
/// A spec that would saturate is refused at create by the encoder, which does
/// the same arithmetic checked.
pub(crate) fn header_tails_region_len(spec: FormatSpec) -> u64 {
    if !spec.index_policy.header_tails {
        return 0;
    }
    let capacity = header_tails_capacity(spec) as u64;
    let slot = capacity
        .saturating_mul(HEADER_TAILS_ENTRY_LEN as u64)
        .saturating_add(HEADER_TAILS_SLOT_HEADER_LEN as u64)
        .saturating_add(HEADER_TAILS_SLOT_TRAILER_LEN as u64);
    slot.saturating_mul(HEADER_TAILS_SLOTS as u64)
        .saturating_add(HEADER_TAILS_BLOCK_FRAMING_LEN as u64)
}

/// The whole `VBTT` block a spec would write, framing included, with both slots
/// cold.
///
/// A cold slot is framed and checksummed but claims nothing: `count` is zero, so
/// a reader that adopts it learns no tail and falls back exactly as it would for
/// a file with no region at all. That is what create writes, and what a
/// `replace_*` writes into the new file, because in both cases every recorded
/// offset would be a lie.
pub(super) fn encode_cold_header_tails_region(spec: FormatSpec) -> Result<Vec<u8>> {
    let capacity = header_tails_capacity(spec);
    let framed_len = usize::try_from(header_tails_region_len(spec))
        .map_err(|_| Error::InvalidFormatSpec("header_tails region length overflows"))?;
    // The region shares the extension budget with every other block, so the
    // check is against the whole region's framed length, not the payload. The
    // budget is 64 KiB unless the format declared `limits { header_extension }`.
    if header_tails_region_len(spec) > spec.read_limits.effective_max_file_header_extension_len() {
        return Err(Error::InvalidFormatSpec(
            "header_tails region exceeds the file-header extension limit; the format declares too many blocks",
        ));
    }
    let slot_len = header_tails_slot_len(capacity).ok_or(Error::InvalidFormatSpec(
        "header_tails region length overflows",
    ))?;
    let payload_len = framed_len - HEADER_TAILS_BLOCK_FRAMING_LEN;
    debug_assert_eq!(payload_len, slot_len * HEADER_TAILS_SLOTS);
    let payload_len_u32 = u32::try_from(payload_len)
        .map_err(|_| Error::InvalidFormatSpec("header_tails region length overflows"))?;

    let mut region = Vec::new();
    region
        .try_reserve_exact(framed_len)
        .map_err(|_| Error::AllocationFailed {
            resource: "header tail region",
            requested: framed_len as u64,
        })?;
    region.extend_from_slice(HEADER_TAILS_MAGIC);
    region.extend_from_slice(&payload_len_u32.to_le_bytes());
    for _ in 0..HEADER_TAILS_SLOTS {
        region.extend_from_slice(&encode_header_tails_slot(capacity, 0, 0, &[])?);
    }
    debug_assert_eq!(region.len(), framed_len);
    Ok(region)
}

/// One slot's bytes, exactly `header_tails_slot_len(capacity)` long.
///
/// `count = 0` is what a slot claims when it has nothing to say, and it covers
/// two cases that must not be told apart by a reader: the cold slot create
/// writes, and a table that does not fit the capacity fixed at create. The
/// second sets [`HEADER_TAILS_FLAG_OVERFLOW`] so the file records *why*, but it
/// still claims nothing — a partial table is one a reader would believe.
pub(super) fn encode_header_tails_slot(
    capacity: usize,
    generation: u64,
    commit_offset: u64,
    tails: &[(u32, u64)],
) -> Result<Vec<u8>> {
    let slot_len = header_tails_slot_len(capacity).ok_or(Error::InvalidFormatSpec(
        "header_tails region length overflows",
    ))?;
    let capacity_u32 = u32::try_from(capacity)
        .map_err(|_| Error::InvalidFormatSpec("header_tails region length overflows"))?;
    let overflow = tails.len() > capacity;
    let (flags, count) = if overflow {
        (HEADER_TAILS_FLAG_OVERFLOW, 0u32)
    } else {
        // `tails.len() <= capacity`, which fits u32 (checked above).
        (0u16, u32::try_from(tails.len()).unwrap_or(capacity_u32))
    };
    let mut slot = Vec::new();
    slot.try_reserve_exact(slot_len)
        .map_err(|_| Error::AllocationFailed {
            resource: "header tail slot",
            requested: slot_len as u64,
        })?;
    slot.extend_from_slice(&HEADER_TAILS_VERSION.to_le_bytes());
    slot.extend_from_slice(&flags.to_le_bytes());
    slot.extend_from_slice(&capacity_u32.to_le_bytes());
    slot.extend_from_slice(&count.to_le_bytes());
    slot.extend_from_slice(&generation.to_le_bytes());
    slot.extend_from_slice(&commit_offset.to_le_bytes());
    if !overflow {
        for (block_id, offset) in tails {
            slot.extend_from_slice(&block_id.to_le_bytes());
            slot.extend_from_slice(&offset.to_le_bytes());
        }
    }
    // The unused entries are zeroed rather than left over from the slot this
    // one replaces: the region is overwritten in place, so anything not written
    // here is the *previous* generation's bytes, and a reader that mis-read
    // `count` would find a plausible table behind it.
    slot.resize(slot_len - HEADER_TAILS_SLOT_TRAILER_LEN, 0);
    let checksum = crc32_bytes(&slot)?;
    slot.extend_from_slice(&checksum.to_le_bytes());
    debug_assert_eq!(slot.len(), slot_len);
    Ok(slot)
}

/// One block of the file-header extension region.
pub(super) struct HeaderExtensionBlock<'a> {
    pub(super) magic: [u8; 4],
    /// Where the block starts within the region, so a caller that has to
    /// *replace* one can address it without re-deriving the framing.
    pub(super) offset: usize,
    /// The block's bytes *including* its magic and any length prefix, so a
    /// known block is compared against what this spec would write without
    /// re-encoding the framing.
    pub(super) encoded: &'a [u8],
}

/// Whether this build decodes a block, as opposed to stepping over it.
///
/// The whole point of the walk: a magic that is not on this list is skipped,
/// so a file carrying a block from a later release still opens here.
pub(super) fn is_known_header_extension_magic(magic: &[u8; 4]) -> bool {
    magic == FILE_COMPRESSION_MAGIC
        || magic == HEADER_TAILS_MAGIC
        || magic == LIVENESS_MAGIC
        || magic == HEADER_SLOTS_MAGIC
        || magic == PUBLISHED_END_MAGIC
}

/// Whether the file is allowed to disagree with this spec about the block's
/// *contents*.
///
/// Every other known block is compared byte for byte, which is what makes a
/// header a fixed description of the file. `VBTT` cannot be: its whole purpose
/// is to be rewritten as the file grows, so a file open five commits later
/// legitimately carries bytes no spec would produce. Its framing — magic,
/// declared length, position — is still compared, so a region that changed size
/// or vanished is still refused.
///
/// The cost is real and worth writing down: these files never take the
/// `expected == extensions` fast path in [`validate_file_header_extensions`],
/// so every open walks the block list. It is a walk over a handful of blocks in
/// a region under 64 KiB, once per open.
/// The liveness block, framed, with its checksum.
///
/// Self-checking for the same reason the header-tail slot is: this is written
/// in place while unlocked readers may be reading it, Windows offers no atomic
/// regular-file write, and a torn one must read as "I cannot tell" rather than
/// as a value. A torn block is treated as dirty — the conservative direction,
/// because it makes recovery run when it might not have been needed rather than
/// skip when it was.
pub(super) fn encode_liveness_block(flags: u16) -> [u8; 8 + LIVENESS_PAYLOAD_LEN] {
    let mut block = [0u8; 8 + LIVENESS_PAYLOAD_LEN];
    block[..4].copy_from_slice(LIVENESS_MAGIC);
    block[4..8].copy_from_slice(&crate::width::small32(LIVENESS_PAYLOAD_LEN).to_le_bytes());
    block[8..10].copy_from_slice(&LIVENESS_BLOCK_VERSION.to_le_bytes());
    block[10..12].copy_from_slice(&flags.to_le_bytes());
    let checksum = liveness_checksum(&block[8..12]);
    block[12..16].copy_from_slice(&checksum.to_le_bytes());
    block
}

/// Not selected by the format's integrity policy, unlike the record checksums.
///
/// Four bytes of header, written once per writer open and once per release, is
/// not a place where a checksum is a cost worth declaring away — and the thing
/// it protects is a *recovery decision*, which a format that declared no
/// integrity policy needs just as much as one that did.
pub(super) fn liveness_checksum(bytes: &[u8]) -> u32 {
    let mut hash = 2_166_136_261u32;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash
}

/// The liveness flags a file carries, or `None` if it carries no such block.
///
/// `Some(DIRTY)` for a torn or otherwise unreadable payload, deliberately: an
/// unreadable mark is not evidence of a clean release.
pub(super) fn decode_liveness_flags(header_len: u64, extensions: &[u8]) -> Result<Option<u16>> {
    let Some(extent) = mutable_header_block_extent(header_len, extensions, LIVENESS_MAGIC)? else {
        return Ok(None);
    };
    let start = extent.payload_in_extensions;
    let Some(payload) = extensions.get(start..start + LIVENESS_PAYLOAD_LEN) else {
        return Ok(Some(LIVENESS_FLAG_DIRTY));
    };
    let version = u16::from_le_bytes([payload[0], payload[1]]);
    let flags = u16::from_le_bytes([payload[2], payload[3]]);
    let stored = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    if version != LIVENESS_BLOCK_VERSION || stored != liveness_checksum(&payload[..4]) {
        return Ok(Some(LIVENESS_FLAG_DIRTY));
    }
    Ok(Some(flags))
}

/// The editable header region: magic, framing, and the entry directory.
///
/// `magic "VHSL" | len u32` then
/// `version u16 | flags u16 | capacity u32 | used u32 | checksum u32`
/// followed by `capacity` bytes of entries and zero padding. `used` says how
/// many of those bytes the entries occupy; everything past it is zero.
///
/// One entry is `block_id u32 | block_version u16 | reserved u16 | len u32`
/// then `len` payload bytes. Ids appear at most once — a second write of the
/// same block replaces the first rather than appending, which is what keeps a
/// fixed region from filling up under repeated edits.
pub(super) const HEADER_SLOTS_MAGIC: &[u8; 4] = b"VHSL";
pub(super) const HEADER_SLOTS_VERSION: u16 = 1;
/// The region is sealed: its checksum is written and it accepts no more writes.
pub(super) const HEADER_SLOTS_FLAG_SEALED: u16 = 0x0001;
/// Every flag this version defines. A region setting one outside this set was
/// written by something that means more by it than this build knows, and is
/// refused rather than half-understood — the same posture the digest takes.
pub(super) const HEADER_SLOTS_FLAGS_KNOWN: u16 = HEADER_SLOTS_FLAG_SEALED;
pub(super) const HEADER_SLOT_ENTRY_HEADER_LEN: usize = 4 + 2 + 2 + 4;
