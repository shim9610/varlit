// The scanned record index and the tails it keeps per block.

// Included by `scan.rs`, whose module it shares.

#[derive(Clone, Copy, Debug)]
struct ScanTail {
    offset: u64,
    before_epoch: u64,
    epoch: u64,
}

// Formats without transaction markers never need a rollback copy per block.
// Keep their original one-offset table; marker formats retain the epoch journal.
#[derive(Debug)]
enum ScanTails {
    Current(HashMap<u32, u64>),
    WithCommitHistory(HashMap<u32, ScanTail>),
}

impl ScanTails {
    fn new(spec: &FormatSpec) -> Self {
        if spec.commit_policy.is_transaction_marker() {
            Self::WithCommitHistory(HashMap::new())
        } else {
            Self::Current(HashMap::new())
        }
    }

    /// Empties the table and keeps what it allocated.
    fn clear(&mut self) {
        match self {
            Self::Current(map) => map.clear(),
            Self::WithCommitHistory(map) => map.clear(),
        }
    }

    /// Makes room for `blocks` tails, so a scan of a schema with that many
    /// block identities never grows the table.
    fn reserve(&mut self, blocks: usize) -> Result<()> {
        let failed = |_| Error::AllocationFailed {
            resource: "scan block tails",
            requested: (blocks as u64).saturating_mul(128),
        };
        match self {
            Self::Current(map) => map
                .try_reserve(blocks.saturating_sub(map.len()))
                .map_err(failed),
            Self::WithCommitHistory(map) => map
                .try_reserve(blocks.saturating_sub(map.len()))
                .map_err(failed),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Current(map) => map.len(),
            Self::WithCommitHistory(map) => map.len(),
        }
    }

    fn update(&mut self, id: u32, offset: u64, epoch: u64) -> bool {
        match self {
            Self::Current(map) => match map.get_mut(&id) {
                Some(tail) => {
                    *tail = offset;
                    true
                }
                None => false,
            },
            Self::WithCommitHistory(map) => match map.get_mut(&id) {
                Some(tail) => {
                    if tail.epoch != epoch {
                        tail.before_epoch = tail.offset;
                        tail.epoch = epoch;
                    }
                    tail.offset = offset;
                    true
                }
                None => false,
            },
        }
    }

    fn insert(&mut self, id: u32, tail: ScanTail) -> Result<()> {
        fn reserve<V>(map: &mut HashMap<u32, V>, id: u32) -> Result<()> {
            if map.len() == map.capacity() && !map.contains_key(&id) {
                map.try_reserve(1).map_err(|_| Error::AllocationFailed {
                    resource: "scan block tails",
                    requested: (map.len() as u64 + 1).saturating_mul(128),
                })?;
            }
            Ok(())
        }
        match self {
            Self::Current(map) => {
                reserve(map, id)?;
                map.insert(id, tail.offset);
            }
            Self::WithCommitHistory(map) => {
                reserve(map, id)?;
                map.insert(id, tail);
            }
        }
        Ok(())
    }

    fn rollback(&mut self, epoch: u64) {
        match self {
            Self::Current(map) => map.clear(),
            Self::WithCommitHistory(map) => map.retain(|_, tail| {
                if tail.epoch == epoch {
                    tail.offset = tail.before_epoch;
                }
                tail.offset != 0
            }),
        }
    }

    fn pairs(&self) -> impl Iterator<Item = (u32, u64)> + '_ {
        let (current, history) = match self {
            Self::Current(map) => (Some(map), None),
            Self::WithCommitHistory(map) => (None, Some(map)),
        };
        current
            .into_iter()
            .flat_map(|map| map.iter().map(|(id, offset)| (*id, *offset)))
            .chain(
                history
                    .into_iter()
                    .flat_map(|map| map.iter().map(|(id, tail)| (*id, tail.offset))),
            )
    }
}

impl ScannedIndex {
    /// Takes over an earlier scan's tail table, emptied, in place of this
    /// one's empty table: a table only allocates once.
    fn reuse_tails(&mut self, mut tails: ScanTails) {
        if std::mem::discriminant(&tails) == std::mem::discriminant(&self.newest) {
            tails.clear();
            self.newest = tails;
        }
    }

    /// [`Self::reuse_tails`] from a finished scan.
    pub(super) fn reuse_tails_of(&mut self, finished: ScannedIndex) {
        self.reuse_tails(finished.newest);
    }

