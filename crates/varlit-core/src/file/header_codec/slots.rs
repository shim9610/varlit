// Header slots: their checksum, decoding and the published end they record.

// Included by `header_codec.rs`, whose module it shares.

/// The region's checksum, and why it is not a crc32.
///
/// `crc32fast` is behind the `integrity` feature, and putting the region's
/// checksum behind it too would make [`HeaderSlotIntegrity::Rolling`] and
/// [`HeaderSlotIntegrity::Sealed`] silently do nothing in a default build —
/// a declared policy that is inert is exactly what "capabilities are options"
/// forbids. So this is an FNV-1a 32 written by hand, for the same reason and
/// by the same precedent as the liveness block's.
pub(super) fn header_slots_checksum(bytes: &[u8]) -> u32 {
    header_slots_checksum_continue(2_166_136_261, bytes)
}

fn header_slots_checksum_continue(mut hash: u32, bytes: &[u8]) -> u32 {
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash
}

/// A decoded view of the region's payload, borrowed from the header bytes.
pub(super) struct HeaderSlotsView<'a> {
    pub(super) flags: u16,
    pub(super) used: usize,
    pub(super) checksum: u32,
    /// The `capacity` bytes that hold the entries, padding included.
    pub(super) entries: &'a [u8],
}

impl HeaderSlotsView<'_> {
    pub(super) fn is_sealed(&self) -> bool {
        self.flags & HEADER_SLOTS_FLAG_SEALED != 0
    }

    /// What the checksum should be: everything in the payload except the four
    /// bytes holding the checksum itself.
    pub(super) fn expected_checksum(&self, capacity: u32) -> u32 {
        // Decoding refused a `used` above the capacity, a u32.
        let used = u32::try_from(self.used).unwrap_or(capacity);
        let prefix = header_slots_prefix(self.flags, capacity, used);
        header_slots_checksum_continue(header_slots_checksum(&prefix), self.entries)
    }
}

fn header_slots_prefix(flags: u16, capacity: u32, used: u32) -> [u8; 12] {
    let mut prefix = [0; 12];
    prefix[..2].copy_from_slice(&HEADER_SLOTS_VERSION.to_le_bytes());
    prefix[2..4].copy_from_slice(&flags.to_le_bytes());
    prefix[4..8].copy_from_slice(&capacity.to_le_bytes());
    prefix[8..12].copy_from_slice(&used.to_le_bytes());
    prefix
}

/// Frames the region's payload, or says why these bytes are not one.
///
/// Every field is checked against the declaration rather than trusted: a
/// capacity that disagrees with the spec means the file was written by a
/// different declaration, and a `used` past the capacity is a corrupt region
/// rather than a large one.
pub(super) fn decode_header_slots(spec: FormatSpec, payload: &[u8]) -> Result<HeaderSlotsView<'_>> {
    let capacity = spec.header_slots.capacity as usize;
    let prefix = crate::width::small(crate::format::HEADER_SLOTS_PREFIX_LEN);
    if payload.len() != prefix + capacity {
        return Err(Error::InvalidCompressionHeader);
    }
    let version = u16::from_le_bytes([payload[0], payload[1]]);
    if version != HEADER_SLOTS_VERSION {
        return Err(Error::InvalidCompressionHeader);
    }
    let flags = u16::from_le_bytes([payload[2], payload[3]]);
    if flags & !HEADER_SLOTS_FLAGS_KNOWN != 0 {
        return Err(Error::InvalidCompressionHeader);
    }
    let stored_capacity = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    if stored_capacity as usize != capacity {
        return Err(Error::InvalidCompressionHeader);
    }
    let used = u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]) as usize;
    if used > capacity {
        return Err(Error::InvalidCompressionHeader);
    }
    let checksum = u32::from_le_bytes([payload[12], payload[13], payload[14], payload[15]]);
    Ok(HeaderSlotsView {
        flags,
        used,
        checksum,
        entries: &payload[prefix..prefix + capacity],
    })
}

