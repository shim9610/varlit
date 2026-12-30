// Commit markers (v2): their payload, the checksum chain and reading them back.

// Included by `scan.rs`, whose module it shares.

/// The v2 commit marker payload: magic, the newest marker known durable when
/// it was written (`u64::MAX` for none), and the count and checksum chain of
/// every record after that marker's commit point up to this marker.
pub(crate) const COMMIT_MARKER_V2_MAGIC: &[u8; 4] = b"VCM2";
pub(crate) const COMMIT_MARKER_V2_LEN: usize = 28;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommitMarkerV2 {
    pub(crate) anchor: Option<u64>,
    pub(crate) count: u64,
    pub(crate) chain: u64,
}

impl CommitMarkerV2 {
    pub(crate) fn encode(self, endian: crate::Endian) -> [u8; COMMIT_MARKER_V2_LEN] {
        let word = |v: u64| match endian {
            crate::Endian::Little => v.to_le_bytes(),
            crate::Endian::Big => v.to_be_bytes(),
        };
        let mut out = [0u8; COMMIT_MARKER_V2_LEN];
        out[..4].copy_from_slice(COMMIT_MARKER_V2_MAGIC);
        out[4..12].copy_from_slice(&word(self.anchor.unwrap_or(u64::MAX)));
        out[12..20].copy_from_slice(&word(self.count));
        out[20..28].copy_from_slice(&word(self.chain));
        out
    }

    fn decode(bytes: &[u8; COMMIT_MARKER_V2_LEN], endian: crate::Endian) -> Option<Self> {
        if &bytes[..4] != COMMIT_MARKER_V2_MAGIC {
            return None;
        }
        let word = |at: usize| {
            let raw: [u8; 8] = bytes[at..at + 8].try_into().expect("8 bytes");
            match endian {
                crate::Endian::Little => u64::from_le_bytes(raw),
                crate::Endian::Big => u64::from_be_bytes(raw),
            }
        };
        let anchor = word(4);
        Some(Self {
            anchor: (anchor != u64::MAX).then_some(anchor),
            count: word(12),
            chain: word(20),
        })
    }
}

/// The marker of a `transaction_marker` format that is neither
/// `single_barrier` nor `linked`.
///
/// `commit()` and `flush()` write a marker with no barrier between it and
/// the records it commits, so storage may keep the marker and lose part of
/// a record before it: a marker by itself proves nothing of what precedes
/// it. A marker therefore names the *proven end*: every byte before that
/// offset was whole and under a completed storage barrier when the marker
/// was written (`commit_durable` completes one before its marker, so its
/// marker names its own offset). A record that does not verify before the
/// proven end of a whole marker after it is damage; one past the proven end
/// of every marker is what a crash leaves, and is cut with the transactions
/// after it.
///
/// A marker of 0.13 and earlier carries no proven end and is taken for the
/// proof it always was: everything before it counts as durable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlainMarker {
    /// `VCMT`: the magic alone.
    Legacy,
    /// `VCM4`: the magic and the proven end.
    Proven(u64),
}

impl PlainMarker {
    pub(crate) fn encode(proven_end: u64) -> [u8; COMMIT_PAYLOAD_PROVEN_LEN] {
        let mut out = [0u8; COMMIT_PAYLOAD_PROVEN_LEN];
        out[..4].copy_from_slice(COMMIT_PAYLOAD_PROVEN_MAGIC);
        out[4..].copy_from_slice(&proven_end.to_le_bytes());
        out
    }

    /// The marker `payload` is, when it is one.
    pub(crate) fn decode(payload: &[u8]) -> Option<Self> {
        if payload == COMMIT_PAYLOAD_MAGIC {
            return Some(Self::Legacy);
        }
        let payload: &[u8; COMMIT_PAYLOAD_PROVEN_LEN] = payload.try_into().ok()?;
        if &payload[..4] != COMMIT_PAYLOAD_PROVEN_MAGIC {
            return None;
        }
        let end: [u8; 8] = payload[4..].try_into().expect("8 bytes");
        Some(Self::Proven(u64::from_le_bytes(end)))
    }

    /// Whether this marker, at `marker_offset`, shows that the record at
    /// `damaged` before it had reached storage.
    fn proves(self, marker_offset: u64, damaged: u64) -> bool {
        match self {
            Self::Legacy => true,
            Self::Proven(end) => end.min(marker_offset) > damaged,
        }
    }
}

