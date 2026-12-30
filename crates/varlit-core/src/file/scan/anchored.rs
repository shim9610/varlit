// Opening from an anchor: loading a generation's index instead of walking the
// file.

// Included by `scan.rs`, whose module it shares.

fn load_generation_index_to<B: ScanBuffer>(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    header_len: u64,
    intent: ScanIntent,
    out: &mut B,
    end: u64,
) -> Result<ScannedIndex> {
    out.reset();
    // An anchor first: it frames at most one spacing, where the segment chain
    // reads every segment's entries — a cost in records, not in spacing.
    if let Some(scanned) = anchored_open(spec, file, header_len, intent, out, end)? {
        return Ok(scanned);
    }
    out.reset();
    if segment_chain_open_is_allowed(spec, intent)
        && let Some(scanned) = out.segments(spec, file, header_len, end)?
    {
        return Ok(scanned);
    }
    out.reset();
    scan_records_range_at_len(spec, file, header_len, header_len, None, intent, out, end)
}

/// Opens from the newest anchor carrying an open summary instead of walking
/// the whole log: the summary is the file's state just before the record
/// spanning that anchor, so only the records from there to the end are
/// framed — at most one anchor spacing, whatever the file's size.
///
/// `None` (and the caller scans the whole log) when the format keeps state the
/// summary does not carry — non-resident blocks — for a recovery scan, which exists to look at every record,
/// when no recent anchor carries a summary, or when a marker format has no
/// commit marker after the anchor: a marker there is what commits every record
/// the summary describes.
fn anchored_open<B: ScanBuffer>(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    intent: ScanIntent,
    out: &mut B,
    end: u64,
) -> Result<Option<ScannedIndex>> {
    // A non-resident block takes part like any other: the summary's tails name
    // every block's newest record, resident or not, and its count is of
    // resident records, as the scan's. Sequence uniqueness after the anchor is
    // proved the same way the full scan proves it, by replaying from where the
    // walk began; the prefix is the writer's, as it is for every format here.
    if intent == ScanIntent::Recover {
        return Ok(None);
    }
    let Some(layout) = file.layout() else {
        return Ok(None);
    };
    let last = layout.anchors_before(end);
    if last == 0 {
        return Ok(None);
    }
    // From the newest anchor back: one damaged, written without a summary,
    // or (for a marker format) with no commit marker after it gives way to
    // the one before it. Reading a candidate costs one anchor-sized read.
    //
    // A walk that finds no marker proves there is none from its anchor to
    // the end, so an older candidate only has to look as far as the newer
    // one (`limit`). Only the candidate that finds a marker there is walked
    // again, to the end: about twice the uncommitted tail in all, instead of
    // once per anchor in it.
    let mut k = last;
    let mut limit = end;
    let mut published = None;
    let mut window = ScanWindow::new()?;
    let (summary, mut progress) = loop {
        if k == 0 {
            out.reset();
            return Ok(None);
        }
        let candidate = file.anchor_summary(k, append_start)?;
        k -= 1;
        let Some((anchor, summary)) = candidate else {
            continue;
        };
        if anchor.record_start < append_start || anchor.record_start >= limit {
            continue;
        }
        // Storage nothing published is lost in any order when the power is: an
        // anchor inside it may have survived a record before it. A writer
        // that started there would append after the lost record, and the next
        // open to start before it would find it.
        if !intent.reads_only() {
            let len = match published {
                Some(len) => len,
                None => *published.insert(published_storage_end(
                    spec,
                    file,
                    append_start,
                    end,
                    anchor.record_start,
                )?),
            };
            if anchor.record_start > len {
                continue;
            }
        }
        let walk = |file: &mut crate::primary_file::PrimaryFile,
                    out: &mut B,
                    to: u64,
                    window: &mut ScanWindow|
         -> Result<ScanProgress> {
            out.reset();
            let mut progress = ScanProgress::new(spec, anchor.record_start, 0, None)?;
            progress.scanned.seed_from_anchor(&summary)?;
            // Where the records the summary counts end, when the walk finds
            // none after them: the record over the anchor may be torn.
            progress.scanned.physical_end = Some(anchor.record_start);
            if !intent.reads_only() && spec.block_residency.iter().any(|block| !block.resident) {
                // As the full scan does for a writer: the boundaries this
                // walk frames are proved as it goes. One before the anchor
                // is discovered on demand.
                progress.scanned.boundaries = Some(resident_index::BoundaryProof::new(
                    anchor.record_start,
                    resident_index::boundary_budget(spec),
                ));
            }
            resume_record_scan(spec, file, progress, intent, out, to, window)
        };
        let progress = walk(file, out, limit, &mut window)?;
        if spec.commit_policy.is_transaction_marker() && progress.latest_commit_end.is_none() {
            limit = anchor.record_start;
            continue;
        }
        if limit == end {
            break (summary, progress);
        }
        let progress = walk(file, out, end, &mut window)?;
        break (summary, progress);
    };
    out.finish(spec, &mut progress.scanned)?;
    progress.scanned.base_records =
        usize::try_from(summary.records_before).map_err(|_| Error::ResourceArithmeticOverflow {
            resource: "record count",
        })?;
    progress.scanned.base_segment = summary.segment;
    Ok(Some(progress.scanned))
}

