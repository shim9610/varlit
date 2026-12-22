//! Scanning a native file: framing each record, building the directory, and the stream scanner incremental follow and lazy opens use.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScanIntent {
    ReadOnly,
    /// A read-only handle catching up with a file another handle is still
    /// writing. Exactly [`ScanIntent::ReadOnly`] except at the end: a frame
    /// that runs past the current end of the file is the writer's next
    /// record, half written, so the walk stops before it instead of
    /// reporting the file damaged. Opening a file keeps `ReadOnly`, so a torn
    /// tail found there is still reported.
    Follow,
    Writer,
    Recover,
}

impl ScanIntent {
    /// Whether the scan only reads, and so proves nothing a writer relies on.
    fn reads_only(self) -> bool {
        matches!(self, Self::ReadOnly | Self::Follow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RecoverableTail {
    pub(super) offset: u64,
    pub(super) truncate_to: u64,
    /// The tail is the last record of the file, an in-place storage record
    /// (a matrix tile or overflow record, a ring segment, a keyed page, a
    /// log-region chunk) whose header is whole but whose extent runs past
    /// the end: an append the writer had begun and not finished. Nothing
    /// published can name it, because a publication names storage only
    /// after the append that made it returned, so a reader stops before it
    /// and a writer cuts it off, whatever the commit policy.
    pub(super) unfinished_storage_append: bool,
}

#[derive(Debug)]
pub(super) enum RecordRead {
    Entry(RecordIndexEntry),
    RecoverableTail(RecoverableTail),
}

#[cfg(any(test, feature = "__test-fault-injection"))]
std::thread_local! {
    /// Bytes this thread has advanced over while scanning records, all opens
    /// summed. The single charge point for `ReadLimitKey::ScanBytes` is
    /// `ScanAccounting::advance`, so this is every record byte an open walks —
    /// and the number that separates an open that follows the on-disk index
    /// from one that walks the file.
    static OPEN_SCAN_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[inline]
pub(super) fn count_open_scan_bytes(bytes: u64) {
    #[cfg(any(test, feature = "__test-fault-injection"))]
    OPEN_SCAN_BYTES.with(|total| total.set(total.get().saturating_add(bytes)));
    #[cfg(not(any(test, feature = "__test-fault-injection")))]
    let _ = bytes;
}

/// Reads and clears this thread's scanned-record byte total.
#[cfg(any(test, feature = "__test-fault-injection"))]
pub(crate) fn take_open_scan_bytes() -> u64 {
    OPEN_SCAN_BYTES.with(|total| total.replace(0))
}

#[cfg(any(test, feature = "__test-fault-injection"))]
thread_local! {
    static RECORD_ENTRY_FAULTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts one entry rebuilt from its record header. Inert outside tests and
/// without the `__test-fault-injection` feature.
#[inline]
pub(super) fn count_record_entry_fault() {
    #[cfg(any(test, feature = "__test-fault-injection"))]
    RECORD_ENTRY_FAULTS.with(|count| count.set(count.get().saturating_add(1)));
}

/// Reads and clears this thread's count of entries faulted in from the file.
#[cfg(any(test, feature = "__test-fault-injection"))]
pub(crate) fn take_record_entry_faults() -> u64 {
    RECORD_ENTRY_FAULTS.with(|count| count.replace(0))
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ScanAccounting {
    pub(super) advanced: u64,
}

impl ScanAccounting {
    pub(super) fn advance(&mut self, spec: FormatSpec, bytes: u64) -> Result<()> {
        let advanced =
            self.advanced
                .checked_add(bytes)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "scan bytes",
                })?;
        spec.read_limits.check(ReadLimitKey::ScanBytes, advanced)?;
        count_open_scan_bytes(bytes);
        self.advanced = advanced;
        Ok(())
    }
}

/// What a single record read is allowed to tolerate, and what it must check.
///
/// One value rather than three parameters because the three are one decision:
/// how this particular walk treats a record it cannot fully validate. Splitting
/// them let a caller pass a recovery boundary while silently skipping the check
/// that produces the evidence for it.
#[derive(Clone, Copy, Debug)]
pub(super) struct ScanChecks {
    /// Offset a torn record may be truncated back to, if tolerated.
    pub(super) partial_boundary: Option<u64>,
    /// Offset a checksum mismatch may be truncated back to, if tolerated.
    pub(super) checksum_boundary: Option<u64>,
    /// Whether the stored checksum is recomputed from the payload here.
    ///
    /// False on the open path under `IntegrityVerification::OnDemand` and
    /// frame-only scans for typed reads/index rebuilds. The read that returns
    /// or indexes the payload performs the identical check instead.
    pub(super) verify_checksums: bool,
}

#[cfg(feature = "__test-fault-injection")]
std::thread_local! {
    pub(super) static RECORDS_FRAMED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts records framed while building an index on this thread. Inert without
/// the `__test-fault-injection` feature.
#[inline]
pub(super) fn note_record_framed() {
    #[cfg(feature = "__test-fault-injection")]
    RECORDS_FRAMED.with(|framed| framed.set(framed.get().saturating_add(1)));
}

#[cfg(any(test, feature = "__test-fault-injection"))]
std::thread_local! {
    /// Entry comparisons this thread has made looking up a rewritten record's
    /// chain predecessor (`find_rewritten_by_offset`).
    ///
    /// Fault-testing hook only. This is the unit the front-to-back scan made
    /// quadratic: a `replace_block` over N records probed ~N^2/2 times and now
    /// probes at most `N * ceil(log2 N)`. A regression test asserts the count,
    /// not the wall clock.
    pub(super) static REPLACEMENT_PREDECESSOR_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts one predecessor-lookup comparison on this thread. Inert outside tests
/// and without the `__test-fault-injection` feature.
#[inline]
pub(super) fn note_replacement_predecessor_probe() {
    #[cfg(any(test, feature = "__test-fault-injection"))]
    REPLACEMENT_PREDECESSOR_PROBES.with(|probes| probes.set(probes.get().saturating_add(1)));
}

/// Whether a record header decoded to all zeros: the block, version, flags,
/// sequence, length, checksum and size hint that make up its bytes.
fn is_unwritten_record_header(entry: &RecordIndexEntry) -> bool {
    entry.block_id == 0
        && entry.block_version == 0
        && entry.flags == 0
        && entry.sequence == 0
        && entry.payload_len == 0
        && entry.checksum == 0
        && entry.uncompressed_len_hint == 0
}

pub(super) fn read_record_entry_at(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    checks: ScanChecks,
    accounting: &mut ScanAccounting,
) -> Result<RecordRead> {
    note_record_framed();
    let ScanChecks {
        partial_boundary,
        checksum_boundary,
        verify_checksums,
    } = checks;
    let remaining = file_len
        .checked_sub(offset)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "scan offset",
        })?;
    if remaining < RECORD_HEADER_LEN {
        accounting.advance(spec, remaining)?;
        let mut lead = [0u8; crate::width::small(RECORD_HEADER_LEN)];
        let lead = &mut lead[..crate::width::small(remaining)];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(lead)?;
        return Ok(RecordRead::RecoverableTail(RecoverableTail {
            offset,
            truncate_to: offset,
            unfinished_storage_append: appends_only_storage(spec)
                || is_storage_record_header_lead(lead),
        }));
    }
    file.seek(SeekFrom::Start(offset))?;
    let header_is_last = remaining == RECORD_HEADER_LEN;
    let mut entry = match read_record_header(file, spec, offset) {
        Ok(entry) => entry,
        Err(error) => return undecoded_header(spec, offset, header_is_last, error),
    };
    if entry.block_version == 0 {
        // No writer produces this header: every block version is at least 1.
        // Checked once here, on the one field every torn header below has,
        // so that a whole record pays a single comparison for all of them.
        return unwritten_header(spec, file, file_len, &entry, checks, accounting);
    }
    if header_is_last
        && appends_only_storage(spec)
        && (!entry.is_storage_record() || entry.payload_len == 0)
    {
        // Decoded, but not as the storage header that is all a region file
        // appends: the same torn header, its kept part read as another one,
        // or a storage header whose length did not survive (every storage
        // append makes an extent of a tile, page, segment or chunk).
        return Ok(RecordRead::RecoverableTail(RecoverableTail {
            offset,
            truncate_to: offset,
            unfinished_storage_append: true,
        }));
    }
    if let Err(error) = validate_record_entry(&spec, &entry) {
        return checksum_mismatch_or(
            spec,
            file,
            file_len,
            &entry,
            checksum_boundary,
            accounting,
            false,
            error,
        );
    }
    spec.read_limits
        .check(ReadLimitKey::RecordPayloadLen, entry.payload_len)?;
    if !entry.is_compressed() {
        spec.read_limits
            .check(ReadLimitKey::LogicalPayloadLen, entry.payload_len)?;
    }
    let payload_end = entry.payload_offset.checked_add(entry.payload_len).ok_or(
        Error::ResourceArithmeticOverflow {
            resource: "record extent",
        },
    )?;
    let record_end = payload_end.checked_add(record_footer_len(spec)).ok_or(
        Error::ResourceArithmeticOverflow {
            resource: "record extent",
        },
    )?;
    let record_len = record_end
        .checked_sub(offset)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "record extent",
        })?;
    accounting.advance(spec, record_len)?;
    if record_end > file_len {
        let unfinished_storage_append = entry.is_storage_record() || appends_only_storage(spec);
        let Some(truncate_to) = partial_boundary.or(unfinished_storage_append.then_some(offset))
        else {
            return Err(Error::CorruptTail { offset });
        };
        // The rest of a torn last append is its own bytes. A length damaged
        // inside the file names an end past it too, and has intact records
        // after it: under a transaction marker, committed ones.
        if !unfinished_storage_append
            && damage_follows(spec, file, file_len, offset, checksum_boundary, accounting)?
        {
            return Err(Error::ChecksumMismatch { offset });
        }
        return Ok(RecordRead::RecoverableTail(RecoverableTail {
            offset,
            truncate_to,
            unfinished_storage_append,
        }));
    }

    let logical_len = match entry.logical_payload_len_before_allocation(spec, file) {
        Ok(logical_len) => logical_len,
        Err(error) => {
            return checksum_mismatch_or(
                spec,
                file,
                file_len,
                &entry,
                checksum_boundary,
                accounting,
                true,
                error,
            );
        }
    };
    spec.read_limits
        .check(ReadLimitKey::LogicalPayloadLen, logical_len)?;

    let footer = if spec.spec_needs_record_footer() {
        let footer_offset = payload_end;
        let footer_bytes = read_record_footer_bytes(file, footer_offset)?;
        let footer =
            match decode_record_footer(spec, &footer_bytes, footer_offset, entry.record_offset) {
                Ok(footer) => footer,
                // A footer that does not decode is the same evidence as a
                // checksum that does not match - bytes that never fully
                // reached the disk, typically a crash after the file grew and
                // before its data did, which reads back as zeros - and it is
                // met first. Past the latest transaction marker nothing is
                // committed, so it is cut on exactly the terms the checksum
                // check below cuts on. Without markers, a footer that is all
                // zeros never reached the disk, so a walk that may stop before
                // an unfinished record (`record_footer`, whose footer is the
                // commit, a follow, `recovery: truncate_tail`) stops before
                // this one when nothing intact follows it: the torn last
                // append of a crash. A footer with any other bytes was
                // written, and stays an error, as does anything elsewhere.
                Err(error @ Error::InvalidRecordFooter { .. }) => {
                    let boundary = if spec.commit_policy.is_transaction_marker() {
                        checksum_boundary
                    } else if footer_bytes.iter().all(|&byte| byte == 0) {
                        partial_boundary
                    } else {
                        None
                    };
                    let Some(truncate_to) = boundary else {
                        return Err(error);
                    };
                    let follows = if checksum_boundary.is_some() {
                        commit_marker_follows(spec, file, file_len, offset, accounting)?
                    } else {
                        intact_record_follows(
                            spec,
                            file,
                            file_len,
                            offset,
                            accounting,
                            Following::Record,
                        )?
                    };
                    if follows {
                        return Err(error);
                    }
                    return Ok(RecordRead::RecoverableTail(RecoverableTail {
                        offset,
                        truncate_to,
                        unfinished_storage_append: false,
                    }));
                }
                Err(error) => return Err(error),
            };
        entry.footer_offset = Some(footer_offset);
        entry.prev_same_block_offset = footer.prev_same_block_offset;
        entry.prev_same_key_offset = footer.prev_same_key_offset;
        entry.mutable_flags = footer.mutable_flags;
        Some(footer_bytes)
    } else {
        None
    };

    // this is the single line that made open read the whole file. The
    // check itself is not removed - it is *relocated* to the read that returns
    // the record, where `read_payload_snapshot` already performs the identical
    // one on every typed read. See `IntegrityVerification` for why that is a
    // choice about when damage is announced rather than whether bytes are
    // checked, and for the one caller that must never take this branch off:
    // recovery, whose truncation evidence *is* the mismatch.
    if verify_checksums
        && matches!(
            spec.integrity_policy,
            IntegrityPolicy::Crc32 | IntegrityPolicy::Crc32WithHeader
        )
    {
        let expected = checksum_record_file(
            spec,
            file,
            &entry,
            footer.as_ref().map(|bytes| &bytes[..]).unwrap_or(&[]),
        )?;
        if expected != entry.checksum {
            if let Some(truncate_to) = checksum_boundary
                && !commit_marker_follows(spec, file, file_len, offset, accounting)?
            {
                return Ok(RecordRead::RecoverableTail(RecoverableTail {
                    offset,
                    truncate_to,
                    unfinished_storage_append: false,
                }));
            }
            return Err(Error::ChecksumMismatch { offset });
        }
    }

    if entry.block_id == COMMIT_BLOCK_ID
        && let Err(error) = check_commit_marker_payload(spec, file, &entry)
    {
        return checksum_mismatch_or(
            spec,
            file,
            file_len,
            &entry,
            checksum_boundary,
            accounting,
            true,
            error,
        );
    }

    Ok(RecordRead::Entry(entry))
}

/// The payload of a commit marker: the v2 marker a single-barrier format
/// writes, which names the records it commits, a linked marker, or the bare
/// magic of every other format.
fn check_commit_marker_payload(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    entry: &RecordIndexEntry,
) -> Result<()> {
    let offset = entry.record_offset;
    if spec.commit_policy.single_barrier() {
        return read_commit_marker_v2(file, entry).map(|_| ());
    }
    if spec.commit_policy.linked() {
        // A linked marker is checked against its link only where that
        // matters, at a writer open (`linked_commit::committed_end`); here it
        // must at least be one.
        if entry.payload_len != crate::linked_commit::PAYLOAD_LEN as u64 {
            return Err(Error::InvalidCommitMarker { offset });
        }
        let mut payload = [0; crate::linked_commit::PAYLOAD_LEN];
        file.seek(SeekFrom::Start(entry.payload_offset))?;
        file.read_exact(&mut payload)?;
        if crate::linked_commit::LinkedMarker::decode(&payload).is_none() {
            return Err(Error::InvalidCommitMarker { offset });
        }
        return Ok(());
    }
    if entry.payload_len != COMMIT_PAYLOAD_MAGIC.len() as u64 {
        return Err(Error::InvalidCommitMarker { offset });
    }
    let mut payload = [0; COMMIT_PAYLOAD_MAGIC.len()];
    file.seek(SeekFrom::Start(entry.payload_offset))?;
    file.read_exact(&mut payload)?;
    if &payload != COMMIT_PAYLOAD_MAGIC {
        return Err(Error::InvalidCommitMarker { offset });
    }
    Ok(())
}

/// Whether a file appends nothing but storage records: one whose log is a
/// region, where log records, metadata, tombstones and ops all go to the
/// region, and every policy that appends a record of its own is refused with
/// it. Whatever an append left at the end of such a file was a storage
/// append, which nothing published names.
#[inline]
fn appends_only_storage(spec: FormatSpec) -> bool {
    matches!(spec.log_storage(), crate::LogStorage::Region)
}

/// A record header that did not decode. The last bytes of a region file, a
/// header and nothing after it: a storage header the crash kept only part
/// of. Anything else stays the error.
#[cold]
#[inline(never)]
fn undecoded_header(
    spec: FormatSpec,
    offset: u64,
    header_is_last: bool,
    error: Error,
) -> Result<RecordRead> {
    if header_is_last && appends_only_storage(spec) && !matches!(error, Error::Io(_)) {
        return Ok(RecordRead::RecoverableTail(RecoverableTail {
            offset,
            truncate_to: offset,
            unfinished_storage_append: true,
        }));
    }
    Err(error)
}

/// A header with block version 0, which no writer produces.
///
/// All zeros: the zeros a crash leaves where the file grew but the appended
/// bytes never reached the disk, or where the header of the last append did
/// not and the rest of it did. Other bytes besides: the head of the last
/// append lost and its rest kept. Either is that torn last append, and ends
/// the walk the way a header cut short does, instead of passing as an empty
/// record whose sequence collides with the first, when nothing intact follows
/// it: under a transaction marker no commit marker, otherwise no record that
/// frames and verifies.
/// In a region file it is a storage append.
///
/// A header that names a record running past the end of the file is cut
/// short like any record that does, when nothing whole follows it. Anywhere
/// else it is damage: the records after it are not hidden or cut.
#[cold]
#[inline(never)]
fn unwritten_header(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    entry: &RecordIndexEntry,
    checks: ScanChecks,
    accounting: &mut ScanAccounting,
) -> Result<RecordRead> {
    let offset = entry.record_offset;
    let torn = |unfinished_storage_append| {
        Ok(RecordRead::RecoverableTail(RecoverableTail {
            offset,
            truncate_to: offset,
            unfinished_storage_append,
        }))
    };
    if !is_unwritten_record_header(entry) {
        let end = entry
            .payload_offset
            .checked_add(entry.payload_len)
            .and_then(|end| end.checked_add(record_footer_len(spec)));
        match end {
            Some(end) if end <= file_len => {
                if file_len - end < RECORD_HEADER_LEN {
                    return torn(appends_only_storage(spec));
                }
            }
            _ => {
                // Every append to a region file is storage.
                if appends_only_storage(spec) {
                    return torn(true);
                }
                let Some(truncate_to) = checks.partial_boundary else {
                    return Err(Error::CorruptTail { offset });
                };
                // Cut short like any record that runs past the end: the last
                // append of a crash, unless whole records follow it.
                if damage_follows(
                    spec,
                    file,
                    file_len,
                    offset,
                    checks.checksum_boundary,
                    accounting,
                )? {
                    return Err(Error::ChecksumMismatch { offset });
                }
                return Ok(RecordRead::RecoverableTail(RecoverableTail {
                    offset,
                    truncate_to,
                    unfinished_storage_append: false,
                }));
            }
        }
    }
    // The rest of a torn last append follows a header whose head was lost: its
    // payload, its footer, nothing else. Damage inside the file has intact
    // records after it. Under a transaction marker only a commit marker after
    // it counts: past the file's latest marker every record is uncommitted.
    let follows = if checks.checksum_boundary.is_some() {
        commit_marker_follows(spec, file, file_len, offset, accounting)?
    } else {
        intact_record_follows(spec, file, file_len, offset, accounting, Following::Record)?
    };
    if !follows {
        return torn(appends_only_storage(spec));
    }
    checksum_mismatch_or(
        spec,
        file,
        file_len,
        entry,
        checks.checksum_boundary,
        accounting,
        false,
        Error::InvalidCanonicalEncoding("record block version is zero"),
    )
}

/// Whether a commit marker that frames and verifies whole starts after the
/// damaged record at `damaged`.
///
/// "Past the latest marker nothing is committed" holds of the latest marker
/// of the file, not of the latest one a forward walk has met: damage followed
/// by a marker is damage inside committed transactions, and cutting at it
/// would delete them.
///
/// A single-barrier marker says so only of what lies before its anchor. It
/// reaches storage in any order with the records after the anchor, so a
/// marker that arrived without one of them is the torn transaction that
/// [`verify_single_barrier_commit`] takes back, not a commit point.
#[cold]
#[inline(never)]
fn commit_marker_follows(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    damaged: u64,
    accounting: &mut ScanAccounting,
) -> Result<bool> {
    intact_record_follows(
        spec,
        file,
        file_len,
        damaged,
        accounting,
        Following::CommitMarker,
    )
}

/// Whether the record at `damaged`, which names an end past the end of the
/// file, has whole records after it: then its length is damaged, and it is
/// not the last append of a crash.
///
/// A record that runs past the end is what most crashes leave, and the bytes
/// after its header are its own. They must not pass for a record by chance:
/// under a transaction marker only a commit marker counts, and otherwise only
/// a record whose payload a checksum verifies. A header read out of place
/// with an empty payload verifies against nothing, and a format without
/// checksums verifies nothing, so neither is evidence.
#[cold]
#[inline(never)]
fn damage_follows(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    damaged: u64,
    checksum_boundary: Option<u64>,
    accounting: &mut ScanAccounting,
) -> Result<bool> {
    if checksum_boundary.is_some() {
        return commit_marker_follows(spec, file, file_len, damaged, accounting);
    }
    if !matches!(
        spec.integrity_policy,
        IntegrityPolicy::Crc32 | IntegrityPolicy::Crc32WithHeader
    ) {
        return Ok(false);
    }
    intact_record_follows(
        spec,
        file,
        file_len,
        damaged,
        accounting,
        Following::CheckedRecord,
    )
}

/// What [`intact_record_follows`] looks for after a damaged record.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Following {
    /// Any record.
    Record,
    /// A record with a payload for its checksum to verify.
    CheckedRecord,
    /// A commit marker that proves the damaged bytes were durable.
    CommitMarker,
}

impl Following {
    /// Whether a record whose header is `entry` may be one.
    fn may_be(self, entry: &RecordIndexEntry) -> bool {
        match self {
            Self::Record => true,
            Self::CheckedRecord => entry.payload_len != 0,
            Self::CommitMarker => entry.block_id == COMMIT_BLOCK_ID,
        }
    }