    /// Makes room for one tail per block identity the schema and the format
    /// itself use.
    pub(super) fn reserve_tails(&mut self, spec: &FormatSpec) -> Result<()> {
        // The schema's blocks plus the format's own (index checkpoint,
        // commit marker, segment, digest and the rest).
        self.newest
            .reserve(spec.block_residency.len().saturating_add(8))
    }

    /// Records one record's contribution to the parts that outlive filtering.
    ///
    /// `physical_end` is where this record ends, which both call sites already
    /// hold: the segment walk computes it one statement earlier as the offset
    /// the next record must begin at, and the scan assigns it to `offset` five
    /// lines earlier for the same reason. Neither pays a new computation.
    pub(super) fn note(
        &mut self,
        spec: &FormatSpec,
        entry: &RecordIndexEntry,
        physical_end: u64,
    ) -> Result<()> {
        let records = self
            .records
            .checked_add(1)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "record count",
            })?;
        if let Some(limit) = self.record_limit
            && records > limit
        {
            return Err(Error::LimitExceeded {
                resource: ReadLimitKey::Records.resource(),
                actual: records,
                limit,
            });
        }
        if !self
            .newest
            .update(entry.block_id, entry.record_offset, self.commit_epoch)
        {
            // Declared/internal IDs are bounded by the trusted schema. Only
            // unknown IDs let file bytes grow this table independently of it.
            // Bound that expansion without changing tiny payload/directory
            // budgets for known schemas. Include table slack, rehash overlap
            // and the sorted tail vector produced at end.
            let bytes = (self.newest.len() as u64 + 1)
                .checked_mul(128)
                .and_then(|n| n.checked_add(64))
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "scan block tails",
                })?;
            if spec.block(entry.block_id).is_none() && !INTERNAL_BLOCK_IDS.contains(&entry.block_id)
            {
                spec.read_limits
                    .check(ReadLimitKey::MaterializedBytes, bytes)?;
            }
            self.newest.insert(
                entry.block_id,
                ScanTail {
                    offset: entry.record_offset,
                    before_epoch: 0,
                    epoch: self.commit_epoch,
                },
            )?;
        }
        if let Some(boundaries) = &mut self.boundaries
            && boundaries.note(entry.record_offset, physical_end).is_err()
        {
            // Retaining a certificate is optional. Failure keeps the full
            // source scan authoritative and uses the existing cold proof
            // path only if a later mutation actually requires one.
            self.boundaries = None;
        }
        self.records = records;
        self.sequences_increasing &= self
            .sequence_high_water
            .is_none_or(|old| old < entry.sequence);
        self.minimum_sequence = Some(
            self.minimum_sequence
                .map_or(entry.sequence, |old| old.min(entry.sequence)),
        );
        self.sequence_high_water = Some(
            self.sequence_high_water
                .map_or(entry.sequence, |seen| seen.max(entry.sequence)),
        );
        self.physical_end = Some(physical_end);
        if entry.block_id == COMMIT_BLOCK_ID {
            self.minimum_sequence_at_commit = self.minimum_sequence;
            self.sequence_high_water_at_commit = self.sequence_high_water;
            self.physical_end_at_commit = self.physical_end;
            self.commit_epoch = entry.record_offset;
        }
        Ok(())
    }

    /// Drops the recovered state to what survives a commit-boundary truncation.
    ///
    /// `entries` is the surviving resident list. Everything non-resident that
    /// survives sits at or before the newest commit marker, so the snapshots
    /// taken there bound it; the one record that survives *past* the marker is
    /// the trailing segment, which is resident and therefore in `entries`.
    pub(super) fn commit_boundary_applied(&mut self, entries: &[RecordIndexEntry]) -> Result<()> {
        self.minimum_sequence = self
            .minimum_sequence_at_commit
            .into_iter()
            .chain(entries.iter().map(|entry| entry.sequence))
            .min();
        let surviving = entries.iter().map(|entry| entry.sequence).max();
        self.sequence_high_water = match (self.sequence_high_water_at_commit, surviving) {
            (Some(at_commit), Some(resident)) => Some(at_commit.max(resident)),
            (at_commit, resident) => at_commit.or(resident),
        };
        // `max`, not "take the marker's end": `committed_prefix_len`
        // deliberately keeps one trailing SEGMENT_BLOCK_ID record past the
        // marker, and that record's bytes are inside the boundary too.
        let surviving_end = entries
            .last()
            .map(RecordIndexEntry::checked_physical_end)
            .transpose()?;
        self.physical_end = match (self.physical_end_at_commit, surviving_end) {
            (Some(at_commit), Some(resident)) => Some(at_commit.max(resident)),
            (at_commit, resident) => at_commit.or(resident),
        };
        if let Some(boundaries) = &mut self.boundaries
            && boundaries
                .truncate_to(self.physical_end.unwrap_or(boundaries.start()))
                .is_err()
        {
            self.boundaries = None;
        }
        self.newest.rollback(self.commit_epoch);
        for entry in entries {
            self.newest.insert(
                entry.block_id,
                ScanTail {
                    offset: entry.record_offset,
                    before_epoch: 0,
                    epoch: self.commit_epoch,
                },
            )?;
        }
        Ok(())
    }

    /// Orders the collected tails exactly once.
    /// Starts this scan's state from an anchor's summary: the tails, the
    /// sequence high-water mark and the record count of everything before
    /// it. Those records were not framed by this open, and they count toward
    /// `max_records` all the same: the walk continues the count from theirs,
    /// so the limit is met or passed as it would be from the header.
    fn seed_from_anchor(&mut self, summary: &crate::anchor::AnchorSummary) -> Result<()> {
        if let Some(limit) = self.record_limit
            && summary.records_before > limit
        {
            return Err(Error::LimitExceeded {
                resource: ReadLimitKey::Records.resource(),
                actual: summary.records_before,
                limit,
            });
        }
        self.records = summary.records_before;
        for &(id, offset) in &summary.tails {
            self.newest.insert(
                id,
                ScanTail {
                    offset,
                    before_epoch: offset,
                    epoch: 0,
                },
            )?;
        }
        self.sequence_high_water = summary.sequence_high_water;
        self.sequence_high_water_at_commit = summary.sequence_high_water;
        self.frames_verified = false;
        Ok(())
    }

    pub(super) fn block_tails(&self) -> Result<BlockTails> {
        let mut tails = Vec::new();
        tails
            .try_reserve_exact(self.newest.len())
            .map_err(|_| Error::AllocationFailed {
                resource: "scan block tails",
                requested: (self.newest.len() as u64).saturating_mul(16),
            })?;
        tails.extend(self.newest_pairs());
        tails.sort_unstable_by_key(|tail| tail.0);
        Ok(BlockTails::from_sorted(tails))
    }

    /// The same tails, for a caller holding a `BlockTails` to merge them into
    /// rather than one to replace.
    ///
    /// [`VarlitFile::follow`] is that caller: it frames a *range*, so a block
    /// with no record in the range has no entry here and must keep the tail it
    /// already had. Replacing wholesale would report every such block as having
    /// no records at all.
    pub(super) fn newest_pairs(&self) -> impl Iterator<Item = (u32, u64)> + '_ {
        self.newest.pairs()
    }

    pub(super) fn sequence_state(&self) -> SequenceState {
        match self.sequence_high_water {
            None => SequenceState::Available(0),
            Some(u64::MAX) => SequenceState::Exhausted,
            Some(sequence) => SequenceState::Available(sequence + 1),
        }
    }

    /// The byte range a handle opened on this scan may read.
    ///
    /// `append_start` is the answer for a file whose append log the walk found
    /// empty — the header is all there is.
    pub(super) fn physical_end(&self, append_start: u64) -> u64 {
        self.physical_end.unwrap_or(append_start)
    }
}