/// The whole file's resident record count, from the newest usable anchor and
/// the records after it, ending at `end`.
///
/// What a writer opened from its digest learns at open, so the anchors it
/// writes carry summaries like any other writer's and the next open still
/// starts from the newest one. The walk is the anchored open's, bounded by
/// how far back the newest usable anchor lies. `None` when no anchor
/// qualifies.
pub(super) fn anchored_record_count(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    end: u64,
) -> Result<Option<usize>> {
    let mut scratch = BufferedScan::new(spec);
    let Some(scanned) = anchored_open(
        spec,
        file,
        append_start,
        ScanIntent::ReadOnly,
        &mut scratch,
        end,
    )?
    else {
        return Ok(None);
    };
    // The walk is a read-only one, which ends quietly where the file was cut
    // under it, but this count is a writer's, made under its lock, where
    // nothing cuts the file: a file shorter than the walk measured was cut by
    // something else, and the count of what remains must not be taken for
    // the file's.
    if file.raw().metadata()?.len() < end {
        return Err(Error::Io(std::io::Error::from(
            std::io::ErrorKind::UnexpectedEof,
        )));
    }
    opened_record_count(spec, scanned.base_records, scratch.record_count()).map(Some)
}

/// The record count a handle installs after an open: the records an anchor's
/// summary counted (`base`, zero for a walk from the header) and the ones the
/// open framed after it, held to `max_records` as one number.
pub(super) fn opened_record_count(spec: FormatSpec, base: usize, framed: usize) -> Result<usize> {
    let records = base
        .checked_add(framed)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "record count",
        })?;
    spec.read_limits
        .check(ReadLimitKey::Records, records as u64)?;
    Ok(records)
}

/// Finds the newest segment record from the end of the file.
///
/// The last 32 bytes are a record footer if this file ends in a record at all,
/// and the eight before them are that record's payload trailer if that record
/// is a segment. Neither alone is proof — the footer carries no block id and
/// the trailer is only eight bytes of payload — so the offset this returns is a
/// candidate that the caller confirms by reading the header there.
pub(super) fn read_segment_tip_offset(
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    chain_end: u64,
) -> Result<u64> {
    let probe_len = SEGMENT_TRAILER_LEN + RECORD_FOOTER_LEN;
    let minimum = RECORD_HEADER_LEN + SEGMENT_PREFIX_LEN + probe_len;
    if chain_end
        .checked_sub(append_start)
        .is_none_or(|available| available < minimum)
    {
        return Err(Error::InvalidIndexSegment);
    }
    let probe_offset = chain_end - probe_len;
    let mut probe = [0u8; crate::width::small(SEGMENT_TRAILER_LEN + RECORD_FOOTER_LEN)];
    file.seek(SeekFrom::Start(probe_offset))?;
    file.read_exact(&mut probe)?;
    let trailer_len = crate::width::small(SEGMENT_TRAILER_LEN);
    if &probe[trailer_len..trailer_len + 4] != RECORD_FOOTER_MAGIC {
        return Err(Error::InvalidIndexSegment);
    }
    let mut version = [0; 2];
    version.copy_from_slice(&probe[trailer_len + 4..trailer_len + 6]);
    if u16::from_le_bytes(version) != RECORD_FOOTER_VERSION {
        return Err(Error::InvalidIndexSegment);
    }
    let mut trailer = [0; crate::width::small(SEGMENT_TRAILER_LEN)];
    trailer.copy_from_slice(&probe[..trailer_len]);
    let record_offset = u64::from_le_bytes(trailer);
    if record_offset < append_start || record_offset > probe_offset - SEGMENT_PREFIX_LEN {
        return Err(Error::InvalidIndexSegment);
    }
    Ok(record_offset)
}