    /// Whether the record `entry`, which verified whole, is one for damage
    /// at `damaged`.
    fn is(
        self,
        spec: FormatSpec,
        file: &mut (impl Read + Seek),
        entry: &RecordIndexEntry,
        damaged: u64,
    ) -> Result<bool> {
        if self != Self::CommitMarker || !spec.commit_policy.single_barrier() {
            return Ok(self.may_be(entry));
        }
        if entry.block_id != COMMIT_BLOCK_ID {
            return Ok(false);
        }
        match read_commit_marker_v2(file, entry) {
            Ok(marker) => Ok(marker.anchor.is_some_and(|anchor| anchor > damaged)),
            Err(Error::Io(error)) => Err(Error::Io(error)),
            // Not a marker this format writes: it vouches for nothing, and
            // nothing is cut on its account.
            Err(_) => Ok(true),
        }
    }
}

/// Whether a record that is what `wanted` names, and frames and verifies whole,
/// starts after the damaged record at `damaged`.
///
/// The torn last append of a crash is followed by nothing but its own bytes;
/// damage inside the file is followed by intact records, which a cut would
/// delete and a reader stopping there would hide. A record is looked for at
/// every offset, first by its header alone, which costs no read, and then by
/// reading it back whole, checksum included, so bytes of a payload that merely
/// resemble a header do not count. A payload holding a whole valid record
/// makes a torn tail refused, as it was before torn tails were cut here. The
/// search ends at the first record found, which for damage inside the file is
/// the one after the damaged record, and reads at most the rest of the file
/// for a torn tail, which is one append.
///
/// The bytes it reads are charged to the walk's `ScanBytes` like the walk's
/// own. A candidate the read limits refuse is not read back, and reading
/// candidates back may cost at most twice the bytes searched: a file of
/// headers that only resemble records cannot make the search quadratic. A
/// search that runs out of that allowance has not shown that nothing intact
/// follows, and answers that something does, which refuses instead of
/// cutting.
#[cold]
#[inline(never)]
fn intact_record_follows(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    damaged: u64,
    accounting: &mut ScanAccounting,
    wanted: Following,
) -> Result<bool> {
    const WINDOW: usize = 4096;
    let header_len = crate::width::small(RECORD_HEADER_LEN);
    let Some(last_start) = file_len.checked_sub(RECORD_HEADER_LEN) else {
        return Ok(false);
    };
    let mut read_back_allowance = file_len.saturating_sub(damaged).saturating_mul(2);
    let mut buffer = [0u8; WINDOW];
    let mut at = damaged.saturating_add(1);
    while at <= last_start {
        let len = crate::width::small((file_len - at).min(WINDOW as u64));
        accounting.advance(spec, len as u64)?;
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut buffer[..len])?;
        let mut index = 0;
        while index + header_len <= len {
            let candidate = at + index as u64;
            let mut header = std::io::Cursor::new(&buffer[index..index + header_len]);
            if let Ok(entry) = read_record_header(&mut header, spec, candidate)
                && entry.block_version != 0
                && validate_record_entry(&spec, &entry).is_ok()
                && wanted.may_be(&entry)
                && let Some(extent) = whole_record_extent(spec, &entry, file_len)
            {
                if extent > read_back_allowance {
                    return Ok(true);
                }
                read_back_allowance -= extent;
                if let Some(entry) = intact_record_at(spec, file, file_len, candidate, accounting)?
                    && wanted.is(spec, file, &entry, damaged)?
                {
                    return Ok(true);
                }
            }
            index += 1;
        }
        if len < WINDOW {
            break;
        }
        // Overlap by one byte less than a header, so a header split by the
        // window edge is still found.
        at += (len - (header_len - 1)) as u64;
    }
    Ok(false)
}