pub(super) fn read_plain_marker(
    file: &mut (impl Read + Seek),
    entry: &RecordIndexEntry,
) -> Result<PlainMarker> {
    let invalid = Error::InvalidCommitMarker {
        offset: entry.record_offset,
    };
    let mut payload = [0; COMMIT_PAYLOAD_PROVEN_LEN];
    let Some(payload) = usize::try_from(entry.payload_len)
        .ok()
        .and_then(|len| payload.get_mut(..len))
    else {
        return Err(invalid);
    };
    file.seek(SeekFrom::Start(entry.payload_offset))?;
    file.read_exact(payload)?;
    PlainMarker::decode(payload).ok_or(invalid)
}

/// The record at `offset` when it frames and its checksum verifies, and
/// `None` when it does not. A read that failed, or one the limits refuse,
/// says nothing about the record and is an error.
fn whole_record(
    spec: FormatSpec,
    file: &mut WindowedReader<'_>,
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
        Ok(_) => Ok(None),
        Err(
            error @ (Error::Io(_)
            | Error::LimitExceeded { .. }
            | Error::AllocationFailed { .. }
            | Error::ResourceArithmeticOverflow { .. }),
        ) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Where the whole records that start at `from` end: the tail of a crashed
/// writer up to the first record that is cut short or does not verify.
fn whole_tail_end(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    from: u64,
) -> Result<u64> {
    let file_len = file.len()?;
    let mut window = ScanWindow::new()?;
    let file = &mut WindowedReader::new(file, &mut window);
    let mut accounting = ScanAccounting::default();
    let mut end = from;
    while end < file_len
        && let Some(entry) = whole_record(spec, file, file_len, end, &mut accounting)?
    {
        end = entry.checked_physical_end()?;
    }
    Ok(end)
}

/// The first record behind the newest commit marker that an index keeps with
/// it, a segment or a digest, and that does not verify.
pub(super) fn torn_suffix_start(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    file_len: u64,
    scanned: &ScannedIndex,
) -> Result<Option<u64>> {
    if !spec.index_policy.segment_on_flush && !spec.index_policy.open_digest_on_flush {
        return Ok(None);
    }
    let (Some(marker), Some(kept_end)) = (
        scanned.block_tails()?.tail(COMMIT_BLOCK_ID),
        scanned.physical_end,
    ) else {
        return Ok(None);
    };
    let mut offset = marker;
    let mut window = ScanWindow::new()?;
    let file = &mut WindowedReader::new(file, &mut window);
    let mut accounting = ScanAccounting::default();
    while offset < kept_end {
        let Some(entry) = whole_record(spec, file, file_len, offset, &mut accounting)? else {
            return Ok(Some(offset));
        };
        offset = entry.checked_physical_end()?;
    }
    Ok(None)
}

/// Where the records a plain marker does not prove stop verifying.
///
/// A writer continues a file only past records that are whole: a barrier it
/// completes later makes everything before it proven, and a record torn by
/// an earlier crash would be proven with the rest. So a writer open reads
/// every record between the newest marker's proven end and that marker with
/// its full checksum. `None` when they all verify, or when the marker is one
/// of 0.13 and earlier, which proves everything before it, or one the
/// published end names durable. `Some(offset)`
/// for the first record that does not, or for the marker itself: the file
/// is read as ending there.
pub(super) fn unproven_records_end(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
    marker_offset: u64,
) -> Result<Option<u64>> {
    let mut accounting = ScanAccounting::default();
    let mut whole = |file: &mut WindowedReader<'_>, offset: u64| {
        whole_record(spec, file, file_len, offset, &mut accounting)
    };
    // The records are read in file order, most of them small: through one
    // window instead of a read per header and payload.
    let mut window = ScanWindow::new()?;
    let durable = file.durable_marker()?;
    if durable == Some(marker_offset) {
        return Ok(None);
    }
    let file = &mut WindowedReader::new(file, &mut window);
    let Some(marker) = whole(file, marker_offset)? else {
        return Ok(Some(marker_offset));
    };
    let PlainMarker::Proven(proven_end) = read_plain_marker(file, &marker)? else {
        return Ok(None);
    };
    let mut cursor = proven_end
        .max(durable.unwrap_or(0))
        .clamp(append_start, marker_offset);
    while cursor < marker_offset {
        let Some(entry) = whole(file, cursor)? else {
            return Ok(Some(cursor));
        };
        cursor = entry.checked_physical_end()?;
    }
    Ok((cursor != marker_offset).then_some(marker_offset))
}