/// Reads the open digest sitting at the end of the file, or reports that this
/// file's last record is not one.
///
/// The probe is the segment tip's, for the reason that one exists: open arrives
/// at EOF holding a record footer, and the header that would say where the
/// record starts is `payload_len` bytes further back. The trailer closes it.
///
/// Every claim is checked against the file rather than trusted. The record at
/// the trailer's offset must *be* a digest record — right block id, right
/// version, internal flag — its extent must end exactly at the end of the file,
/// and its checksum must verify, which is what stops a digest whose bytes rotted
/// from misreporting a block tail that nothing else would contradict. Any
/// failure is `Err`, and the caller answers it with the scan.
pub(super) fn frame_open_digest(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
) -> Result<RecordIndexEntry> {
    let probe_len = DIGEST_TRAILER_LEN + RECORD_FOOTER_LEN;
    let minimum = RECORD_HEADER_LEN + DIGEST_PREFIX_LEN + probe_len;
    if file_len
        .checked_sub(append_start)
        .is_none_or(|available| available < minimum)
    {
        return Err(Error::InvalidIndexSegment);
    }
    let probe_offset = file_len - probe_len;
    let mut probe = [0u8; crate::width::small(DIGEST_TRAILER_LEN + RECORD_FOOTER_LEN)];
    file.seek(SeekFrom::Start(probe_offset))?;
    file.read_exact(&mut probe)?;
    let trailer_len = crate::width::small(DIGEST_TRAILER_LEN);
    if &probe[trailer_len..trailer_len + 4] != RECORD_FOOTER_MAGIC {
        return Err(Error::InvalidIndexSegment);
    }
    let mut version = [0; 2];
    version.copy_from_slice(&probe[trailer_len + 4..trailer_len + 6]);
    if u16::from_le_bytes(version) != RECORD_FOOTER_VERSION {
        return Err(Error::InvalidIndexSegment);
    }
    let mut trailer = [0; crate::width::small(DIGEST_TRAILER_LEN)];
    trailer.copy_from_slice(&probe[..trailer_len]);
    let record_offset = u64::from_le_bytes(trailer);
    if record_offset < append_start || record_offset > probe_offset - DIGEST_PREFIX_LEN {
        return Err(Error::InvalidIndexSegment);
    }
    let mut accounting = ScanAccounting::default();
    let entry = match read_record_entry_at(
        &spec,
        file,
        file_len,
        record_offset,
        // A digest is either wholly there or it is not a digest. There is no
        // recoverable tail here and no boundary to truncate back to: the scan
        // owns that decision, and this defers to it by failing.
        ScanChecks {
            partial_boundary: None,
            checksum_boundary: None,
            verify_checksums: true,
            follows_writer: false,
        },
        &mut accounting,
    )? {
        RecordRead::Entry(entry) => entry,
        RecordRead::RecoverableTail(_) => return Err(Error::InvalidIndexSegment),
    };
    if entry.block_id != OPEN_DIGEST_BLOCK_ID
        || entry.block_version != DIGEST_VERSION
        || entry.flags != RECORD_FLAG_INTERNAL
        || entry.checked_physical_end()? != file_len
    {
        return Err(Error::InvalidIndexSegment);
    }
    Ok(entry)
}