/// The bytes a candidate header names, from its first byte to the end of its
/// footer, when they lie inside the file and its payload is one the read
/// limits allow; `None` when it cannot be a record held whole.
fn whole_record_extent(spec: FormatSpec, entry: &RecordIndexEntry, file_len: u64) -> Option<u64> {
    spec.read_limits
        .check(ReadLimitKey::RecordPayloadLen, entry.payload_len)
        .ok()?;
    let end = entry
        .payload_offset
        .checked_add(entry.payload_len)?
        .checked_add(record_footer_len(spec))?;
    if end > file_len {
        return None;
    }
    end.checked_sub(entry.record_offset)
}

/// The record at `offset`, if one frames and verifies whole there.
fn intact_record_at(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    accounting: &mut ScanAccounting,
) -> Result<Option<RecordIndexEntry>> {
    let checks = ScanChecks {
        partial_boundary: None,
        checksum_boundary: None,
        verify_checksums: true,
    };
    match read_record_entry_at(spec, file, file_len, offset, checks, accounting) {
        Ok(RecordRead::Entry(entry)) => Ok(Some(entry)),
        Ok(RecordRead::RecoverableTail(_)) => Ok(None),
        Err(Error::Io(error)) => Err(Error::Io(error)),
        // The walk's own budget, spent: the open stops here as it would have.
        Err(error @ Error::LimitExceeded { resource, .. })
            if resource == ReadLimitKey::ScanBytes.resource() =>
        {
            Err(error)
        }
        Err(_) => Ok(None),
    }
}