/// Whether this open may try the segment chain instead of the record scan.
///
/// **`segment_on_flush` is deliberately not consulted.** It is the *writer's*
/// policy — whether flushing appends a segment — and asking it here made the
/// reader consult its own configuration instead of the file in front of it: a
/// file written with a chain, opened by a spec that does not declare one, had
/// its index ignored and was walked header-to-EOF. The chain is a property of
/// the bytes, so the bytes decide. `load_index_from_segments` already answers
/// `Ok(None)` for a file whose chain does not describe it, and
/// `read_segment_tip_offset` costs one seek and a 40-byte read to find that
/// out, so a file without a chain pays that and falls back to the scan.
///
/// The other two conditions are about what the scan does that the walk does
/// not, and they stay: a recovery open exists to look at every record, and
/// `AtOpen` verification is a promise to checksum every record at open.
pub(super) fn segment_chain_open_is_allowed(spec: FormatSpec, intent: ScanIntent) -> bool {
    let _ = spec.index_policy.segment_on_flush;
    intent != ScanIntent::Recover
        && (spec.read_limits.read_validation == Some(crate::ReadValidation::TRUSTED)
            || spec
                .read_limits
                .resolve()
                .effective_integrity_verification()
                != IntegrityVerification::AtOpen)
}

pub(super) fn load_generation_index<B: ScanBuffer>(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    header_len: u64,
    intent: ScanIntent,
    out: &mut B,
) -> Result<ScannedIndex> {
    load_generation_index_until(spec, file, header_len, intent, out, None)
}