/// The digest record sitting past the end of the segment chain, if there is one.
///
/// A digest is appended *after* the segment that closes the same commit point,
/// so with both options on the newest segment does not end at `file_len` and
/// the chain walk — which checks exactly that — rejects a chain that is
/// perfectly good. Enabling the digest would silently turn the segment chain
/// off, which is the sort of interaction that shows up as a performance
/// mystery rather than as a failure.
///
/// Costs one 40-byte probe and one record frame, and only for a format that
/// declared the digest. A file that has no digest answers `file_len`, which is
/// what the walk assumed before this existed.
pub(super) fn trailing_open_digest(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
) -> Option<RecordIndexEntry> {
    if !spec.index_policy.open_digest_on_flush {
        return None;
    }
    frame_open_digest(spec, file, append_start, file_len).ok()
}

/// Reads the digest at the end of the file: the record, then what it says.
/// A header tail slot as the file carries it, after its checksum verified.
pub(super) struct HeaderTailsSlot {
    pub(super) generation: u64,
    /// The commit marker record this table was written for. Everything that
    /// makes the table checkable hangs off this one field.
    pub(super) commit_offset: u64,
    pub(super) tails: Vec<(u32, u64)>,
}

/// Every slot whose checksum and framing verify and which claims a table,
/// newest generation first.
///
/// A slot that fails anything here is skipped rather than refused: the region
/// is overwritten in place, so a half-written slot is an expected state and the
/// answer to it is the other slot, or the scan.
pub(super) fn decode_header_tails_slots(payload: &[u8]) -> Result<Vec<HeaderTailsSlot>> {
    let mut slots: Vec<HeaderTailsSlot> = Vec::new();
    if payload.is_empty() || !payload.len().is_multiple_of(HEADER_TAILS_SLOTS) {
        return Ok(slots);
    }
    let slot_len = payload.len() / HEADER_TAILS_SLOTS;
    if slot_len < HEADER_TAILS_SLOT_HEADER_LEN + HEADER_TAILS_SLOT_TRAILER_LEN {
        return Ok(slots);
    }
    slots
        .try_reserve_exact(HEADER_TAILS_SLOTS)
        .map_err(|_| Error::AllocationFailed {
            resource: "header tail slots",
            requested: (HEADER_TAILS_SLOTS * size_of::<HeaderTailsSlot>()) as u64,
        })?;
    for index in 0..HEADER_TAILS_SLOTS {
        let slot = &payload[index * slot_len..(index + 1) * slot_len];
        let body = &slot[..slot_len - HEADER_TAILS_SLOT_TRAILER_LEN];
        let mut recorded = [0u8; 4];
        recorded.copy_from_slice(&slot[slot_len - HEADER_TAILS_SLOT_TRAILER_LEN..]);
        // The one check that separates a torn write from a good one. The slot's
        // length never changes, so without this a half-written slot frames
        // perfectly and names records that are not where it says.
        let computed = crc32_bytes(body)?;
        if computed != u32::from_le_bytes(recorded) {
            continue;
        }
        let read_u16 = |at: usize| u16::from_le_bytes([body[at], body[at + 1]]);
        let read_u32 =
            |at: usize| u32::from_le_bytes([body[at], body[at + 1], body[at + 2], body[at + 3]]);
        let read_u64 = |at: usize| {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&body[at..at + 8]);
            u64::from_le_bytes(bytes)
        };
        if read_u16(0) != HEADER_TAILS_VERSION || read_u16(2) & !HEADER_TAILS_KNOWN_FLAGS != 0 {
            continue;
        }
        let capacity = read_u32(4) as usize;
        let count = read_u32(8) as usize;
        // The capacity the slot declares must be the geometry the region
        // actually has, so a corrupt count cannot walk past the slot.
        if header_tails_slot_len(capacity) != Some(slot_len) || count > capacity {
            continue;
        }
        // A cold or overflow slot claims nothing and is never adopted (see
        // `corroborate_header_tails`), but it is kept here because its
        // `generation` is what the next write has to advance past.
        let mut tails: Vec<(u32, u64)> = Vec::new();
        tails
            .try_reserve_exact(count)
            .map_err(|_| Error::AllocationFailed {
                resource: "header tail entries",
                requested: (count * size_of::<(u32, u64)>()) as u64,
            })?;
        let mut previous: Option<u32> = None;
        let mut ordered = true;
        for entry in 0..count {
            let at = HEADER_TAILS_SLOT_HEADER_LEN + entry * HEADER_TAILS_ENTRY_LEN;
            let block_id = read_u32(at);
            let offset = read_u64(at + 4);
            // Strictly ascending, for the reason the digest requires it: every
            // lookup in `BlockTails` is a binary search, and an unsorted table
            // answers wrong rather than slowly.
            if previous.is_some_and(|last| block_id <= last) {
                ordered = false;
                break;
            }
            previous = Some(block_id);
            tails.push((block_id, offset));
        }
        if !ordered {
            continue;
        }
        slots.push(HeaderTailsSlot {
            generation: read_u64(12),
            commit_offset: read_u64(20),
            tails,
        });
    }
    slots.sort_unstable_by_key(|slot| std::cmp::Reverse(slot.generation));
    Ok(slots)
}