/// `error` was met interpreting the fields of a record the file holds whole.
/// A record whose stored checksum does not match its bytes is reported as
/// that mismatch instead, on the terms the checksum check of the scan uses:
/// the fields of bytes that did not reach the disk intact are not evidence of
/// anything, and a torn payload must not surface as whichever of its fields
/// happened to be read first. Without a checksum to consult, or when it
/// matches, `error` stands.
///
/// The checksum is read on the terms of the record's own read: a payload the
/// read limits refuse is not read to classify an error the record already
/// has, and a record the walk has not yet charged (`charged` false: its
/// header failed before the charge) is charged to `ScanBytes` first.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn checksum_mismatch_or(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    entry: &RecordIndexEntry,
    checksum_boundary: Option<u64>,
    accounting: &mut ScanAccounting,
    charged: bool,
    error: Error,
) -> Result<RecordRead> {
    if matches!(error, Error::Io(_))
        || !matches!(
            spec.integrity_policy,
            IntegrityPolicy::Crc32 | IntegrityPolicy::Crc32WithHeader
        )
    {
        return Err(error);
    }
    let Some(payload_end) = entry.payload_offset.checked_add(entry.payload_len) else {
        return Err(error);
    };
    let Some(extent) = whole_record_extent(spec, entry, file_len) else {
        return Err(error);
    };
    if !charged {
        accounting.advance(spec, extent)?;
    }
    let footer = if spec.spec_needs_record_footer() {
        Some(read_record_footer_bytes(file, payload_end)?)
    } else {
        None
    };
    let Ok(actual) = checksum_record_file(
        spec,
        file,
        entry,
        footer.as_ref().map(|bytes| &bytes[..]).unwrap_or(&[]),
    ) else {
        return Err(error);
    };
    if actual == entry.checksum {
        return Err(error);
    }
    let offset = entry.record_offset;
    if let Some(truncate_to) = checksum_boundary
        && !commit_marker_follows(spec, file, file_len, offset, accounting)?
    {
        return Ok(RecordRead::RecoverableTail(RecoverableTail {
            offset,
            truncate_to,
            unfinished_storage_append: false,
        }));
    }
    Err(Error::ChecksumMismatch { offset })
}