/// How many newest markers in a row an open takes for torn appends before
/// it takes them for damage. A crash tears the markers of the transactions
/// it interrupted, which are few.
const LOST_MARKERS: usize = 16;

/// [`load_generation_index`] ending at `until` instead of the file's
/// length when it is given: a linked-commit writer's committed end, which it
/// finds before it loads anything (see `linked_commit::committed_end`).
pub(super) fn load_generation_index_until<B: ScanBuffer>(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    header_len: u64,
    intent: ScanIntent,
    out: &mut B,
    until: Option<u64>,
) -> Result<ScannedIndex> {
    let end = match until {
        Some(end) => end,
        None => file.len()?,
    };
    let scanned = load_committed_index(spec, file, header_len, intent, out, end)?;
    if intent.reads_only() || !spec.commit_policy.is_transaction_marker() {
        return Ok(scanned);
    }
    // The segment and the digest behind the newest marker are kept with it,
    // and nothing proves them stored. A writer that continued past a torn one
    // would have the next commit prove a record that does not verify.
    match torn_suffix_start(spec, file, end, &scanned)? {
        Some(torn) => load_committed_index(spec, file, header_len, intent, out, torn),
        None => Ok(scanned),
    }
}

/// [`load_generation_index_until`] up to the newest commit point.
fn load_committed_index<B: ScanBuffer>(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    header_len: u64,
    intent: ScanIntent,
    out: &mut B,
    end: u64,
) -> Result<ScannedIndex> {
    let scanned = match load_generation_index_to(spec, file, header_len, intent, out, end) {
        Ok(scanned) => scanned,
        Err(error) => {
            let Some(cut) = unpublished_storage_start(spec, file, header_len, end, &error)? else {
                return Err(error);
            };
            if !intent.reads_only() {
                file.cut_torn_tail(cut)?;
            }
            load_generation_index_to(spec, file, header_len, intent, out, cut)?
        }
    };
    // A marker known durable is in every index of this file that is whole.
    // A walk that ended before it met damage, not a torn append, so the
    // records after the damage are neither hidden nor cut.
    if let Some(durable) = file.durable_marker()?
        && scanned.block_tails()?.tail(COMMIT_BLOCK_ID) < Some(durable)
    {
        let offset = first_damaged_record(spec, file, header_len, end, durable)?
            .map_or(durable, |(offset, _)| offset);
        return Err(Error::ChecksumMismatch { offset });
    }
    if !spec.commit_policy.single_barrier() {
        if intent.reads_only()
            || !spec.commit_policy.is_transaction_marker()
            || spec.commit_policy.linked()
        {
            return Ok(scanned);
        }
        // A writer continues past whole records only: what the newest marker
        // does not name proven is read back, and the file ends before the
        // first record that does not verify (`unproven_records_end`). A
        // newest marker that is itself torn leaves the one before it to say
        // what is proven.
        //
        // `mark_tail` keeps the records after the last commit that frame.
        // What starts at a record that does not verify is not such a tail:
        // it is cut here, where every other policy cuts it with the
        // uncommitted tail, so that the marking walk and the next open meet
        // the same file. The cut waits for the walk to end, so an open that
        // refuses the file has not shortened it.
        let cut = spec.recovery_policy == RecoveryPolicy::MarkTail;
        let whole = end;
        let (mut scanned, mut end) = (scanned, end);
        let mut refused = true;
        for _ in 0..LOST_MARKERS {
            let Some(marker) = scanned.block_tails()?.tail(COMMIT_BLOCK_ID) else {
                refused = false;
                break;
            };
            let Some(torn) = unproven_records_end(spec, file, header_len, end, marker)? else {
                refused = false;
                break;
            };
            end = torn;
            scanned = load_generation_index_to(spec, file, header_len, intent, out, end)?;
            if torn != marker {
                refused = false;
                break;
            }
        }
        if refused && let Some(offset) = scanned.block_tails()?.tail(COMMIT_BLOCK_ID) {
            return Err(Error::ChecksumMismatch { offset });
        }
        if cut && end != whole {
            file.cut_torn_tail(end)?;
        }
        return Ok(scanned);
    }
    // A single-barrier commit is only a commit point once its transaction
    // verifies. If it does not, the file ends where the last transaction known
    // to be durable ends: rescan to there, so every open (and a writer's tail
    // truncation) sees exactly that prefix.
    //
    // A newest marker that is itself torn commits nothing: the file is read
    // as ending where that marker starts, and the marker before it is the
    // one to verify. A crash tears the markers of the transactions it
    // interrupted, which are few; more of them in a row than this is damage.
    let (mut scanned, mut end) = (scanned, end);
    for _ in 0..LOST_MARKERS {
        let Some(marker) = scanned.block_tails()?.tail(COMMIT_BLOCK_ID) else {
            return Ok(scanned);
        };
        match verify_single_barrier_commit(spec, file, header_len, end, marker)? {
            SingleBarrierCommit::Whole => return Ok(scanned),
            SingleBarrierCommit::Until(durable_end) => {
                return load_generation_index_to(spec, file, header_len, intent, out, durable_end);
            }
            SingleBarrierCommit::MarkerLost => {
                end = marker;
                scanned = load_generation_index_to(spec, file, header_len, intent, out, end)?;
            }
        }
    }
    match scanned.block_tails()?.tail(COMMIT_BLOCK_ID) {
        Some(offset) => Err(Error::ChecksumMismatch { offset }),
        None => Ok(scanned),
    }
}

