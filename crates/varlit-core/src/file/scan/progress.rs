// Scan progress, the windowed reader and resuming a record scan.

// Included by `scan.rs`, whose module it shares.

/// Frames records from `from` to the end of the file.
///
/// `from` is normally the start of the append log, which is also the byte count
/// this charges against `ScanBytes` before framing anything — an open walks the
/// header to reach the log and the ceiling counts those bytes.
///
/// [`VarlitFile::follow`] passes the end of the range it has already framed
/// instead, and charges nothing for the prefix: the bytes before `from` were
/// charged by the open that framed them, and charging them again would make a
/// handle that follows a growing file refuse against a ceiling it never
/// approached. `from` doubles as the initial commit boundary, which is the
/// other half of resuming: a read-only handle's snapshot ends at a commit
/// point, so the tail past it stands or falls on a marker of its own exactly
/// as it would in a scan of the whole file.
/// Private progress for one range. Uncommitted state is never installed in a
/// reader's published snapshot. Failure drops the range and permits a clean retry.
#[derive(Debug)]
pub(super) struct ScanProgress {
    pub(super) from: u64,
    pub(super) next: u64,
    pub(super) scanned: ScannedIndex,
    latest_commit_end: Option<u64>,
    pub(super) all_sequences: Option<super::native_scan::SequenceSet>,
    accounting: ScanAccounting,
}
impl ScanProgress {
    pub(super) fn new(
        spec: FormatSpec,
        from: u64,
        prefix_charge: u64,
        resume_commit_end: Option<u64>,
    ) -> Result<Self> {
        let scanned = ScannedIndex {
            frames_verified: true,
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
        let mut accounting = ScanAccounting::default();
        accounting.advance(&spec, prefix_charge)?;
        Ok(Self {
            from,
            next: from,
            scanned,
            latest_commit_end: resume_commit_end,
            all_sequences: None,
            accounting,
        })
    }
}

impl ScanProgress {
    /// Progress for a new range, built in place of this one: the per-block
    /// tail table is cleared and kept, so a handle that scans again and again
    /// (a follow) does not build it anew each time.
    pub(super) fn renewed(
        self,
        spec: FormatSpec,
        from: u64,
        resume_commit_end: Option<u64>,
    ) -> Result<Self> {
        let mut next = Self::new(spec, from, 0, resume_commit_end)?;
        next.scanned.reuse_tails(self.scanned.newest);
        Ok(next)
    }
}

/// A positional reader for forward scans that keeps a window across absolute
/// seeks.
///
/// `BufReader` drops its buffer on every `SeekFrom::Start`, and a scan seeks to
/// each record's start, so it buffered nothing. This window serves any read
/// that falls inside the last fill, which on a run of small records is the
/// next header, its footer and the headers after it: one positional read per
/// window instead of two per record. Reads at least a window long go straight
/// to the file.
pub(super) struct WindowedReader<'f> {
    file: &'f mut crate::primary_file::PrimaryFile,
    pos: u64,
    window: &'f mut [u8; SCAN_WINDOW],
    start: u64,
    len: usize,
}

const SCAN_WINDOW: usize = 16 * 1024;

/// The buffer a [`WindowedReader`] reads through. A scan run once at open
/// makes its own; a handle that scans again later (a follow) keeps one and
/// lends it to every scan, so a later scan allocates nothing for it.
#[derive(Debug)]
pub(super) struct ScanWindow(Box<[u8; SCAN_WINDOW]>);

impl ScanWindow {
    pub(super) fn new() -> Result<Self> {
        Ok(Self(crate::fallible::try_box([0u8; SCAN_WINDOW])?))
    }
}

impl<'f> WindowedReader<'f> {
    /// The file underneath, for what is not a sequential read. The window is
    /// dropped, since the caller may change what it covered.
    pub(super) fn inner(&mut self) -> &mut crate::primary_file::PrimaryFile {
        self.len = 0;
        self.file
    }

    pub(super) fn new(
        file: &'f mut crate::primary_file::PrimaryFile,
        window: &'f mut ScanWindow,
    ) -> Self {
        Self {
            file,
            pos: 0,
            window: &mut window.0,
            start: 0,
            len: 0,
        }
    }
}

impl Read for WindowedReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let inside = self.pos >= self.start && self.pos < self.start + self.len as u64;
        if !inside {
            if out.len() >= SCAN_WINDOW {
                let n = self.file.read_at(out, self.pos)?;
                self.pos += n as u64;
                return Ok(n);
            }
            let mut filled = 0;
            while filled < SCAN_WINDOW {
                match self
                    .file
                    .read_at(&mut self.window[filled..], self.pos + filled as u64)
                {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            self.start = self.pos;
            self.len = filled;
            if filled == 0 {
                return Ok(0);
            }
        }
        let at = crate::width::bounded(self.pos - self.start, self.len);
        let n = (self.len - at).min(out.len());
        out[..n].copy_from_slice(&self.window[at..at + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for WindowedReader<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let next = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.file.len()?.checked_add_signed(delta),
        };
        self.pos = next.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start")
        })?;
        Ok(self.pos)
    }
}