#[derive(Debug)]
pub(crate) struct NativeStreamScanner {
    pub(super) spec: FormatSpec,
    verify_checksums: bool,
    pub(super) file: crate::snapshot::SnapshotReader,
    pub(super) snapshot: SnapshotFile,
    pub(super) offset: u64,
    pub(super) accounting: ScanAccounting,
    pub(super) records: u64,
    pub(super) previous_sequence: Option<u64>,
}

#[cfg(test)]
thread_local! {
    static STREAM_SCANNER_CONSTRUCTIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static STREAM_SCANNER_ENTRIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static STREAM_POINT_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_stream_io_counters() {
    STREAM_SCANNER_CONSTRUCTIONS.set(0);
    STREAM_SCANNER_ENTRIES.set(0);
    STREAM_POINT_READS.set(0);
}

#[cfg(test)]
pub(crate) fn stream_io_counters() -> (u64, u64, u64) {
    (
        STREAM_SCANNER_CONSTRUCTIONS.get(),
        STREAM_SCANNER_ENTRIES.get(),
        STREAM_POINT_READS.get(),
    )
}

impl NativeStreamScanner {
    pub(crate) fn from_snapshot(mut spec: FormatSpec, snapshot: SnapshotFile) -> Result<Self> {
        let mut file = snapshot.reader();
        let header_len = read_file_header_ruled(&mut spec, &mut file)?;
        let mut accounting = ScanAccounting::default();
        accounting.advance(spec, header_len)?;
        #[cfg(test)]
        STREAM_SCANNER_CONSTRUCTIONS.set(STREAM_SCANNER_CONSTRUCTIONS.get() + 1);
        Ok(Self {
            spec,
            verify_checksums: spec.read_limits.read_validation.is_none_or(|p| p.data_crc),
            file,
            snapshot,
            offset: header_len,
            accounting,
            records: 0,
            previous_sequence: None,
        })
    }

    /// Keep the format contract intact while deferring payload verification to
    /// the typed read or index extraction that consumes each selected record.
    pub(crate) fn from_snapshot_framing_only(
        spec: FormatSpec,
        snapshot: SnapshotFile,
    ) -> Result<Self> {
        let mut scanner = Self::from_snapshot(spec, snapshot)?;
        scanner.verify_checksums = false;
        Ok(scanner)
    }

    /// A frame-only scanner positioned at `offset`, which the caller vouches
    /// is a record boundary at or after the file header. Only the bytes it
    /// walks from there are charged to the scan budget.
    pub(crate) fn from_offset_framing_only(
        spec: FormatSpec,
        snapshot: SnapshotFile,
        offset: u64,
    ) -> Result<Self> {
        let mut scanner = Self::from_snapshot_framing_only(spec, snapshot)?;
        if offset < scanner.offset || offset > scanner.snapshot.len() {
            return Err(Error::InvalidFollowCursor(
                "stream scan offset is outside the append log",
            ));
        }
        scanner.offset = offset;
        Ok(scanner)
    }

    /// [`Self::from_offset_framing_only`] for a handle that read the file
    /// header when it opened and knows its length: the header is not read
    /// again, so a follow frames its new records without an allocator call.
    pub(crate) fn at_offset_framing_only(
        spec: FormatSpec,
        snapshot: SnapshotFile,
        header_len: u64,
        offset: u64,
    ) -> Result<Self> {
        if offset < header_len || offset > snapshot.len() {
            return Err(Error::InvalidFollowCursor(
                "stream scan offset is outside the append log",
            ));
        }
        let mut accounting = ScanAccounting::default();
        accounting.advance(spec, header_len)?;
        #[cfg(test)]
        STREAM_SCANNER_CONSTRUCTIONS.set(STREAM_SCANNER_CONSTRUCTIONS.get() + 1);
        Ok(Self {
            spec,
            verify_checksums: false,
            file: snapshot.reader(),
            snapshot,
            offset,
            accounting,
            records: 0,
            previous_sequence: None,
        })
    }

    pub(crate) fn extend_snapshot(&mut self, snapshot: SnapshotFile) {
        debug_assert!(self.snapshot.same_file_object(&snapshot));
        debug_assert!(self.snapshot.len() <= snapshot.len());
        self.file.extend_snapshot(snapshot.clone());
        self.snapshot = snapshot;
    }

    pub(crate) fn next_entry(&mut self) -> Result<Option<RecordIndexEntry>> {
        self.next_entry_admitting(false)
    }

    /// [`Self::next_entry`] that frames every record, internal ones (commit
    /// markers, merge operations) included, for the linked commit check at a
    /// writer open (`linked_commit::committed_end`), which only frames.
    pub(crate) fn next_entry_framing_all(&mut self) -> Result<Option<RecordIndexEntry>> {
        self.next_entry_admitting(true)
    }

    fn next_entry_admitting(&mut self, all: bool) -> Result<Option<RecordIndexEntry>> {
        if self.offset == self.snapshot.len() {
            return Ok(None);
        }
        #[cfg(test)]
        STREAM_SCANNER_ENTRIES.set(STREAM_SCANNER_ENTRIES.get() + 1);
        let partial_boundary = self.spec.spec_needs_record_footer().then_some(self.offset);
        let entry = match read_record_entry_at(
            self.spec,
            &mut self.file,
            self.snapshot.len(),
            self.offset,
            // Explicit scans verify payloads unless their caller owns the
            // checksum-verified read used for typed decode/index extraction.
            ScanChecks {
                partial_boundary,
                checksum_boundary: None,
                verify_checksums: self.verify_checksums,
            },
            &mut self.accounting,
        )? {
            RecordRead::Entry(entry) => entry,
            RecordRead::RecoverableTail(tail) => {
                // This cursor is bounded to an already selected snapshot.
                // An incomplete record inside that extent is corruption, not
                // an unconfirmed append beyond its end.
                return Err(Error::CorruptTail {
                    offset: tail.offset,
                });
            }
        };
        if !all
            && matches!(
                entry.block_id,
                OP_BLOCK_ID | INDEX_BLOCK_ID | COMMIT_BLOCK_ID | SEGMENT_BLOCK_ID
            )
        {
            return Err(Error::StreamingUnsupported);
        }
        if self
            .previous_sequence
            .is_some_and(|previous| entry.sequence <= previous)
        {
            return Err(Error::StreamingUnsupported);
        }
        self.records = self
            .records
            .checked_add(1)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "record count",
            })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::Records, self.records)?;
        self.previous_sequence = Some(entry.sequence);
        self.offset = entry.checked_physical_end()?;
        Ok(Some(entry))
    }

    pub(crate) const fn logical_eof(&self) -> u64 {
        self.offset
    }

    pub(crate) fn snapshot(&self) -> &SnapshotFile {
        &self.snapshot
    }

    pub(crate) const fn verifies_checksums(&self) -> bool {
        self.verify_checksums
    }
}