/// Adopt the newest header tail table the *file* corroborates, or fail into the
/// scan.
///
/// The table lives at a fixed offset, which is the whole point — nothing
/// appended can move it or bury it — and is also the whole difficulty: a
/// structure at a fixed offset is always present and always "last", so its
/// position proves nothing about which state of the file it describes. The open
/// digest gets that for free by being a record whose extent must end exactly at
/// EOF (`frame_open_digest`); this has to earn it, in two bounded steps.
///
/// **(a) Is `commit_offset` a commit marker?** One positional framing with the
/// record checksum verified. This proves the table names *a* commit point.
///
/// **(b) Is it the *newest* one?** Walk forward from the marker's end; it must
/// reach the end of the file. Only a segment and an open digest may follow a
/// marker, and only in that order — `committed_prefix_len` accepts exactly the
/// shapes `[SEGMENT]`, `[DIGEST]` and `[SEGMENT, DIGEST]` — so the walk frames
/// at most two records and is not a scan.
///
/// **(b) is the one that matters.** A stale table names an older marker, and
/// that marker is still in the file and still checksums, so (a) passes. Without
/// (b) the reader would resume at an older commit boundary, and the next append
/// would write a `prev_same_block_offset` that skips every record in between —
/// a chain that is silently short, with every link's checksum intact. "Reaches
/// the end of the file" is exactly "no commit happened after this one".
///
/// Each tail is then re-framed and its block id checked, so a table that
/// survives both steps and still lies is detected rather than trusted.
pub(super) fn read_header_tails(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
    header_len: u64,
    extensions: &[u8],
) -> Result<OpenDigest> {
    let Some(extent) = mutable_header_block_extent(header_len, extensions, HEADER_TAILS_MAGIC)?
    else {
        return Err(Error::InvalidIndexSegment);
    };
    let payload = extensions
        .get(extent.payload_in_extensions..extent.payload_in_extensions + extent.payload_len)
        .ok_or(Error::InvalidIndexSegment)?;

    for slot in decode_header_tails_slots(payload)? {
        match corroborate_header_tails(spec, file, append_start, file_len, &slot) {
            Ok(Some(digest)) => return Ok(digest),
            Ok(None) => {}
            Err(error) => return Err(error),
        }
    }
    Err(Error::InvalidIndexSegment)
}

