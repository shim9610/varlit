// Telling the torn last append of a crash from damage inside the file.

// Included by `scan.rs`, whose module it shares.

/// A record header that did not decode. The last bytes of a region file, a
/// header and nothing after it: a storage header the crash kept only part
/// of; in any file, a storage header the crash kept only part of with
/// nothing after it ([`storage_append_lost`]). Anything else stays the error.
#[cold]
#[inline(never)]
fn undecoded_header(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    header_is_last: bool,
    error: Error,
    accounting: &mut ScanAccounting,
) -> Result<RecordRead> {
    if matches!(error, Error::Io(_)) {
        return Err(error);
    }
    if header_is_last && appends_only_storage(spec)
        || storage_append_lost(file, file_len, offset, accounting, spec)?
    {
        return Ok(RecordRead::RecoverableTail(RecoverableTail {
            offset,
            truncate_to: offset,
            unfinished_storage_append: true,
        }));
    }
    Err(error)
}

/// Whether the header of a storage record is the one its writer wrote.
///
/// Storage names an extent, so its length is not zero, and its checksum
/// covers the header alone, so checking it reads nothing more. A format
/// without a header checksum has the length only.
#[inline]
fn storage_header_is_whole(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    entry: &RecordIndexEntry,
) -> Result<bool> {
    if entry.block_version == 0 || !entry.is_storage_record() || entry.payload_len == 0 {
        return Ok(false);
    }
    // A footer's bytes are part of the checksum, and a footer that did not
    // arrive is met below.
    Ok(spec.integrity_policy != IntegrityPolicy::Crc32WithHeader
        || spec.spec_needs_record_footer()
        || checksum_record_file(spec, file, entry, &[])? == entry.checksum)
}