/// The first record from `append_start` up to `last` that does not frame and
/// verify, and how: where a file is damaged whose commit marker at `last` is
/// known durable. `None` when they all verify.
#[cold]
pub(super) fn first_damaged_record(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
    last: u64,
) -> Result<Option<(u64, Error)>> {
    let checks = ScanChecks {
        partial_boundary: None,
        checksum_boundary: None,
        verify_checksums: true,
        follows_writer: false,
    };
    let mut accounting = ScanAccounting::default();
    let mut window = ScanWindow::new()?;
    let file = &mut WindowedReader::new(file, &mut window);
    let mut cursor = append_start;
    while cursor <= last {
        match read_record_entry_at(&spec, file, file_len, cursor, checks, &mut accounting) {
            Ok(RecordRead::Entry(entry)) => cursor = entry.checked_physical_end()?,
            Err(error @ (Error::Io(_) | Error::LimitExceeded { .. })) => return Err(error),
            Err(error) => return Ok(Some((cursor, error))),
            Ok(_) => return Ok(Some((cursor, Error::CorruptTail { offset: cursor }))),
        }
    }
    Ok(None)
}

/// Folds one record into a transaction's checksum chain. Order-sensitive, so
/// a reordered, missing, repeated or substituted record changes the result.
pub(crate) fn fold_commit_chain(chain: u64, offset: u64, sequence: u64, checksum: u32) -> u64 {
    let mut x = chain ^ offset.rotate_left(17) ^ sequence.rotate_left(41) ^ u64::from(checksum);
    // splitmix64 finaliser
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn read_commit_marker_v2(
    file: &mut (impl Read + Seek),
    entry: &RecordIndexEntry,
) -> Result<CommitMarkerV2> {
    let invalid = Error::InvalidCommitMarker {
        offset: entry.record_offset,
    };
    if entry.payload_len != COMMIT_MARKER_V2_LEN as u64 {
        return Err(invalid);
    }
    let mut payload = [0; COMMIT_MARKER_V2_LEN];
    file.seek(SeekFrom::Start(entry.payload_offset))?;
    file.read_exact(&mut payload)?;
    // The marker's own checksum has been verified by whoever framed it, so a
    // payload that does not decode was written by something else.
    CommitMarkerV2::decode(&payload, crate::Endian::Little).ok_or(invalid)
}

/// What [`verify_single_barrier_commit`] found of a single-barrier marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SingleBarrierCommit {
    /// Every record the marker names arrived whole: it is a commit point.
    Whole,
    /// The marker's transaction is torn. The newest commit point that
    /// verifies ends here: the marker's anchor, or a later marker of the
    /// same anchor whose own records all arrived.
    Until(u64),
    /// The marker itself does not frame or verify: it commits nothing, and
    /// says nothing of the markers before it.
    MarkerLost,
}

/// Verifies the transaction a single-barrier marker commits.
///
/// [`SingleBarrierCommit::Whole`] when every record after the marker's
/// durable anchor (past that anchor's own segment/digest suffix) up to the
/// marker frames, passes its full checksum, and matches the marker's count
/// and checksum chain.
///
/// Otherwise the transactions after the anchor were torn, and only they can
/// have been: the anchor was written before a completed storage barrier.
/// Not all of them need be. A marker between the anchor and this one names
/// the same anchor and its own count and chain, so one whose records all
/// verify is a commit point whatever came of the later ones, and the answer
/// is the end of the newest such marker rather than of the anchor: a tear of
/// the last transaction does not take back the ones committed before it.
///
/// A marker that is whole and names an anchor that is not a whole marker
/// before it is not a torn append, which leaves the anchor alone: the file
/// is damaged, and the error says so instead of an end to cut at.
///
/// A marker the published end names durable was covered by a barrier with
/// everything before it. Nothing it commits can be torn, so what does not
/// verify is damage: the transaction stays, and reading the record says so.
/// Records whose checksums hold and that are not the ones the marker counted
/// (an older page in the place of one, two in each other's place) would read
/// as values or be passed over, so the file is refused.
pub(super) fn verify_single_barrier_commit(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
    marker_offset: u64,
) -> Result<SingleBarrierCommit> {
    let durable = file.durable_marker()? == Some(marker_offset);
    match judge_single_barrier_commit(spec, file, append_start, file_len, marker_offset)? {
        SingleBarrierCommit::Until(from) if durable => {
            match first_damaged_record(spec, file, from, file_len, marker_offset)? {
                Some((offset, Error::ChecksumMismatch { .. })) if offset != marker_offset => {
                    Ok(SingleBarrierCommit::Whole)
                }
                damaged => Err(Error::ChecksumMismatch {
                    offset: damaged.map_or(marker_offset, |(offset, _)| offset),
                }),
            }
        }
        SingleBarrierCommit::MarkerLost if durable => Err(Error::ChecksumMismatch {
            offset: marker_offset,
        }),
        judged => Ok(judged),
    }
}