/// Walks the entries, handing each one to `visit` as
/// `(block_id, block_version, payload)`.
///
/// Stops at `used`; the padding past it is never framed. A truncated or
/// overrunning entry is refused rather than skipped, because a region that
/// cannot be walked is corrupt and answering from half of it would be worse
/// than saying so.
pub(super) fn walk_header_slot_entries<'a>(
    spec: &FormatSpec,
    entries: &'a [u8],
    used: usize,
    mut visit: impl FnMut(u32, u16, &'a [u8]) -> Result<()>,
) -> Result<()> {
    let mut offset = 0usize;
    let mut inline_seen = 0u64;
    let mut extra_seen = Vec::<u64>::new();
    while offset < used {
        let rest = used - offset;
        if rest < HEADER_SLOT_ENTRY_HEADER_LEN {
            return Err(Error::InvalidCompressionHeader);
        }
        let head = &entries[offset..offset + HEADER_SLOT_ENTRY_HEADER_LEN];
        let block_id = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        let ids = spec.header_slots.blocks;
        // Dense declarations allow a direct candidate, regardless of the order
        // of stored entries. Verify the candidate against the actual schema;
        // sparse/unordered declarations retain the general membership search.
        let position = if let [only] = ids {
            (*only == block_id).then_some(0)
        } else {
            let candidate = ids
                .first()
                .map(|first| block_id.wrapping_sub(*first) as usize);
            candidate
                .filter(|&at| ids.get(at) == Some(&block_id))
                .or_else(|| ids.iter().position(|id| *id == block_id))
        }
        .ok_or(Error::InvalidCanonicalEncoding(
            "undeclared header slot block",
        ))?;
        let word = if position < 64 {
            &mut inline_seen
        } else {
            if extra_seen.is_empty() {
                let words = (spec.header_slots.blocks.len() - 64).div_ceil(64);
                let bytes = (words as u64)
                    .checked_mul(8)
                    .ok_or(Error::InvalidCompressionHeader)?;
                spec.read_limits
                    .check(ReadLimitKey::MaterializedBytes, bytes)?;
                extra_seen
                    .try_reserve_exact(words)
                    .map_err(|_| Error::AllocationFailed {
                        resource: "header slot membership",
                        requested: bytes,
                    })?;
                extra_seen.resize(words, 0);
            }
            &mut extra_seen[position / 64 - 1]
        };
        let bit = 1u64 << (position % 64);
        if *word & bit != 0 {
            return Err(Error::InvalidCanonicalEncoding(
                "duplicate header slot block",
            ));
        }
        *word |= bit;
        let block_version = u16::from_le_bytes([head[4], head[5]]);
        let reserved = u16::from_le_bytes([head[6], head[7]]);
        if reserved != 0 {
            return Err(Error::InvalidCompressionHeader);
        }
        let len = u32::from_le_bytes([head[8], head[9], head[10], head[11]]) as usize;
        let start = offset + HEADER_SLOT_ENTRY_HEADER_LEN;
        let end = start
            .checked_add(len)
            .ok_or(Error::InvalidCompressionHeader)?;
        if end > used {
            return Err(Error::InvalidCompressionHeader);
        }
        visit(block_id, block_version, &entries[start..end])?;
        offset = end;
    }
    Ok(())
}