#[cfg(test)]
pub(crate) fn read_stream_entry_at(
    spec: FormatSpec,
    snapshot: &SnapshotFile,
    offset: u64,
    physical_len: u64,
) -> Result<RecordIndexEntry> {
    let validated = snapshot.validate(
        crate::scalable_extent::UntrustedRecordPointer::new(offset, physical_len),
        spec.spec_needs_record_footer(),
    )?;
    let span = validated.span();
    #[cfg(test)]
    STREAM_POINT_READS.set(STREAM_POINT_READS.get() + 1);
    let mut file = snapshot.reader();
    let entry = read_stream_entry_at_file(spec, &mut file, snapshot, offset)?;
    if entry.record_offset != span.record_offset().get()
        || entry.payload_offset != span.payload_offset().get()
        || entry.payload_len != span.payload_len().get()
        || entry.checked_physical_end()? != span.end().get()
    {
        return Err(Error::InvalidIndexCheckpoint);
    }
    Ok(entry)
}

#[cfg(test)]
pub(crate) fn read_stream_entry_at_file(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    snapshot: &SnapshotFile,
    offset: u64,
) -> Result<RecordIndexEntry> {
    let mut accounting = ScanAccounting::default();
    let partial_boundary = spec.spec_needs_record_footer().then_some(offset);
    match read_record_entry_at(
        spec,
        file,
        snapshot.len(),
        offset,
        // A single record read by offset: the caller named this record, so the
        // check belongs here and costs one payload, not a file.
        ScanChecks {
            partial_boundary,
            checksum_boundary: None,
            verify_checksums: true,
        },
        &mut accounting,
    )? {
        RecordRead::Entry(entry) => Ok(entry),
        RecordRead::RecoverableTail(_) => Err(Error::CorruptTail { offset }),
    }
}

/// Whether the bytes of a record header cut short at the end of the file
/// already show an in-place storage record.
///
/// The header is one positional write of [`RECORD_HEADER_LEN`] bytes, and a
/// kill or power loss can keep only its leading part. Its first four bytes are
/// the block id, little-endian, and [`MATRIX_TILE_BLOCK_ID`] is reserved:
/// no user record carries it, and every record that does is a storage record
/// (`header_codec` refuses one without `RECORD_FLAG_IN_PLACE`). The version
/// and flags that follow are checked as far as they reached the file. Fewer
/// than four bytes name no block, so they stay ambiguous with a torn user
/// record.
pub(super) fn is_storage_record_header_lead(lead: &[u8]) -> bool {
    let Some(block_id) = lead.first_chunk::<4>() else {
        return false;
    };
    if u32::from_le_bytes(*block_id) != MATRIX_TILE_BLOCK_ID {
        return false;
    }
    if let Some(version) = lead.get(4..6) {
        let version = u16::from_le_bytes([version[0], version[1]]);
        if !MATRIX_TILE_BLOCK_VERSIONS.contains(&version) {
            return false;
        }
    }
    if let Some(flags) = lead.get(6..8) {
        let flags = u16::from_le_bytes([flags[0], flags[1]]);
        let storage = RECORD_FLAG_INTERNAL | RECORD_FLAG_IN_PLACE;
        if flags & storage != storage {
            return false;
        }
    }
    true
}

impl RecordIndexEntry {
    /// An in-place storage record: what `append_zeroed_matrix_record` and
    /// `append_hole_matrix_record` write, a header first and the rest of
    /// the extent after it.
    fn is_storage_record(&self) -> bool {
        self.block_id == MATRIX_TILE_BLOCK_ID
            && self.flags & (RECORD_FLAG_INTERNAL | RECORD_FLAG_IN_PLACE)
                == RECORD_FLAG_INTERNAL | RECORD_FLAG_IN_PLACE
    }

    pub(super) fn read_payload_file_with_len(
        &self,
        file: &mut crate::primary_file::PrimaryFile,
        file_len: u64,
    ) -> Result<Vec<u8>> {
        self.validate_payload_extent(file_len)?;
        self.read_payload_file_validated(file)
    }

    /// Reads the first `len` bytes of this record's payload.
    ///
    /// For a segment link, everything the chain walk's first pass needs —
    /// `covered_start`, the entry count and `preceding_records` — sits in the
    /// fixed prefix, so the pass does not have to pull the whole entry array
    /// off disk and throw it away.
    pub(super) fn read_payload_prefix_file_with_len(
        &self,
        file: &mut crate::primary_file::PrimaryFile,
        file_len: u64,
        len: u64,
    ) -> Result<Vec<u8>> {
        self.validate_payload_extent(file_len)?;
        if self.payload_len < len {
            return Err(Error::InvalidIndexSegment);
        }
        file.seek(SeekFrom::Start(self.payload_offset))?;
        let mut prefix = try_alloc_bytes(len, PHYSICAL_PAYLOAD_RESOURCE)?;
        file.read_exact(&mut prefix)?;
        Ok(prefix)
    }