/// [`verify_single_barrier_commit`] from the records alone.
fn judge_single_barrier_commit(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
    marker_offset: u64,
) -> Result<SingleBarrierCommit> {
    let checks = ScanChecks {
        partial_boundary: None,
        checksum_boundary: None,
        verify_checksums: true,
        follows_writer: false,
    };
    let mut accounting = ScanAccounting::default();
    let mut read_whole =
        |file: &mut crate::primary_file::PrimaryFile, offset: u64| -> Result<RecordIndexEntry> {
            match read_record_entry_at(&spec, file, file_len, offset, checks, &mut accounting)? {
                RecordRead::Entry(entry) => Ok(entry),
                _ => Err(Error::CorruptTail { offset }),
            }
        };
    // I/O and resource refusals are reported; every other failure is bytes
    // that do not frame or verify, which is the torn transaction this exists
    // to find.
    let reported = |error: &Error| {
        matches!(
            error,
            Error::Io(_)
                | Error::LimitExceeded { .. }
                | Error::AllocationFailed { .. }
                | Error::ResourceArithmeticOverflow { .. }
        )
    };
    let marker = match read_whole(file, marker_offset) {
        Ok(marker) => marker,
        Err(error) if reported(&error) => return Err(error),
        Err(_) => return Ok(SingleBarrierCommit::MarkerLost),
    };
    let summary = read_commit_marker_v2(file, &marker)?;
    // Where the anchor's commit point ends: its marker, then the segment and
    // digest a commit point writes behind it. Writers up to 0.13.8 counted
    // that suffix with the records when they wrote it on its own, after a
    // crash had taken it, so what they count is kept as well.
    let mut start = append_start;
    let (mut old_count, mut old_chain) = (0u64, 0u64);
    if let Some(anchor) = summary.anchor {
        let invalid = Error::InvalidCommitMarker {
            offset: marker_offset,
        };
        if anchor < append_start || anchor >= marker_offset {
            return Err(invalid);
        }
        let entry = read_whole(file, anchor)?;
        if entry.block_id != COMMIT_BLOCK_ID {
            return Err(invalid);
        }
        start = entry.checked_physical_end()?;
        while start < marker_offset {
            let entry = match read_whole(file, start) {
                Ok(entry) => entry,
                Err(error) if reported(&error) => return Err(error),
                Err(_) => break,
            };
            if !matches!(entry.block_id, SEGMENT_BLOCK_ID | OPEN_DIGEST_BLOCK_ID) {
                break;
            }
            start = entry.checked_physical_end()?;
            old_count += 1;
            old_chain = fold_commit_chain(
                old_chain,
                entry.record_offset,
                entry.sequence,
                entry.checksum,
            );
        }
    }
    // The end of the newest commit point that verifies, and whether the
    // records being walked are still the suffix written behind it.
    let (mut verified_end, mut in_suffix) = (start, false);
    let (mut cursor, mut count, mut chain) = (start, 0u64, 0u64);
    while cursor < marker_offset {
        let entry = match read_whole(file, cursor) {
            Ok(entry) => entry,
            Err(error) if reported(&error) => return Err(error),
            Err(_) => return Ok(SingleBarrierCommit::Until(verified_end)),
        };
        let end = entry.checked_physical_end()?;
        let earlier = if entry.block_id == COMMIT_BLOCK_ID {
            match read_commit_marker_v2(file, &entry) {
                Ok(earlier) => Some(earlier),
                Err(error) if reported(&error) => return Err(error),
                Err(_) => None,
            }
        } else {
            None
        };
        if earlier.is_some_and(|earlier| {
            earlier.anchor == summary.anchor
                && [(count, chain), (old_count, old_chain)]
                    .contains(&(earlier.count, earlier.chain))
        }) {
            (verified_end, in_suffix) = (end, true);
        } else if in_suffix && matches!(entry.block_id, SEGMENT_BLOCK_ID | OPEN_DIGEST_BLOCK_ID) {
            verified_end = end;
        } else {
            in_suffix = false;
        }
        chain = fold_commit_chain(chain, entry.record_offset, entry.sequence, entry.checksum);
        count += 1;
        old_chain = fold_commit_chain(
            old_chain,
            entry.record_offset,
            entry.sequence,
            entry.checksum,
        );
        old_count += 1;
        cursor = end;
    }
    let named = (summary.count, summary.chain);
    if cursor != marker_offset || ![(count, chain), (old_count, old_chain)].contains(&named) {
        return Ok(SingleBarrierCommit::Until(verified_end));
    }
    Ok(SingleBarrierCommit::Whole)
}