/// The empty region a create writes: framed, zero entries, and unsealed.
pub(super) fn encode_empty_header_slots_region(spec: FormatSpec) -> Result<Vec<u8>> {
    let framed = crate::format::header_slots_region_len(spec);
    let framed_len = usize::try_from(framed)
        .map_err(|_| Error::InvalidFormatSpec("header_slots region length overflows"))?;
    let payload_len =
        framed_len - crate::width::small(crate::format::HEADER_SLOTS_BLOCK_FRAMING_LEN);
    let payload_len_u32 = u32::try_from(payload_len)
        .map_err(|_| Error::InvalidFormatSpec("header_slots region length overflows"))?;
    let mut region = Vec::new();
    region
        .try_reserve_exact(framed_len)
        .map_err(|_| Error::AllocationFailed {
            resource: "header slots region",
            requested: framed,
        })?;
    region.extend_from_slice(HEADER_SLOTS_MAGIC);
    region.extend_from_slice(&payload_len_u32.to_le_bytes());
    let prefix = header_slots_prefix(0, spec.header_slots.capacity, 0);
    region.extend_from_slice(&prefix);
    region.resize(framed_len, 0);
    let checksum = header_slots_checksum_continue(header_slots_checksum(&prefix), &region[24..]);
    region[20..24].copy_from_slice(&checksum.to_le_bytes());
    debug_assert_eq!(region.len(), framed_len);
    Ok(region)
}

/// Serializes the payload for a region holding `entries` (already padded to the
/// declared capacity), sealing it if asked.
///
/// The checksum is written for every policy and only *checked* for some: a
/// region that later turns its policy up should not have to be rewritten to
/// become verifiable, and writing it costs one pass over bytes already in hand.
pub(super) fn encode_header_slots_payload(
    spec: FormatSpec,
    used: usize,
    entries: &[u8],
    sealed: bool,
) -> Result<Vec<u8>> {
    let capacity = spec.header_slots.capacity as usize;
    if entries.len() != capacity {
        return Err(Error::InvalidFormatSpec("header_slots entry region length"));
    }
    let flags = if sealed { HEADER_SLOTS_FLAG_SEALED } else { 0 };
    let used_u32 =
        u32::try_from(used).map_err(|_| Error::InvalidFormatSpec("header_slots used overflows"))?;
    let capacity_u32 = u32::try_from(capacity)
        .map_err(|_| Error::InvalidFormatSpec("header_slots capacity overflows"))?;
    let covered = header_slots_prefix(flags, capacity_u32, used_u32);
    let checksum = header_slots_checksum_continue(header_slots_checksum(&covered), entries);

    let mut payload = Vec::new();
    let payload_len = crate::width::small(crate::format::HEADER_SLOTS_PREFIX_LEN) + capacity;
    payload
        .try_reserve_exact(payload_len)
        .map_err(|_| Error::AllocationFailed {
            resource: "header slots payload",
            requested: payload_len as u64,
        })?;
    payload.extend_from_slice(&covered);
    payload.extend_from_slice(&checksum.to_le_bytes());
    payload.extend_from_slice(entries);
    debug_assert_eq!(payload.len(), payload_len);
    Ok(payload)
}

pub(super) fn is_mutable_header_extension_magic(magic: &[u8; 4]) -> bool {
    magic == HEADER_TAILS_MAGIC
        || magic == LIVENESS_MAGIC
        || magic == HEADER_SLOTS_MAGIC
        || magic == PUBLISHED_END_MAGIC
}

/// Walk the extension region as a block sequence.
///
/// The framing is `magic[4] | len: u32 | payload[len]`, with one exception:
/// `VCHD` shipped before the framing existed and has no length prefix, so it is
/// identified by magic and its payload length is the constant above. Every
/// block added after this walk carries the prefix, which is what makes an
/// unknown one skippable.
///
/// A truncated block, a length that overruns the region, or a repeated magic is
/// refused — skipping an unknown block is forward compatibility, but a region
/// that cannot be framed at all is a corrupt header.
pub(super) fn parse_file_header_extension_blocks(
    region: &[u8],
) -> Result<Vec<HeaderExtensionBlock<'_>>> {
    let mut blocks: Vec<HeaderExtensionBlock<'_>> = Vec::new();
    let mut offset = 0usize;
    while offset < region.len() {
        let start = offset;
        let magic: [u8; 4] = region
            .get(offset..offset + 4)
            .ok_or(Error::InvalidCompressionHeader)?
            .try_into()
            .map_err(|_| Error::InvalidCompressionHeader)?;
        offset += 4;
        let payload_len = if &magic == FILE_COMPRESSION_MAGIC {
            FILE_COMPRESSION_PAYLOAD_LEN
        } else {
            let len: [u8; 4] = region
                .get(offset..offset + 4)
                .ok_or(Error::InvalidCompressionHeader)?
                .try_into()
                .map_err(|_| Error::InvalidCompressionHeader)?;
            offset += 4;
            usize::try_from(u32::from_le_bytes(len)).map_err(|_| Error::InvalidCompressionHeader)?
        };
        offset = offset
            .checked_add(payload_len)
            .ok_or(Error::InvalidCompressionHeader)?;
        if offset > region.len() {
            return Err(Error::InvalidCompressionHeader);
        }
        if blocks.iter().any(|block| block.magic == magic) {
            return Err(Error::InvalidCompressionHeader);
        }
        blocks.push(HeaderExtensionBlock {
            magic,
            offset: start,
            encoded: &region[start..offset],
        });
    }
    Ok(blocks)
}