/// Lets a reader's scan end where the file ended under it, and returns any
/// other error.
///
/// A scan frames up to the length it measured. A writer's recovery can cut
/// the file below that length while the scan runs (the uncommitted tail of a
/// crashed writer, or a torn one), and the read that crosses the cut fails
/// with `UnexpectedEof`, whatever the file's length is by the time anyone
/// looks again: the recovering writer appends straight after it. Nothing a
/// reader may adopt was in what was cut, so a reader ends its scan there, as
/// an open made at the cut would. A writer holds the lock no recovery runs
/// without, so this never applies to it; the one read-only walk a writer
/// makes, its anchored record count, checks the length afterwards.
#[cold]
#[inline(never)]
fn ended_under_the_scan(error: Error, intent: ScanIntent) -> Result<()> {
    let unexpected_end =
        matches!(&error, Error::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof);
    if intent.reads_only() && unexpected_end {
        return Ok(());
    }
    Err(error)
}

pub(super) fn resume_record_scan<B: ScanBuffer>(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    progress: ScanProgress,
    intent: ScanIntent,
    entries: &mut B,
    file_len: u64,
    window: &mut ScanWindow,
) -> Result<ScanProgress> {
    let ScanProgress {
        from,
        next: mut offset,
        mut scanned,
        mut latest_commit_end,
        mut all_sequences,
        mut accounting,
    } = progress;
    let header_len = from;
    let has_nonresident = spec.block_residency.iter().any(|block| !block.resident);
    let mut window = WindowedReader::new(file, window);
    let file = &mut window;
    // Where a recovery ends the file when it drops what follows the newest
    // marker: past the segment and digest written behind that marker, which
    // `committed_prefix_len` keeps too.
    let mut kept_end = latest_commit_end;
    while offset < file_len {
        let partial_boundary = match spec.commit_policy {
            CommitPolicy::None
                if intent == ScanIntent::Recover
                    && spec.recovery_policy == RecoveryPolicy::TruncateTail =>
            {
                Some(offset)
            }
            CommitPolicy::None if intent == ScanIntent::Follow => Some(offset),
            CommitPolicy::None => None,
            CommitPolicy::RecordFooter => Some(offset),
            CommitPolicy::TransactionMarker(_) => Some(latest_commit_end.unwrap_or(header_len)),
        };
        // Before the first marker too: the first transaction of a file is torn
        // by a crash like any later one, and a marker after the damage that
        // proves it was durable is looked for in either case.
        let checksum_boundary = spec
            .commit_policy
            .is_transaction_marker()
            .then(|| latest_commit_end.unwrap_or(header_len));
        // A recovery scan verifies whatever the policy says, because a checksum
        // mismatch is the evidence `RecoveryPolicy::TruncateTail` truncates on:
        // `checksum_boundary` above is only reachable through this check.
        // Dropping it here would turn a recoverable tail into a silently
        // accepted one, which is the failure this whole policy must not create.
        let verify_checksums = intent == ScanIntent::Recover
            || (spec.read_validation().data_crc
                && spec
                    .read_limits
                    .resolve()
                    .effective_integrity_verification()
                    == IntegrityVerification::AtOpen);
        let before_attempt = accounting;
        let read = match read_record_entry_at(
            &spec,
            file,
            file_len,
            offset,
            ScanChecks {
                partial_boundary,
                checksum_boundary,
                verify_checksums,
                follows_writer: intent == ScanIntent::Follow,
            },
            &mut accounting,
        ) {
            Ok(read) => read,
            Err(error) => {
                ended_under_the_scan(error, intent)?;
                accounting = before_attempt;
                break;
            }
        };
        let entry = match read {
            RecordRead::Entry(entry) => entry,
            RecordRead::RecoverableTail(tail) => {
                // The cursor still names this incomplete/damaged frame. A
                // later retry must not charge its extent for a second time.
                accounting = before_attempt;
                if tail.unfinished_storage_append && intent != ScanIntent::Follow {
                    refuse_cut_short_storage(spec, file.inner(), tail.offset, file_len, intent)?;
                }
                match intent {
                    ScanIntent::ReadOnly | ScanIntent::Follow => break,
                    ScanIntent::Recover if spec.recovery_policy == RecoveryPolicy::TruncateTail => {
                        let cut = match kept_end {
                            Some(kept) if latest_commit_end == Some(tail.truncate_to) => kept,
                            _ => tail.truncate_to,
                        };
                        file.inner().cut_torn_tail(cut)?;
                        break;
                    }
                    ScanIntent::Writer if spec.commit_policy.is_transaction_marker() => break,
                    // As for a writer: the step that marks the kept tail cuts
                    // what never became a record.
                    ScanIntent::Recover if spec.recovery_policy == RecoveryPolicy::MarkTail => {
                        break;
                    }
                    // An append of storage the writer had not finished: no
                    // publication names it, so the next writer cuts it off
                    // and appends from where it began.
                    ScanIntent::Writer | ScanIntent::Recover if tail.unfinished_storage_append => {
                        file.inner().cut_torn_tail(tail.offset)?;
                        break;
                    }
                    ScanIntent::Writer | ScanIntent::Recover => {
                        return Err(Error::CorruptTail {
                            offset: tail.offset,
                        });
                    }
                }
            }
        };
        if has_nonresident {
            if all_sequences.is_none()
                && scanned
                    .sequence_high_water
                    .is_some_and(|old| entry.sequence <= old)
            {
                let mut index = super::native_scan::SequenceSet::new()?;
                let mut replay = from;
                let mut replay_accounting = ScanAccounting::default();
                while replay < entry.record_offset {
                    let old = match read_record_entry_at(
                        &spec,
                        file,
                        file_len,
                        replay,
                        ScanChecks {
                            partial_boundary: None,
                            checksum_boundary: None,
                            verify_checksums: false,
                            follows_writer: false,
                        },
                        &mut replay_accounting,
                    )? {
                        RecordRead::Entry(old) => old,
                        RecordRead::RecoverableTail(_) => {
                            return Err(Error::CorruptTail { offset: replay });
                        }
                    };
                    BufferedScan::remember_sequence(&mut index, old.sequence)?;
                    replay = old.checked_physical_end()?;
                }
                all_sequences = Some(index);
            }
            if let Some(index) = &mut all_sequences {
                BufferedScan::remember_sequence(index, entry.sequence)?;
            }
        }
        offset = entry
            .checked_physical_end()
            .map_err(|_| Error::ResourceArithmeticOverflow {
                resource: "record extent",
            })?;
        // Every record contributes its sequence, its block tail and the
        // physical end of the walk even when it is not materialised: the
        // high-water mark is what the next append continues from, the tail is
        // the only way back to a non-resident record, and the end is the byte
        // range a read-only handle may look at. `offset` was just advanced to
        // this record's end.
        scanned.note(&spec, &entry, offset)?;
        let resident = record_is_resident(spec, entry.block_id);
        if resident {
            entries.reserve_entry(spec)?;
        }
        if entry.block_id == INDEX_BLOCK_ID
            && (1..=INDEX_CHECKPOINT_VERSION).contains(&entry.block_version)
        {
            let prefix = entry.read_payload_prefix_file_with_len(
                file.inner(),
                file_len,
                INDEX_CHECKPOINT_PREFIX_LEN,
            )?;
            entries.checkpoint_limits(spec, &prefix)?;
        }
        if entry.block_id == COMMIT_BLOCK_ID {
            latest_commit_end = Some(offset);
            kept_end = latest_commit_end;
        } else if match entry.block_id {
            SEGMENT_BLOCK_ID => latest_commit_end == Some(entry.record_offset),
            OPEN_DIGEST_BLOCK_ID => kept_end == Some(entry.record_offset),
            _ => false,
        } {
            kept_end = Some(offset);
        }
        if resident {
            entries.push_entry(entry)?;
        }
    }
    Ok(ScanProgress {
        from,
        next: offset,
        scanned,
        latest_commit_end,
        all_sequences,
        accounting,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_records_range_at_len<B: ScanBuffer>(
    spec: FormatSpec,
    file: &mut crate::primary_file::PrimaryFile,
    from: u64,
    prefix_charge: u64,
    resume_commit_end: Option<u64>,
    intent: ScanIntent,
    entries: &mut B,
    file_len: u64,
) -> Result<ScannedIndex> {
    entries.reset();
    let mut progress = ScanProgress::new(spec, from, prefix_charge, resume_commit_end)?;
    if !intent.reads_only() && spec.block_residency.iter().any(|block| !block.resident) {
        progress.scanned.boundaries = Some(resident_index::BoundaryProof::new(
            from,
            resident_index::boundary_budget(spec),
        ));
    }
    let mut window = ScanWindow::new()?;
    let mut progress =
        resume_record_scan(spec, file, progress, intent, entries, file_len, &mut window)?;
    entries.finish(spec, &mut progress.scanned)?;
    Ok(progress.scanned)
}