pub(super) fn read_open_digest(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    file_len: u64,
) -> Result<OpenDigest> {
    let entry = frame_open_digest(spec, file, append_start, file_len)?;
    let payload = entry.read_payload_file_with_len(file, file_len)?;
    decode_digest_payload(&payload, append_start, entry.record_offset, file_len)
}

/// Walks the segment chain backwards from the end of the file and materializes
/// the index it describes.
///
/// Every link is checked against the file it claims to describe rather than
/// trusted: the record at each offset must be a segment record, its extent must
/// end exactly where the following link said its coverage began, and the
/// entries it carries must tile its coverage with no gap and no overlap. The
/// oldest link must reach the start of the append log. A chain that fails any
/// of these describes some other file, and the caller falls back to the scan.
///
/// Termination is structural: each link's predecessor offset must be strictly
/// smaller and no smaller than `append_start`, so the walk is bounded by the
/// segments in the file whatever the bytes say.
pub(super) fn walk_segment_chain(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    append_start: u64,
    entries: &mut Vec<RecordIndexEntry>,
    file_len: u64,
) -> Result<ScannedIndex> {
    let mut accounting = ScanAccounting::default();
    accounting.advance(&spec, append_start)?;

    // **Pass one carries the links, not the segments they describe.** This used
    // to collect `(RecordIndexEntry, DecodedSegment)` per link, and a
    // `DecodedSegment` owns the entries it describes — so the whole file's index
    // was materialised here and then materialised again into `scanned.entries`
    // below, two live copies at peak.
    //
    // A `RecordIndexEntry` per link is bounded by the segment count, which is
    // what `ReadLimitKey::Segments` already bounds; the entry arrays are what
    // followed the record count. So the links stay and the segments go: pass one
    // reads each link's fixed `SEGMENT_PREFIX_LEN` prefix for the one number it
    // needs to check that the links join up, and pass two reads the entry array
    // one segment at a time.
    //
    // Keeping the entry also keeps the accounting honest: each segment record's
    // header is read and charged exactly once, as before.
    let mut links: Vec<RecordIndexEntry> = Vec::new();
    // Not `file_len`: with the digest option on, the newest segment is followed
    // by the digest record that closes the same commit point. The digest is
    // kept, not just measured — it is a resident record, so the index this walk
    // produces has to contain it or it is not the index the scan produces.
    let digest = trailing_open_digest(spec, file, append_start, file_len);
    let chain_end = digest
        .as_ref()
        .map_or(file_len, |entry| entry.record_offset);
    let mut next = Some(read_segment_tip_offset(file, append_start, chain_end)?);
    // What the link being read must end at: the end of the chain for the tip,
    // and the coverage start of its successor for every link behind it.
    let mut expected_end = chain_end;
    while let Some(record_offset) = next {
        let entry = match read_record_entry_at(
            &spec,
            file,
            file_len,
            record_offset,
            // A chain link is either wholly there or it is not a link. There is
            // no recoverable tail here and no boundary to truncate back to: the
            // scan owns that decision, and this walk defers to it by failing.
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
        if entry.block_id != SEGMENT_BLOCK_ID
            || entry.block_version != SEGMENT_VERSION
            || entry.flags != RECORD_FLAG_INTERNAL
            || entry.checked_physical_end()? != expected_end
        {
            return Err(Error::InvalidIndexSegment);
        }
        let prefix = entry.read_payload_prefix_file_with_len(file, file_len, SEGMENT_PREFIX_LEN)?;
        let prefix = decode_segment_prefix(&prefix)?;
        if prefix.covered_start < append_start || prefix.covered_start > record_offset {
            return Err(Error::InvalidIndexSegment);
        }
        expected_end = prefix.covered_start;
        next = match entry.prev_same_block_offset {
            Some(previous) if previous >= record_offset || previous < append_start => {
                return Err(Error::InvalidIndexSegment);
            }
            previous => previous,
        };
        let count = u64::try_from(links.len())
            .ok()
            .and_then(|links| links.checked_add(1))
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "segment count",
            })?;
        spec.read_limits.check(ReadLimitKey::Segments, count)?;
        // Link staging also consumes the scan buffer. Otherwise a long chain
        // could grow without bound before the entry-array limit triggers the
        // ordinary open's streaming fallback.
        let link_count =
            usize::try_from(count).map_err(|_| Error::LengthOverflow { value: count })?;
        spec.read_limits
            .check(ReadLimitKey::IndexBytes, index_bytes_for_count(link_count)?)?;
        links.try_reserve(1).map_err(|_| Error::AllocationFailed {
            resource: "segment chain",
            requested: count,
        })?;
        links.push(entry);
    }
    // The oldest link must reach the append log, or records written before the
    // chain began are outside every segment and would be lost.
    if expected_end != append_start {
        return Err(Error::InvalidIndexSegment);
    }

    let mut scanned = ScannedIndex {
        frames_verified: false,
        boundaries: None,
        minimum_sequence: None,
        minimum_sequence_at_commit: None,
        sequences_increasing: true,
        sequence_high_water: None,
        sequence_high_water_at_commit: None,
        newest: ScanTails::new(&spec),
        commit_epoch: 0,
        records: 0,
        record_limit: spec.read_limits.require(ReadLimitKey::Records)?,
        physical_end: None,
        physical_end_at_commit: None,
        base_records: 0,
        base_segment: None,
    };
    // **Pass two, oldest link first, one segment live at a time.** Each link is
    // re-read and decoded here and its entries are moved straight into
    // `scanned`, so the peak is one segment plus the index being built rather
    // than the index twice.
    let mut running = append_start;
    for link in links.into_iter().rev() {
        let payload = link.read_payload_file_with_len(file, file_len)?;
        let segment = decode_segment_payload(spec, &payload, link.record_offset, file_len)?;
        drop(payload);
        // `preceding_records` is the writer's *resident* index position, and
        // the filter below drops exactly what the writer never installed, so
        // the two counts stay comparable with a non-resident block in play.
        let count =
            u64::try_from(entries.len()).map_err(|_| Error::ResourceArithmeticOverflow {
                resource: "record count",
            })?;
        if segment.covered_start != running || segment.preceding_records != count {
            return Err(Error::InvalidIndexSegment);
        }
        for covered in segment.entries {
            running = push_scanned_entry(spec, &mut scanned, entries, covered, running)?;
        }
        // The segment record closes its own coverage, so it sits immediately
        // after the last record it describes.
        if link.record_offset != running {
            return Err(Error::InvalidIndexSegment);
        }
        running = push_scanned_entry(spec, &mut scanned, entries, link, running)?;
    }
    // The digest closes the file the way the tip segment closes the chain, and
    // it is indexed here for the same reason every link is: a scan of these
    // bytes reports it, so a walk that dropped it would hand back a different
    // index for the same file.
    if let Some(digest) = digest {
        if digest.record_offset != running {
            return Err(Error::InvalidIndexSegment);
        }
        running = push_scanned_entry(spec, &mut scanned, entries, digest, running)?;
    }
    if running != file_len {
        return Err(Error::InvalidIndexSegment);
    }
    if !scanned.sequences_increasing && spec.block_residency.iter().any(|block| !block.resident) {
        // The resident-only uniqueness check cannot attest omitted records.
        // The authoritative scan below can replay all sequences on demand.
        return Err(Error::InvalidIndexSegment);
    }
    // Same single witness the scan carries, on the same shape of list
    // a chain is written by this crate but read from a file
    // anyone can hand over.
    validate_unique_sequences(entries)?;
    // The scan ends by cutting its list to the committed prefix, and the walk
    // must not hand back a list the scan would have cut. A chain that tiles the
    // whole append log without a commit marker in it is structurally perfect
    // and still a lie: `truncate_uncommitted_tail_if_needed` runs next, cuts
    // the file to the header, and would leave this handle holding an index of
    // records that are no longer on disk — after which the next append lands on
    // an offset the index already claims and the file is unreadable by either
    // path. Refusing routes it to the scan, which already knows how to truncate
    // and to report the empty index that goes with it.
    if spec.commit_policy.is_transaction_marker()
        && committed_prefix_len(entries) != Some(entries.len())
    {
        return Err(Error::InvalidIndexSegment);
    }
    Ok(scanned)
}