/// Where the mutable extension block's payload lives, as a file offset.
///
/// One derivation for every caller that has to hit exactly these bytes, such
/// as the commit-time writer. Computing it twice is the shape of defect that
/// put a wrong extension length in the published layout plan.
///
/// `None` when the file carries no mutable block, which is every file whose
/// format does not declare `header_tails`.
pub(super) struct MutableHeaderExtent {
    /// Where the payload starts as a *file* offset, framing excluded: what the
    /// writer seeks to.
    pub(super) payload_offset: u64,
    /// The same payload's start *within the extension region*, for a caller
    /// holding the region rather than the file.
    pub(super) payload_in_extensions: usize,
    pub(super) payload_len: usize,
}

/// Every mutable block's extent, in the order they sit in the region.
///
/// There is more than one: the header-tail table and the liveness dirty bit.
/// A caller that excludes mutable bytes from an identity has to skip all of
/// them.
pub(super) fn mutable_header_block_extents(
    header_len: u64,
    extensions: &[u8],
) -> Result<Vec<([u8; 4], MutableHeaderExtent)>> {
    let mut found = Vec::new();
    if extensions.is_empty() {
        return Ok(found);
    }
    // The region sits at the end of the header, so its start is the header's
    // length less its own. Deriving it rather than recomputing the header
    // layout keeps this correct for a file whose region is longer than this
    // build would write - which is the whole point of skippable unknown blocks.
    let extension_len =
        u64::try_from(extensions.len()).map_err(|_| Error::InvalidCompressionHeader)?;
    let region_start = header_len
        .checked_sub(extension_len)
        .ok_or(Error::InvalidCompressionHeader)?;

    for block in parse_file_header_extension_blocks(extensions)? {
        if !is_mutable_header_extension_magic(&block.magic) {
            continue;
        }
        // Every mutable block carries the `magic | len: u32` framing; `VCHD` is
        // the one block that does not, and it is not mutable. Asserting it here
        // rather than assuming it keeps the arithmetic below honest if that
        // ever changes.
        debug_assert_ne!(&block.magic, FILE_COMPRESSION_MAGIC);
        let framing = HEADER_TAILS_BLOCK_FRAMING_LEN;
        let payload_len = block.encoded.len().saturating_sub(framing);
        let payload_in_extensions = block
            .offset
            .checked_add(framing)
            .ok_or(Error::InvalidCompressionHeader)?;
        let payload_offset = region_start
            .checked_add(
                u64::try_from(payload_in_extensions)
                    .map_err(|_| Error::InvalidCompressionHeader)?,
            )
            .ok_or(Error::InvalidCompressionHeader)?;
        found.push((
            block.magic,
            MutableHeaderExtent {
                payload_offset,
                payload_in_extensions,
                payload_len,
            },
        ));
    }
    Ok(found)
}