    pub(super) fn read_payload_file_validated(
        &self,
        file: &mut crate::primary_file::PrimaryFile,
    ) -> Result<Vec<u8>> {
        file.seek(SeekFrom::Start(self.payload_offset))?;
        let mut payload = try_alloc_bytes(self.payload_len, PHYSICAL_PAYLOAD_RESOURCE)?;
        file.read_exact(&mut payload)?;
        Ok(payload)
    }

    pub(super) fn validate_payload_extent(&self, file_len: u64) -> Result<()> {
        let payload_end =
            self.payload_offset
                .checked_add(self.payload_len)
                .ok_or(Error::LengthOverflow {
                    value: self.payload_len,
                })?;
        if payload_end > file_len {
            return Err(Error::UnexpectedEof);
        }
        if let Some(footer_offset) = self.footer_offset {
            if footer_offset != payload_end {
                return Err(Error::CorruptTail {
                    offset: self.record_offset,
                });
            }
            if self.checked_physical_end()? > file_len {
                return Err(Error::UnexpectedEof);
            }
        }
        Ok(())
    }

    /// The logical length a chunked record's header declares, within the
    /// block's decompression ceiling when its chunks are compressed.
    fn chunked_logical_len(&self, spec: FormatSpec, header: &[u8]) -> Result<u64> {
        let len = record_chunks::ChunkHeader::decode(header)?.logical_len;
        if self.flags & RECORD_FLAG_COMPRESSED != 0
            && let Some(compression) = variable_compression_for_block(spec, self.block_id)
            && len > compression.max_uncompressed_len
        {
            return Err(Error::DecompressedLengthLimitExceeded {
                actual: len,
                limit: compression.max_uncompressed_len,
            });
        }
        Ok(len)
    }

    pub(super) fn logical_payload_len_before_allocation(
        &self,
        spec: FormatSpec,
        file: &mut (impl Read + Seek),
    ) -> Result<u64> {
        if !self.is_compressed() {
            return Ok(self.payload_len);
        }
        validate_record_entry(&spec, self)?;
        if self.is_chunked() {
            let mut prefix = [0; crate::width::small(record_chunks::CHUNK_HEADER_LEN)];
            if self.payload_len < prefix.len() as u64 {
                return Err(Error::InvalidCompressionHeader);
            }
            file.seek(SeekFrom::Start(self.payload_offset))?;
            file.read_exact(&mut prefix)?;
            return self.chunked_logical_len(spec, &prefix);
        }
        let compression = variable_compression_for_block(spec, self.block_id)
            .ok_or(Error::InvalidCompressionHeader)?;
        let expected_len = match compression.header_mode {
            CompressionHeaderMode::RecordExplicit => {
                if self.payload_len < 20 {
                    return Err(Error::InvalidCompressionHeader);
                }
                let mut prefix = [0; 20];
                file.seek(SeekFrom::Start(self.payload_offset))?;
                file.read_exact(&mut prefix)?;
                let (_, expected_len, _) = decode_compression_envelope(&prefix)?;
                expected_len
            }
            CompressionHeaderMode::FileExplicit | CompressionHeaderMode::FormatContract => {
                if self.uncompressed_len_hint == 0 {
                    return Err(Error::InvalidCompressionHeader);
                }
                u64::from(self.uncompressed_len_hint)
            }
        };
        if expected_len > compression.max_uncompressed_len {
            return Err(Error::DecompressedLengthLimitExceeded {
                actual: expected_len,
                limit: compression.max_uncompressed_len,
            });
        }
        Ok(expected_len)
    }

    pub(super) fn logical_payload_len_from_snapshot(
        &self,
        spec: FormatSpec,
        snapshot: &SnapshotFile,
    ) -> Result<u64> {
        validate_record_entry(&spec, self)?;
        if self.is_chunked() {
            let mut prefix = [0; crate::width::small(record_chunks::CHUNK_HEADER_LEN)];
            if self.payload_len < prefix.len() as u64 {
                return Err(Error::InvalidCompressionHeader);
            }
            snapshot.read_exact_at(self.payload_offset, &mut prefix)?;
            return self.chunked_logical_len(spec, &prefix);
        }
        let compression = variable_compression_for_block(spec, self.block_id)
            .ok_or(Error::InvalidCompressionHeader)?;
        let expected_len = match compression.header_mode {
            CompressionHeaderMode::RecordExplicit => {
                if self.payload_len < 20 {
                    return Err(Error::InvalidCompressionHeader);
                }
                let mut prefix = [0; 20];
                snapshot.read_exact_at(self.payload_offset, &mut prefix)?;
                let (_, expected_len, _) = decode_compression_envelope(&prefix)?;
                expected_len
            }
            CompressionHeaderMode::FileExplicit | CompressionHeaderMode::FormatContract => {
                if self.uncompressed_len_hint == 0 {
                    return Err(Error::InvalidCompressionHeader);
                }
                u64::from(self.uncompressed_len_hint)
            }
        };
        if expected_len > compression.max_uncompressed_len {
            return Err(Error::DecompressedLengthLimitExceeded {
                actual: expected_len,
                limit: compression.max_uncompressed_len,
            });
        }
        Ok(expected_len)
    }

    pub(super) fn verify_snapshot_record(
        &self,
        spec: FormatSpec,
        snapshot: &SnapshotFile,
        payload: &[u8],
    ) -> Result<()> {
        if !spec.read_validation().structure {
            return self.verify_captured_payload(spec, payload);
        }

        let mut header_bytes = [0; crate::width::small(RECORD_HEADER_LEN)];
        snapshot.read_exact_at(self.record_offset, &mut header_bytes)?;
        let mut footer_bytes = [0; crate::width::small(RECORD_FOOTER_LEN)];
        let footer = if let Some(footer_offset) = self.footer_offset {
            snapshot.read_exact_at(footer_offset, &mut footer_bytes)?;
            &footer_bytes[..]
        } else {
            &[]
        };
        self.verify_record_bytes(spec, &header_bytes, payload, footer)
    }

    /// The same integrity check for owned reads and immutable mapped slices.
    /// Framing is borrowed; verification never copies or allocates the payload.
    pub(super) fn verify_record_bytes(
        &self,
        spec: FormatSpec,
        header_bytes: &[u8],
        payload: &[u8],
        footer: &[u8],
    ) -> Result<()> {
        self.verify_record_framing(spec, header_bytes, footer)?;
        self.verify_payload_crc(spec, payload, footer)
    }