/// Appends one entry to an index under construction, charging the same limits
/// the record scan charges, and reports where the record after it must begin.
pub(super) fn push_scanned_entry(
    spec: FormatSpec,
    scanned: &mut ScannedIndex,
    entries: &mut Vec<RecordIndexEntry>,
    entry: RecordIndexEntry,
    expected_offset: u64,
) -> Result<u64> {
    if entry.record_offset != expected_offset
        || entry.payload_offset
            != expected_offset
                .checked_add(RECORD_HEADER_LEN)
                .ok_or(Error::InvalidIndexSegment)?
    {
        return Err(Error::InvalidIndexSegment);
    }
    let end = entry.checked_physical_end()?;
    // Every record contributes its sequence, its block tail and the physical
    // end of the walk; only a resident one is materialised. The chain carries
    // every record precisely so this filter can happen here rather than on
    // disk.
    scanned.note(&spec, &entry, end)?;
    if record_is_resident(spec, entry.block_id) {
        reserve_scanned_entry(spec, entries)?;
        entries.push(entry);
    }
    Ok(end)
}

/// Whether a record of `block_id` is mirrored in the resident index.
///
/// varlit's own bookkeeping is always resident: the manifest, commit markers,
/// checkpoints and segment records are what the open paths navigate by.
/// The block tails of a generation being rewritten, as of the records already
/// written into it.
///
/// Rebuilds an open digest for a republished generation.
///
/// # The high-water mark counts this record
///
/// `written` holds only the records emitted *before* this one — a republish
/// pushes each entry after writing it — so a maximum over that alone reports
/// the state *before* the digest, which is `next - 1`. A lazy open seeds its
/// writer with `sequence_high_water + 1`, so that number sends the next writer
/// back over the sequence this very record used, and the append after it
/// duplicates a sequence. The file then fails to open at all.
///
/// `own_sequence` closes that. A republish carries every entry's sequence
/// forward unchanged (`updated = source_entry.clone()`), so the digest's own
/// sequence is the source entry's.
///
/// This is the same correction [`VarlitFile::write_open_digest_record`] makes
/// on the append path, and it is a function rather than a line at each site
/// because it was a line at each site: the append path was corrected and the
/// three republish copies were not, all three still carrying the comment that
/// a digest "never describes itself". Measured on a `crc32 +
/// open_digest_on_flush` file of 64 records: the digest sat at sequence 64 and
/// recorded 63, a lazy writer resumed at 64, and the next scan refused the
/// file with `InvalidCanonicalEncoding("duplicate native record sequence")`.
pub(super) fn rebuilt_open_digest_payload(
    spec: FormatSpec,
    written: &RewriteDirectory,
    own_sequence: u64,
    record_offset: u64,
) -> Result<Vec<u8>> {
    if let Some(tails) = written.cached_tails() {
        return encode_digest_payload(
            spec,
            Some(written.maximum_sequence().max(own_sequence)),
            tails,
            record_offset,
        );
    }
    let mut high_water = own_sequence;
    let mut newest = HashMap::<u32, u64>::new();
    for entry in directory_records(written) {
        let entry = entry?;
        high_water = high_water.max(entry.sequence);
        if newest.len() == newest.capacity() && !newest.contains_key(&entry.block_id) {
            newest.try_reserve(1).map_err(|_| Error::AllocationFailed {
                resource: "rewrite block tails",
                requested: (newest.len() as u64 + 1).saturating_mul(32),
            })?;
        }
        newest.insert(entry.block_id, entry.record_offset);
    }
    let mut tails = Vec::new();
    tails
        .try_reserve_exact(newest.len())
        .map_err(|_| Error::AllocationFailed {
            resource: "rewrite digest tails",
            requested: (newest.len() as u64).saturating_mul(16),
        })?;
    tails.extend(newest);
    tails.sort_unstable_by_key(|tail| tail.0);
    encode_digest_payload(spec, Some(high_water), &tails, record_offset)
}