/// Reads a primary file for [`crate::matrix_tiles::wal::acknowledged_len`].
///
/// The ring may be the record that runs past the end of the file. It then
/// reads as zeros where the file has nothing, so its header and the frames
/// that are there still say what was published.
struct WalkedFile<'a> {
    file: &'a SnapshotFile,
    ring_end: u64,
}

impl crate::matrix_tiles::store::TileSource for WalkedFile<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let held = usize::try_from(self.file.len().saturating_sub(offset))
            .map_or(buf.len(), |held| held.min(buf.len()));
        let (held, missing) = buf.split_at_mut(held);
        missing.fill(0);
        if held.is_empty() {
            return Ok(());
        }
        self.file.read_exact_at(offset, held)
    }
    fn len(&self) -> Result<u64> {
        Ok(self.file.len().max(self.ring_end))
    }
}

/// How long the file was when what its ring publishes was made durable.
/// `None` when the file has no ring, and when the ring does not say or does
/// not read back. It speaks for the storage of every file, and for the
/// records beside it where [`FormatSpec::ring_bounds_the_log`]. An answer of
/// `enough` or more may be less than the ring could say.
#[cold]
#[inline(never)]
fn acknowledged_storage_len(
    spec: FormatSpec,
    file: &crate::primary_file::PrimaryFile,
    header_len: u64,
    end: u64,
    enough: u64,
) -> Result<Option<u64>> {
    let region = appends_only_storage(spec);
    if spec.keyed_storage.is_none() && !spec.has_matrix_blocks() {
        return Ok(None);
    }
    let snapshot = SnapshotFile::from_file_with_len(file.try_clone()?, end)?;
    // The first record is the metadata that names the ring.
    let Some(meta) = header_len.checked_add(RECORD_HEADER_LEN) else {
        return Ok(None);
    };
    let keyed = !spec.has_matrix_blocks() && spec.keyed_storage.is_some();
    let mut bytes = [0u8; 80];
    if meta
        .checked_add(bytes.len() as u64)
        .is_none_or(|at| at > end)
    {
        return Ok(None);
    }
    snapshot.read_exact_at(meta, &mut bytes)?;
    let ring = if keyed {
        crate::keyed_heap::ring_of_metadata(&bytes)
    } else {
        crate::matrix_tiles::geometry::ring_of_metadata(&bytes)
    };
    let Some(ring) = ring else {
        return Ok(None);
    };
    let Some(ring_end) = ring.0.checked_add(ring.1) else {
        return Ok(None);
    };
    let walked = WalkedFile {
        file: &snapshot,
        ring_end,
    };
    match crate::matrix_tiles::wal::acknowledged_len(&walked, ring, region, enough) {
        Err(Error::Io(error)) => Err(Error::Io(error)),
        Ok(needed) => Ok(needed),
        Err(_) => Ok(None),
    }
}