    /// The stored header and footer are the ones this entry was built from.
    fn verify_record_framing(
        &self,
        spec: FormatSpec,
        header_bytes: &[u8],
        footer: &[u8],
    ) -> Result<()> {
        if spec.read_validation().structure {
            let mut header_reader = header_bytes;
            let actual = read_native_record_header(&mut header_reader, self.record_offset)?.fields;
            if !record_header_describes(&actual, self) {
                return Err(Error::ChecksumMismatch {
                    offset: self.record_offset,
                });
            }

            if let Some(footer_offset) = self.footer_offset {
                let decoded =
                    decode_record_footer(spec, footer, footer_offset, self.record_offset)?;
                if decoded.prev_same_block_offset != self.prev_same_block_offset
                    || decoded.prev_same_key_offset != self.prev_same_key_offset
                {
                    return Err(Error::ChecksumMismatch {
                        offset: self.record_offset,
                    });
                }
            }
        }
        Ok(())
    }

    /// [`Self::verify_record_framing`] read from the snapshot, for a record
    /// whose payload is checked a chunk at a time instead of whole.
    pub(super) fn verify_snapshot_framing(
        &self,
        spec: FormatSpec,
        snapshot: &SnapshotFile,
    ) -> Result<()> {
        if !spec.read_validation().structure {
            return Ok(());
        }
        let mut header_bytes = [0; crate::width::small(RECORD_HEADER_LEN)];
        snapshot.read_exact_at(self.record_offset, &mut header_bytes)?;
        let mut footer_bytes = [0; crate::width::small(RECORD_FOOTER_LEN)];
        let footer = if let Some(footer_offset) = self.footer_offset {
            snapshot.read_exact_at(footer_offset, &mut footer_bytes)?;
            &footer_bytes[..]
        } else {
            &[]
        };
        self.verify_record_framing(spec, &header_bytes, footer)
    }

    /// [`Self::verify_snapshot_record`] for a record whose payload is not in
    /// memory: the framing is read and checked as there, and the payload is
    /// streamed through the checksum with a fixed stack buffer instead of being
    /// read whole. A pass over the file therefore holds the same memory
    /// whatever its largest record is.
    pub(super) fn verify_snapshot_streamed(
        &self,
        spec: FormatSpec,
        snapshot: &SnapshotFile,
    ) -> Result<()> {
        let mut footer_bytes = [0; crate::width::small(RECORD_FOOTER_LEN)];
        let footer = if spec.read_validation().structure {
            let mut header_bytes = [0; crate::width::small(RECORD_HEADER_LEN)];
            snapshot.read_exact_at(self.record_offset, &mut header_bytes)?;
            let footer = if let Some(footer_offset) = self.footer_offset {
                snapshot.read_exact_at(footer_offset, &mut footer_bytes)?;
                &footer_bytes[..]
            } else {
                &[]
            };
            self.verify_record_framing(spec, &header_bytes, footer)?;
            footer
        } else if self.footer_offset.is_some() {
            footer_bytes = encode_record_footer(RecordFooterFields {
                prev_same_block_offset: self.prev_same_block_offset,
                prev_same_key_offset: self.prev_same_key_offset,
                mutable_flags: self.mutable_flags,
            })?;
            &footer_bytes[..]
        } else {
            &[]
        };
        if !spec.read_validation().data_crc {
            return Ok(());
        }
        // The payload is streamed a fixed buffer at a time; let the kernel
        // read it ahead in large requests.
        snapshot.will_need(self.payload_offset, self.payload_len);
        let actual = checksum_record_file(spec, &mut snapshot.reader(), self, footer)?;
        if actual != self.checksum {
            return Err(Error::ChecksumMismatch {
                offset: self.record_offset,
            });
        }
        Ok(())
    }

    /// Check bytes against captured framing without rereading file metadata.
    /// In CRC-only mode the captured header/footer supply the checksum input.
    pub(super) fn verify_captured_payload(&self, spec: FormatSpec, payload: &[u8]) -> Result<()> {
        if !spec.read_validation().data_crc {
            return Ok(());
        }
        let footer = if self.footer_offset.is_some() {
            Some(encode_record_footer(RecordFooterFields {
                prev_same_block_offset: self.prev_same_block_offset,
                prev_same_key_offset: self.prev_same_key_offset,
                mutable_flags: self.mutable_flags,
            })?)
        } else {
            None
        };
        self.verify_payload_crc(spec, payload, footer.as_ref().map_or(&[], |f| &f[..]))
    }

    fn verify_payload_crc(&self, spec: FormatSpec, payload: &[u8], footer: &[u8]) -> Result<()> {
        if !spec.read_validation().data_crc {
            return Ok(());
        }
        let header = RecordHeaderFields {
            block_id: self.block_id,
            block_version: self.block_version,
            flags: self.flags,
            sequence: self.sequence,
            payload_len: self.payload_len,
            checksum: 0,
            uncompressed_len_hint: self.uncompressed_len_hint,
        };
        let actual_checksum =
            checksum_record_fields(spec, self.record_offset, header, payload, footer)?;
        if actual_checksum != self.checksum {
            return Err(Error::ChecksumMismatch {
                offset: self.record_offset,
            });
        }
        Ok(())
    }
}

include!("scan/prepare.rs");
include!("scan/index.rs");
include!("scan/anchored.rs");
include!("scan/commit_marker.rs");
include!("scan/checkpoint_tests.rs");
include!("scan/progress.rs");

#[cfg(test)]
mod storage_header_lead_tests {
    use super::*;

    fn header(block_id: u32, version: u16, flags: u16) -> [u8; 8] {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&block_id.to_le_bytes());
        bytes[4..6].copy_from_slice(&version.to_le_bytes());
        bytes[6..].copy_from_slice(&flags.to_le_bytes());
        bytes
    }

    #[test]
    fn a_cut_storage_header_is_recognised_from_its_block_id_on() {
        let storage = RECORD_FLAG_INTERNAL | RECORD_FLAG_IN_PLACE;
        let tile = header(MATRIX_TILE_BLOCK_ID, 3, storage);
        for kept in 0..4 {
            assert!(!is_storage_record_header_lead(&tile[..kept]), "{kept}");
        }
        for kept in 4..=8 {
            assert!(is_storage_record_header_lead(&tile[..kept]), "{kept}");
        }
        let mut long = [0xAB; 31];
        long[..8].copy_from_slice(&tile);
        assert!(is_storage_record_header_lead(&long));

        // A user block id ending in the same low byte, an unknown tile
        // version and a tile id without the storage flags are not storage.
        assert!(!is_storage_record_header_lead(&header(0xF3, 3, 0)));
        assert!(!is_storage_record_header_lead(&header(0x0000_FFF3, 3, 0)));
        assert!(!is_storage_record_header_lead(
            &header(MATRIX_TILE_BLOCK_ID, 0, storage)[..6]
        ));
        assert!(!is_storage_record_header_lead(&header(
            MATRIX_TILE_BLOCK_ID,
            9,
            storage
        )));
        assert!(!is_storage_record_header_lead(&header(
            MATRIX_TILE_BLOCK_ID,
            3,
            RECORD_FLAG_INTERNAL
        )));
        assert!(!is_storage_record_header_lead(&header(
            INDEX_BLOCK_ID,
            1,
            RECORD_FLAG_INTERNAL
        )));
    }
}