pub(super) fn record_is_resident(spec: FormatSpec, block_id: u32) -> bool {
    block_id >= RESERVED_BLOCK_ID_START || spec.block_is_resident(block_id)
}

/// Charges the record and index-byte ceilings for one more index entry and
/// reserves room for it.
pub(super) fn reserve_scanned_entry(
    spec: FormatSpec,
    entries: &mut Vec<RecordIndexEntry>,
) -> Result<()> {
    let record_count = u64::try_from(entries.len())
        .map_err(|_| Error::ResourceArithmeticOverflow {
            resource: "record count",
        })?
        .checked_add(1)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "record count",
        })?;
    spec.read_limits
        .check(ReadLimitKey::Records, record_count)?;
    let index_bytes = index_bytes_for_count(usize::try_from(record_count).map_err(|_| {
        Error::LengthOverflow {
            value: record_count,
        }
    })?)?;
    spec.read_limits
        .check(ReadLimitKey::IndexBytes, index_bytes)?;
    entries.try_reserve(1).map_err(|_| Error::AllocationFailed {
        resource: "record index",
        requested: index_bytes,
    })
}

/// How many leading entries a transaction-marker format treats as committed.
///
/// The commit marker is the boundary, and everything after it is a writer's
/// unfinished work — with exactly one exception, bounded at one entry. A
/// segment record is appended *after* the marker whose transaction it closes,
/// because open finds the chain at the end of the file and a record behind the
/// segment would hide it. That segment describes only records the marker
/// already committed, so it is inside the boundary rather than past it.
///
/// Returns `None` when the file holds no commit marker, which means nothing in
/// it is committed.
pub(super) fn committed_prefix_len(entries: &[RecordIndexEntry]) -> Option<usize> {
    let position = entries
        .iter()
        .rposition(|entry| entry.block_id == COMMIT_BLOCK_ID)?;
    let kept = position + 1;
    // `entries.len() == kept + 1` was too strict: it kept the segment only when
    // it was the very last entry, so one uncommitted record appended after a
    // flush took the segment down with it. The writer then restarted coverage
    // from the older surviving segment, and every later segment re-covered
    // everything since — an O(N) payload and an O(N) allocation on every flush,
    // until `segment_payload_len` passed `max_record_payload_len` and segments
    // stopped being written at all, silently. The segment describes only
    // records the marker already committed, so keeping it is exactly as safe
    // whatever follows it.
    // The same argument extends to the digest, which is written after the
    // segment for the same reason the segment is written after the marker: both
    // describe only records the marker already committed, so keeping them is
    // exactly as safe whatever follows. The shapes the writer can produce are
    // `[SEGMENT]`, `[DIGEST]` and `[SEGMENT, DIGEST]`, and only those are
    // accepted — a longer run is a file this did not write, and truncating back
    // to the marker is the safe answer for one.
    let mut kept = kept;
    if entries.len() > kept && entries[kept].block_id == SEGMENT_BLOCK_ID {
        kept += 1;
    }
    if entries.len() > kept && entries[kept].block_id == OPEN_DIGEST_BLOCK_ID {
        kept += 1;
    }
    Some(kept)
}