/// Whether the header at `offset`, which names storage and is not whole, is
/// all that reached the disk of the storage a writer was appending: every
/// byte after it, to the end of the file, is zero.
///
/// Storage that was published holds what was written into it, so damage to
/// its header does not look like this and is not cut.
#[cold]
#[inline(never)]
fn storage_append_lost(
    file: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    accounting: &mut ScanAccounting,
    spec: FormatSpec,
) -> Result<bool> {
    const WINDOW: usize = 4096;
    let mut buffer = [0u8; WINDOW];
    let mut at = offset;
    while at < file_len {
        let len = crate::width::small((file_len - at).min(WINDOW as u64));
        accounting.advance(&spec, len as u64)?;
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut buffer[..len])?;
        let mut rest = &buffer[..len];
        if at == offset {
            let Some((header, after)) =
                rest.split_first_chunk::<{ crate::width::small(RECORD_HEADER_LEN) }>()
            else {
                return Ok(false);
            };
            if header[..4] != MATRIX_TILE_BLOCK_ID.to_le_bytes() {
                return Ok(false);
            }
            rest = after;
        }
        if rest.iter().any(|&byte| byte != 0) {
            return Ok(false);
        }
        at += len as u64;
    }
    Ok(true)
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
                if !checks.follows_writer
                    && damage_follows(
                        spec,
                        file,
                        file_len,
                        offset,
                        checks.checksum_boundary,
                        accounting,
                    )?
                {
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

    /// What a search that ran out of its allowance answers: whether records
    /// it did not reach count as following.
    ///
    /// They do where the bytes searched are records, damaged or not: nothing
    /// is cut on a search that was not finished. After a record that runs
    /// past the end the bytes searched are that record's own payload, whose
    /// contents are the caller's, and a payload of small integers reads as
    /// one header after another. A crash leaves such a record at the end of
    /// a file like any other, so there the unfinished search answers what
    /// every release answered before it was made: the record is the torn
    /// last append.
    fn unsearched_counts(self) -> bool {
        self != Self::CheckedRecord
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
        if self != Self::CommitMarker || spec.commit_policy.linked() {
            return Ok(self.may_be(entry));
        }
        if entry.block_id != COMMIT_BLOCK_ID {
            return Ok(false);
        }
        if !spec.commit_policy.single_barrier() {
            // A marker written with no barrier before it proves what it
            // names proven, not everything before it.
            return match read_plain_marker(file, entry) {
                Ok(marker) => Ok(marker.proves(entry.record_offset, damaged)),
                Err(Error::Io(error)) => Err(Error::Io(error)),
                Err(_) => Ok(true),
            };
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
/// every offset, first by its header alone, which costs no read, then by the
/// headers of what follows it ([`records_continue_after`]), and then by
/// reading it back whole, checksum included, so bytes of a payload that merely
/// resemble a header do not count. A payload holding a whole valid record
/// makes a torn tail refused, as it was before torn tails were cut here. The
/// search ends at the first record found, which for damage inside the file is
/// the one after the damaged record, and reads at most the rest of the file
/// for a torn tail, which is one append.
///
/// The bytes it reads are charged to the walk's `ScanBytes` like the walk's
/// own. A candidate the read limits refuse is not read back, and reading
/// candidates back may cost at most twice the bytes searched, or one mebibyte
/// when that is more: a file of headers that only resemble records cannot
/// make the search quadratic, and a short torn tail is searched whole. A
/// search that runs out of that allowance has not shown that nothing intact
/// follows, and answers that something does, which refuses instead of
/// cutting; except after a record that runs past the end
/// ([`Following::unsearched_counts`]).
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
    // Never less than `READ_BACK_FLOOR`: twice a short tail is spent by two
    // or three candidates, and the first kilobytes of a torn record hold as
    // many when its payload begins with small integers.
    const READ_BACK_FLOOR: u64 = 1 << 20;
    let mut read_back_allowance = file_len
        .saturating_sub(damaged)
        .saturating_mul(2)
        .max(READ_BACK_FLOOR);
    let mut buffer = [0u8; WINDOW];
    let mut at = damaged.saturating_add(1);
    while at <= last_start {
        let len = crate::width::small((file_len - at).min(WINDOW as u64));
        accounting.advance(&spec, len as u64)?;
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut buffer[..len])?;
        let mut index = 0;
        while index + header_len <= len {
            let candidate = at + index as u64;
            let mut header = std::io::Cursor::new(&buffer[index..index + header_len]);
            if let Ok(entry) = read_record_header(&mut header, candidate)
                && entry.block_version != 0
                && validate_record_entry(&spec, &entry).is_ok()
                && wanted.may_be(&entry)
                && let Some(extent) = whole_record_extent(spec, &entry, file_len)
                && records_continue_after(spec, file, file_len, &entry, accounting)?
            {
                if extent > read_back_allowance {
                    return Ok(wanted.unsearched_counts());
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

/// Whether the bytes after the record a candidate header names are what
/// follows a record: by their headers alone, read without their payloads.
///
/// A record in a file ends where the next one starts, or the file ends, or a
/// torn append begins. Bytes of a payload that read as a header name an end
/// somewhere inside that payload, where a header is found by chance again
/// only now and then, and three times in a row hardly ever. A table of small
/// integers reads as a header every few bytes; without this each of those
/// was read back whole, and a torn record of a few dozen kilobytes spent the
/// search's allowance and was refused as damage.
///
/// A record after damage is turned away only when what follows it, within
/// three records, is neither a record nor an end; the records after that one
/// are candidates of their own.
fn records_continue_after(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    file_len: u64,
    candidate: &RecordIndexEntry,
    accounting: &mut ScanAccounting,
) -> Result<bool> {
    const RECORDS: usize = 3;
    let footer_len = record_footer_len(spec);
    let end_of = |entry: &RecordIndexEntry| {
        entry
            .payload_offset
            .checked_add(entry.payload_len)?
            .checked_add(footer_len)
    };
    let Some(mut at) = end_of(candidate) else {
        return Ok(false);
    };
    for _ in 0..RECORDS {
        // The end of the file, or less than a header before it: the last
        // record, or one with the head of a torn header after it.
        if file_len.saturating_sub(at) < RECORD_HEADER_LEN {
            return Ok(at <= file_len);
        }
        accounting.advance(&spec, RECORD_HEADER_LEN)?;
        file.seek(SeekFrom::Start(at))?;
        let next = match read_record_header(file, at) {
            Ok(next) => next,
            Err(Error::Io(error)) => return Err(Error::Io(error)),
            Err(_) => return Ok(false),
        };
        // A header that was never written: the lost head of a torn append.
        if is_unwritten_record_header(&next) {
            return Ok(true);
        }
        if next.block_version == 0
            || validate_record_entry(&spec, &next).is_err()
            || spec
                .read_limits
                .check(ReadLimitKey::RecordPayloadLen, next.payload_len)
                .is_err()
        {
            return Ok(false);
        }
        match end_of(&next) {
            // A record that runs past the end: a torn append, or the next
            // record of a writer still inside it.
            Some(end) if end > file_len => return Ok(true),
            Some(end) => at = end,
            None => return Ok(false),
        }
    }
    Ok(true)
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
        follows_writer: false,
    };
    match read_record_entry_at(&spec, file, file_len, offset, checks, accounting) {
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
/// matches, `error` stands. So does it for a record that runs past the end of
/// the file, unless that is what a crash left of the last append.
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
    if matches!(error, Error::Io(_)) {
        return Err(error);
    }
    let (Some(payload_end), Some(extent)) = (
        entry.payload_offset.checked_add(entry.payload_len),
        whole_record_extent(spec, entry, file_len),
    ) else {
        // It runs past the end of the file: the last append, cut short, of
        // whose header a part did not arrive either.
        let offset = entry.record_offset;
        if let Some(truncate_to) = checksum_boundary
            && !damage_follows(spec, file, file_len, offset, checksum_boundary, accounting)?
        {
            return Ok(RecordRead::RecoverableTail(RecoverableTail {
                offset,
                truncate_to,
                unfinished_storage_append: false,
            }));
        }
        return Err(error);
    };
    if !matches!(
        spec.integrity_policy,
        IntegrityPolicy::Crc32 | IntegrityPolicy::Crc32WithHeader
    ) {
        return Err(error);
    }
    if !charged {
        accounting.advance(&spec, extent)?;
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