/// One named mutable block's extent, for a writer that needs to hit exactly it.
/// Header offset of the `VPUB` slots, when the file has a published end
/// block of this build's geometry.
pub(crate) fn published_end_slots_at(header_len: u64, extensions: &[u8]) -> Result<Option<u64>> {
    let Some(extent) = mutable_header_block_extent(header_len, extensions, PUBLISHED_END_MAGIC)?
    else {
        return Ok(None);
    };
    if extent.payload_len != PUBLISHED_END_PAYLOAD_LEN {
        return Ok(None);
    }
    // The version word is written once, when the file is created. A block of
    // this length and another version is not one whose slots this build can
    // read as a bound, and reading the file without the bound would show
    // records past it.
    let version = extensions
        .get(extent.payload_in_extensions..)
        .and_then(|payload| payload.get(..2))
        .map(|word| u16::from_le_bytes([word[0], word[1]]));
    if version != Some(crate::published_end::VERSION) {
        return Err(Error::InvalidCanonicalEncoding(
            "published end block of an unsupported version",
        ));
    }
    Ok(Some(
        extent.payload_offset + crate::published_end::SLOTS_AT as u64,
    ))
}

pub(super) fn mutable_header_block_extent(
    header_len: u64,
    extensions: &[u8],
    magic: &[u8; 4],
) -> Result<Option<MutableHeaderExtent>> {
    Ok(mutable_header_block_extents(header_len, extensions)?
        .into_iter()
        .find(|(found, _)| found == magic)
        .map(|(_, extent)| extent))
}

/// The extension region to write into the file a `replace_*` builds.
///
/// Everything the old file carried, including blocks this build does not know,
/// except that a mutable block is reset to cold. Copying `VBTT` forward would
/// publish a table of offsets measured against the *old* file, and
/// `replace_block` moves every record after the replaced one by a uniform
/// delta — so every entry in it would be wrong by that delta, and wrong in a
/// way that frames a real record at the wrong place rather than failing to
/// frame one. A cold table claims nothing and the next commit fills it.
///
/// The reset is length-preserving by construction: the cold region and the one
/// the file carries are both `encode_cold_header_tails_region`'s output for the
/// same spec, and a file whose region is a different length was refused at open.
///
/// The `VPUB` published end is reset too, to two blank slots (issue #197). The
/// handle's copy holds the slots as they were when it opened — the writer moves
/// the end in the file, not here — so carrying it forward would name an end
/// measured against the old file, and a crash between the rename and the
/// rebind (or before the rebind's slot write reached the disk) would leave
/// readers of the new generation stopped there, short of durable records. A
/// blank block bounds no reader: the new generation is complete and committed
/// when it is renamed into place, so reading it to its end is right, and the
/// rebind publishes its end as soon as it takes the file over.
pub(super) fn header_extensions_for_replacement(
    spec: FormatSpec,
    extensions: &[u8],
) -> Result<Vec<u8>> {
    if !spec.index_policy.header_tails {
        let mut out = extensions.to_vec();
        blank_published_end_slots(&mut out)?;
        return Ok(out);
    }
    let cold = encode_cold_header_tails_region(spec)?;
    let (offset, len) = {
        let blocks = parse_file_header_extension_blocks(extensions)?;
        let block = blocks
            .iter()
            .find(|block| &block.magic == HEADER_TAILS_MAGIC)
            .ok_or(Error::InvalidCompressionHeader)?;
        (block.offset, block.encoded.len())
    };
    if len != cold.len() {
        return Err(Error::InvalidCompressionHeader);
    }
    let mut out = extensions.to_vec();
    out.get_mut(offset..offset + len)
        .ok_or(Error::InvalidCompressionHeader)?
        .copy_from_slice(&cold);
    blank_published_end_slots(&mut out)?;
    Ok(out)
}