/// Deals with whatever sits past the last commit marker.
///
/// Two answers, and which one applies is the difference between losing a
/// crashed writer's records and keeping them.
///
/// `TruncateTail` (and `Strict`) delete it, which is what varlit has always
/// done. `RecoveryPolicy::MarkTail` keeps it — but only when the file's
/// liveness block says the previous writer never released, because an
/// uncommitted tail left by an *orderly* writer (one that appended and then
/// chose not to commit) is that writer's business and truncating it is the
/// contract it was written under.
///
/// Returns `Some(committed_end)` when it left a tail of whole records in place
/// for the caller to mark. The caller must then mark and re-commit it: a file
/// that ends past its last marker is one the *next* marker would retroactively
/// commit, and that is the whole reason this cannot simply skip the truncate
/// and stop.
pub(super) fn truncate_uncommitted_tail_if_needed<B: ScanBuffer>(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    header_len: u64,
    entries: &B,
    previous_writer_crashed: bool,
) -> Result<Option<u64>> {
    if !spec.commit_policy.is_transaction_marker() {
        return Ok(None);
    }
    let committed_end = entries
        .last_entry()?
        .map(|entry| entry.checked_physical_end())
        .transpose()?
        .unwrap_or(header_len);
    if file.len()? <= committed_end {
        return Ok(None);
    }
    if spec.recovery_policy == RecoveryPolicy::MarkTail && previous_writer_crashed {
        // A record the crash cut short is the expected find in this tail, and
        // after a power loss so is one whose bytes did not all arrive. What
        // is before it is kept. It and what follows never became records of
        // the file: marking commits the tail, and the next barrier would
        // prove a record no read verifies.
        let whole = whole_tail_end(spec, file, committed_end)?;
        if whole < file.len()? {
            file.cut_torn_tail(whole)?;
        }
        return Ok(Some(committed_end));
    }
    file.cut_torn_tail(committed_end)?;
    Ok(None)
}