pub(super) fn corroborate_header_tails(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
    slot: &HeaderTailsSlot,
) -> Result<Option<OpenDigest>> {
    let checks = ScanChecks {
        // A table is either wholly corroborated or it is not adopted. There is
        // no recoverable tail to negotiate here, and the scan owns that
        // decision, exactly as `frame_open_digest` defers to it.
        partial_boundary: None,
        checksum_boundary: None,
        verify_checksums: true,
        follows_writer: false,
    };
    let mut accounting = ScanAccounting::default();
    // A cold slot, or one whose table overflowed its capacity. Both say "I know
    // nothing", and adopting one would assert that no block has a tail.
    if slot.tails.is_empty() {
        return Ok(None);
    }
    if slot.commit_offset < append_start || slot.commit_offset >= file_len {
        return Ok(None);
    }
    // (a)
    let RecordRead::Entry(marker) = read_record_entry_at(
        &spec,
        file,
        file_len,
        slot.commit_offset,
        checks,
        &mut accounting,
    )?
    else {
        return Ok(None);
    };
    if marker.block_id != COMMIT_BLOCK_ID || marker.flags & RECORD_FLAG_INTERNAL == 0 {
        return Ok(None);
    }
    // (b) — at most a segment then a digest, and it must land exactly on EOF.
    let mut cursor = marker.checked_physical_end()?;
    let mut sequence_high_water = marker.sequence;
    for expected in [SEGMENT_BLOCK_ID, OPEN_DIGEST_BLOCK_ID] {
        if cursor == file_len {
            break;
        }
        let RecordRead::Entry(entry) =
            read_record_entry_at(&spec, file, file_len, cursor, checks, &mut accounting)?
        else {
            return Ok(None);
        };
        if entry.block_id != expected {
            return Ok(None);
        }
        sequence_high_water = sequence_high_water.max(entry.sequence);
        cursor = entry.checked_physical_end()?;
    }
    if cursor != file_len {
        return Ok(None);
    }
    // Every offset the table hands out is re-framed against the file. A table
    // that survives (a) and (b) and still lies is detected here, not trusted.
    for (block_id, offset) in &slot.tails {
        if *offset < append_start || *offset >= file_len {
            return Ok(None);
        }
        let RecordRead::Entry(entry) =
            read_record_entry_at(&spec, file, file_len, *offset, checks, &mut accounting)?
        else {
            return Ok(None);
        };
        if entry.block_id != *block_id {
            return Ok(None);
        }
    }
    Ok(Some(OpenDigest {
        physical_end: file_len,
        sequence_high_water: Some(sequence_high_water),
        block_tails: BlockTails::from_sorted(slot.tails.try_clone()?),
    }))
}

/// Picks which of the two lazy routes reads the block tails.
///
/// Both answer the same three facts and return errors to the caller; they differ in
/// where the answer is stored and therefore in what can hide it. Kept as one
/// dispatch so the two open sites stay identical either way.
pub(super) fn read_lazy_block_tails(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
    header_len: u64,
    extensions: &[u8],
    source: LazyOpenSource,
) -> Result<OpenDigest> {
    if spec.read_limits.read_validation != Some(crate::ReadValidation::TRUSTED)
        && spec
            .read_limits
            .resolve()
            .effective_integrity_verification()
            == IntegrityVerification::AtOpen
    {
        // A digest cannot discharge the caller's full-payload verification policy.
        return Err(Error::InvalidIndexSegment);
    }

    let digest = match source {
        LazyOpenSource::HeaderTails => {
            read_header_tails(spec, file, append_start, file_len, header_len, extensions)
        }
        LazyOpenSource::Digest => read_open_digest(spec, file, append_start, file_len),
        // Scanning is selected by a separate entry point, never by this parser.
        LazyOpenSource::FullScan => Err(Error::InvalidIndexSegment),
    }?;
    // A summary names the newest marker but not whether its transaction
    // reached storage whole. Verify it; a failure is refused so the scan
    // fallback decides where the file really ends.
    if spec.commit_policy.single_barrier()
        && let Some(marker) = digest.block_tails.tail(COMMIT_BLOCK_ID)
        && verify_single_barrier_commit(spec, file, append_start, file_len, marker)?
            != SingleBarrierCommit::Whole
    {
        return Err(Error::InvalidIndexSegment);
    }
    Ok(digest)
}