/// Zeroes the slots of the `VPUB` block in `extensions`, in place, when it has
/// this build's geometry and version; any other block is left as it is.
///
/// Walks the block framing the way [`parse_file_header_extension_blocks`]
/// does, without collecting the blocks: the region was validated at open.
fn blank_published_end_slots(extensions: &mut [u8]) -> Result<()> {
    let mut offset = 0usize;
    while offset < extensions.len() {
        let magic: [u8; 4] = extensions
            .get(offset..offset + 4)
            .ok_or(Error::InvalidCompressionHeader)?
            .try_into()
            .map_err(|_| Error::InvalidCompressionHeader)?;
        let (payload_at, payload_len) = if &magic == FILE_COMPRESSION_MAGIC {
            (offset + 4, FILE_COMPRESSION_PAYLOAD_LEN)
        } else {
            let len: [u8; 4] = extensions
                .get(offset + 4..offset + 8)
                .ok_or(Error::InvalidCompressionHeader)?
                .try_into()
                .map_err(|_| Error::InvalidCompressionHeader)?;
            let len = usize::try_from(u32::from_le_bytes(len))
                .map_err(|_| Error::InvalidCompressionHeader)?;
            (offset + 8, len)
        };
        let end = payload_at
            .checked_add(payload_len)
            .ok_or(Error::InvalidCompressionHeader)?;
        let payload = extensions
            .get_mut(payload_at..end)
            .ok_or(Error::InvalidCompressionHeader)?;
        if &magic == PUBLISHED_END_MAGIC
            && payload_len == PUBLISHED_END_PAYLOAD_LEN
            && payload.get(..2) == Some(&crate::published_end::VERSION.to_le_bytes()[..])
        {
            payload
                .get_mut(crate::published_end::SLOTS_AT..)
                .ok_or(Error::InvalidCompressionHeader)?
                .fill(0);
        }
        offset = end;
    }
    Ok(())
}

/// Judge the region a file carries against the one this spec would write.
///
/// A block this build knows must be present exactly when it is expected and
/// must match byte for byte; a block it does not know is stepped over. The
/// equality fast path keeps the ordinary case — a file written by this build —
/// off the walk entirely.
///
/// This buys forward compatibility from the release that carries it, not
/// backward compatibility with the ones that do not: a reader older than this
/// walk still refuses any region it would not have written itself.
pub(super) fn validate_file_header_extensions(spec: FormatSpec, extensions: &[u8]) -> Result<()> {
    let expected = file_header_extensions(spec)?;
    if expected == extensions {
        return Ok(());
    }
    let present = parse_file_header_extension_blocks(extensions)?;
    let expected_blocks = parse_file_header_extension_blocks(&expected)?;
    for expected_block in &expected_blocks {
        let Some(found) = present
            .iter()
            .find(|block| block.magic == expected_block.magic)
        else {
            // A file written before the published end existed has no block,
            // and is read to its end.
            if &expected_block.magic == PUBLISHED_END_MAGIC {
                continue;
            }
            return Err(Error::InvalidCompressionHeader);
        };
        if is_mutable_header_extension_magic(&expected_block.magic) {
            // Contents are the file's to change; the length is not. Comparing
            // it is what keeps every offset derived from `header_len` valid.
            if found.encoded.len() != expected_block.encoded.len() {
                return Err(Error::InvalidCompressionHeader);
            }
            continue;
        }
        if found.encoded != expected_block.encoded {
            return Err(Error::InvalidCompressionHeader);
        }
    }
    for block in &present {
        if !is_known_header_extension_magic(&block.magic) {
            continue;
        }
        // A stream writer adds the published end to formats that do not
        // declare one (see `stream_file_header_extensions`); every handle of
        // the format accepts it, at its one length.
        if &block.magic == PUBLISHED_END_MAGIC
            && !crate::published_end::applies_to(spec)
            && block.encoded.len() as u64 == crate::published_end::region_len()
        {
            continue;
        }
        if !expected_blocks
            .iter()
            .any(|expected_block| expected_block.magic == block.magic)
        {
            return Err(Error::InvalidCompressionHeader);
        }
    }
    Ok(())
}