/// The length a writer's open may take for whole without reading it: what the
/// ring of a file whose storage it bounds has published, or part of it that
/// reaches `enough`. `end` for every other file, and for a ring that does not
/// say.
fn published_storage_end(
    spec: FormatSpec,
    file: &crate::primary_file::PrimaryFile,
    header_len: u64,
    end: u64,
    enough: u64,
) -> Result<u64> {
    if !(appends_only_storage(spec) || spec.ring_bounds_the_log()) {
        return Ok(end);
    }
    Ok(acknowledged_storage_len(spec, file, header_len, end, enough)?.unwrap_or(end))
}

/// Refuses a file whose last record runs past its end and starts before the
/// length the ring says was durable: that record is published storage a copy
/// or a truncation cut short, or whose length is damaged, not the unfinished
/// append of a crash.
///
/// The ring of an earlier release does not say. There a header that does not
/// verify with anything but zeros after it is damage to storage in use.
#[cold]
#[inline(never)]
pub(super) fn refuse_cut_short_storage(
    spec: FormatSpec,
    file: &crate::primary_file::PrimaryFile,
    offset: u64,
    end: u64,
    intent: ScanIntent,
) -> Result<()> {
    let Some(start) = file.log_start() else {
        return Ok(());
    };
    let mut says = false;
    // A writer may be publishing while a reader looks, so a reader asks again
    // before it believes that the ring names more than the file holds.
    for _ in 0..if intent.reads_only() { 3 } else { 1 } {
        let needed = acknowledged_storage_len(spec, file, start, end, u64::MAX)?;
        says = needed.is_some();
        if !says {
            break;
        }
        let lost = needed.is_some_and(|needed| needed > offset);
        // A writer may also have grown the file since the reader measured it:
        // only one that is still shorter lost anything.
        if !lost || intent.reads_only() && needed <= Some(file.unbounded_len()?) {
            return Ok(());
        }
    }
    if says {
        return Err(Error::CorruptTail { offset });
    }
    let mut source = file.try_clone()?;
    if end.saturating_sub(offset) < RECORD_HEADER_LEN {
        return Ok(());
    }
    source.seek(SeekFrom::Start(offset))?;
    let mut accounting = ScanAccounting::default();
    if let Ok(entry) = read_record_header(&mut source, offset)
        && entry.is_storage_record()
        && !storage_header_is_whole(spec, &mut source, &entry)?
        && !storage_append_lost(&mut source, end, offset, &mut accounting, spec)?
    {
        return Err(Error::ChecksumMismatch { offset });
    }
    Ok(())
}

/// Where the appends of a file that nothing acknowledged depends on start,
/// when the walk of the file failed with `error` among them.
///
/// A file whose log is a region appends storage only, and so does one whose
/// ring bounds its log ([`FormatSpec::ring_bounds_the_log`]) but for the odd
/// record of an application. Several appends may be pending when the power is
/// lost: any of them can be torn, or lost with a later one kept. The ring
/// says how much of the file its publications need (`acknowledged_len`). When
/// every record before that length is whole, what follows is unpublished and
/// is cut like the torn last append. Damage before it, or a ring that does
/// not tell, leaves `error` standing.
#[cold]
#[inline(never)]
fn unpublished_storage_start(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    header_len: u64,
    end: u64,
    error: &Error,
) -> Result<Option<u64>> {
    if matches!(error, Error::Io(_) | Error::LimitExceeded { .. }) {
        return Ok(None);
    }
    let region = appends_only_storage(spec);
    if !(region || spec.ring_bounds_the_log()) {
        return Ok(None);
    }
    let Some(needed) = acknowledged_storage_len(spec, file, header_len, end, u64::MAX)? else {
        return Ok(None);
    };
    let mut accounting = ScanAccounting::default();
    let checks = ScanChecks {
        partial_boundary: None,
        checksum_boundary: None,
        // A record of an append log is checked: one that did not arrive
        // whole is where the cut is.
        verify_checksums: !region,
        follows_writer: false,
    };
    let mut offset = header_len;
    // Past `needed` a region file has storage only, which nothing names. The
    // log of any other file may hold whole records an application appended
    // and did not sync: the cut is at the first that is not whole.
    while offset < if region { needed } else { end } {
        match read_record_entry_at(&spec, file, end, offset, checks, &mut accounting) {
            Ok(RecordRead::Entry(entry)) => offset = entry.checked_physical_end()?,
            Err(Error::Io(error)) => return Err(Error::Io(error)),
            Ok(RecordRead::RecoverableTail(_)) | Err(_) if offset < needed => return Ok(None),
            Ok(RecordRead::RecoverableTail(_)) | Err(_) => break,
        }
    }
    Ok((offset < end).then_some(offset))
}
