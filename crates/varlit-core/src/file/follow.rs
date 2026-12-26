// Following a writer: adopting newer publications, checking whether the path
// still names the same file, and reopening. Included into `file.rs` with
// `include!`, so it shares that module's scope.

impl VarlitFile {
    /// Whether the pathname still resolves to the object this handle opened.
    ///
    /// A handle is bound to an *object*, not to a name. The replacement paths
    /// publish by renaming a new file over the pathname, and on a system where
    /// that leaves an open descriptor reading the old object — which is what
    /// makes a republish safe for readers in flight — a handle goes on serving
    /// a complete, self-consistent generation with nothing to announce that a
    /// newer one exists. [`follow`](Self::follow) answers `0` forever there by
    /// design. This is how a caller learns why.
    ///
    /// `false` also for a pathname that no longer exists: the handle is still
    /// readable, but nothing at that name is it.
    ///
    /// `false` also when the object is the same and its contents are not: a
    /// file created again at the same path is emptied and rewritten in
    /// place. A handle with a matrix or keyed storage compares the creation
    /// identity in the metadata record with the one it read at open (one
    /// more read of 16 bytes); [`follow`](Self::follow) makes the same
    /// comparison and returns [`Error::FileRecreated`].
    ///
    /// # `false` does not always mean "republished"
    ///
    /// It means "this name did not resolve to my object", and *any* failure to
    /// reach the name produces it — a descriptor limit, a permission change, a
    /// filesystem that went away. This never errs toward calling a stale handle
    /// fresh, which is the direction that matters, but it does mean a caller
    /// must not treat `false` as proof that a newer generation is there to be
    /// had. Concretely: if [`reopen_readonly`](Self::reopen_readonly) then
    /// fails, keep the handle you have and ask again later. It is still a
    /// complete, self-consistent view; discarding it because a transient
    /// `open` failed loses a working reader to a condition that has already
    /// passed.
    ///
    /// **This is a question, not a subscription.** Varlit does not check on
    /// every read — the check is a syscall and reads are the path that must
    /// stay cheap and take `&self` — so a handle that never asks is never told.
    /// A reader that loops has a natural place to ask (see
    /// [`follow`](Self::follow)); one that does not loop has to decide for
    /// itself when freshness matters.
    ///
    /// # Why the comparison is sound
    ///
    /// It compares the operating system's object identity — device and inode on
    /// Unix, volume and file index on Windows — and those are reused once the
    /// object they named is gone. That cannot fool this check, because *this
    /// handle holds the object open*: a live descriptor pins it, so its
    /// identity cannot be handed to a different file while there is anything
    /// here to compare against.
    ///
    /// # Cost
    ///
    /// One `open` and two metadata calls. Nothing is read and nothing is
    /// framed, so this is cheap enough to ask before each round of a polling
    /// loop — but it *is* a syscall, so it is a question the caller asks rather
    /// than one every read answers.
    pub fn is_current(&self) -> Result<bool> {
        let mine = self.file.object_identity()?;
        // Any failure to reach the pathname is `false`, not an error, and it
        // has to be *any* rather than `NotFound` alone. On Windows a file
        // deleted while this handle still holds it open goes delete-pending
        // with its directory entry intact, and `CreateFile` on that name then
        // fails `ERROR_ACCESS_DENIED` — so mapping only `NotFound` turned the
        // documented "removed pathname answers false" into a hard error on the
        // one platform where the case is easiest to hit, and would have failed
        // the ungated test for it on the Windows CI job.
        //
        // Same shape as `path_resolves_to_object`, which this is the public
        // half of: a name we cannot open is not this object.
        //
        // The cost of "any" is that a *transient* failure — a descriptor limit,
        // a permission change, a network filesystem blip — is reported as
        // "not current" too, and the caller cannot tell it from a republish.
        // That is the safe direction to be wrong in (it never claims a stale
        // handle is fresh), and the rustdoc tells callers what to do about it:
        // a `reopen_readonly` that then fails is a reason to keep the handle
        // and retry, not to discard it.
        Ok(path_resolves_to_object(&self.path, &mine) && self.same_creation()?)
    }

    /// Whether the matrix and keyed storage this handle opened are still
    /// the ones in its file object: `false` once the file was emptied and
    /// created again in place. A handle that opened neither answers `true`.
    fn same_creation(&self) -> Result<bool> {
        let source = matrix_tiles_io::FileTilesRead(&self.file);
        if let Some(tiles) = self.tiles.get()
            && !tiles.same_creation(&source)?
        {
            return Ok(false);
        }
        self.keyed_same_creation()
    }

    /// A fresh read-only handle on whatever the pathname resolves to now.
    ///
    /// The other half of [`is_current`](Self::is_current). The new handle has
    /// independent caches; this reader stays usable until its owner drops it.
    /// Each thread manages its own reader and chooses when to replace it.
    ///
    /// # Which route it takes
    ///
    /// The one this handle is using. A handle that retains a record directory
    /// reopens with one; a handle that keeps none reopens without one, through
    /// the lazy route, so a format carrying `index: header_tails` or an open
    /// digest reopens at a cost that does not grow with the file.
    ///
    /// # Always read-only
    ///
    /// Including from a read-write handle, which is why the name says so. A
    /// second writer is refused by the object lock this one holds, and a read
    /// view of the published generation is the useful thing to hand back.
    pub fn reopen_readonly(&self) -> Result<Self> {
        // The route the handle was opened by: a handle that scanned (or
        // created the file) knows the whole file and reopens by scan; a lazy
        // handle reopens lazily.
        if self.index.is_retained() {
            Self::open_readonly(self.spec, &self.path)
        } else if self.index.whole_file_count().is_some() {
            // Scanned (or created) without a list: rescan, still without one.
            Self::open_readonly_scan(self.spec, &self.path)
        } else {
            Ok(Self::open_readonly_lazy_with_report(self.spec, &self.path)?.0)
        }
    }

    /// Published matrix generation this handle shows. Queries never advance it.
    pub fn matrix_generation(&self) -> Option<u64> {
        self.tiles_read().ok().map(|(tiles, _)| tiles.generation())
    }

    /// The end of the append log this handle reads: everything before it was
    /// published when the handle opened or last followed, and nothing after
    /// it is visible here until [`follow`](Self::follow) adopts it. A paged
    /// read's [`Page::resume`] never passes it.
    pub fn committed_len(&self) -> u64 {
        self.snapshot.len()
    }

    /// Extends this handle to records appended since it opened.
    ///
    /// A handle fixes its snapshot length when it opens, and every read is
    /// positional against that length. Each reader queries through `&self`
    /// while the separate writer appends: a reader can
    /// never observe a record the writer has not finished. The cost is that it
    /// never observes one the writer *has* finished either — measured on a
    /// five-record file grown to fifteen, the open handle went on reporting 6
    /// records while a fresh open of the same path reported 18.
    ///
    /// Follows the committed tail without reopening. With a cooperating current
    /// writer, private pending progress visits only new complete frames; unchanged
    /// polls do not reframe them. Publication revalidates a cached batch once.
    /// Limits apply to that range; recovery or an unknown writer resets the cache.
    ///
    /// Matrix readers also adopt the confirmed page root, even if no record
    /// bytes were appended. Compare `matrix_generation()` to observe that case.
    /// Matrix metadata verification runs again according to the open policy.
    /// Returns the record bytes gained.
    ///
    /// # `0` is not one answer
    ///
    /// Four things produce it, and the return value does not say which:
    ///
    /// 1. Nothing was appended.
    /// 2. Bytes were appended but no commit boundary covers them yet — see
    ///    *Uncommitted records* below.
    /// 3. This handle's generation is finished: the pathname was republished
    ///    and the object this handle holds will never grow again, so every
    ///    later call answers `0` too.
    /// 4. This is a read-write handle, which gains nothing — see the last
    ///    section.
    ///
    /// Only (3) is a reason to do something, and only (3) is durable; (1) and
    /// (2) both resolve on their own when the writer gets there.
    /// [`is_current`](Self::is_current) is what separates it from the rest, and
    /// a streaming reader asks it exactly here, on a path that is idle by
    /// definition:
    ///
    /// ```text
    /// if reader.follow()? == 0 {
    ///     if !reader.is_current()? { reader = reader.reopen_readonly()?; }
    ///     wait();
    /// }
    /// ```
    ///
    /// **That idiom serves a reader that is looping, and only that reader.** A
    /// handle that never calls this — one that opened, and reads on demand
    /// without following anything — is never informed of a republish by any
    /// mechanism varlit has, because a handle learns it only by asking. See
    /// `known-limitations.md` §4.2b for what each shape of reader needs.
    ///
    /// # Uncommitted records are still not visible
    ///
    /// Under a `transaction_marker` policy a record becomes visible when a
    /// marker covers it, exactly as at open — the same `committed_prefix_len`
    /// boundary decides both. A file whose tail is appended but not yet
    /// committed answers `0`, and the same call answers the whole run once the
    /// marker lands.
    ///
    /// # What it deliberately does not do
    ///
    /// **Primary-file replacement requires reopening.** Follow retains the
    /// primary file object this handle opened.
    ///
    /// **A file created again in place requires reopening.** `create` on an
    /// existing path empties and rewrites the same object. A handle with a
    /// matrix or keyed storage sees that the creation identity in the
    /// metadata record is not the one it opened and returns
    /// [`crate::Error::FileRecreated`]; nothing it holds describes the new
    /// file.
    ///
    /// **A matrix advances to the newest published generation.** Follow reads
    /// the matrix's write-ahead ring and adopts the publications it holds,
    /// rebuilding from the tiles when the ring has already dropped frames this
    /// handle had not seen. Reads on a handle that does not follow get
    /// [`crate::Error::SnapshotExpired`] once its generation has left the
    /// ring, instead of a mixed answer. A matrix-only
    /// publication returns zero appended bytes; inspect `matrix_generation()`
    /// to distinguish it.
    ///
    /// **A read-write handle gains nothing and answers `0`.** varlit admits one
    /// writer per object, and that writer's own appends already extend its
    /// snapshot, so its end is the object's end by construction.
    pub fn follow(&mut self) -> Result<u64> {
        let _permit = self.ensure_not_poisoned()?;
        if self.mode == OpenMode::ReadWrite {
            return Ok(0);
        }
        // The matrix first: its ring is read where it is, independent of the
        // record snapshot. A matrix-only publication answers `0`, as before;
        // `matrix_generation()` tells it apart.
        // A file created again in place holds another matrix and other keyed
        // storage at the offsets this handle cached: nothing it holds
        // describes them.
        if !self.same_creation()? {
            return Err(Error::FileRecreated);
        }
        // What an open of the file as it is now would refuse, a follow does
        // not adopt, in any part: checked before the matrix and keyed
        // generations move. Only a format that declares a limit pays for the
        // measurement.
        if self.spec.read_limits.file_len_limit().is_some() {
            self.spec
                .read_limits
                .check_file_len(self.snapshot.file_len()?)?;
        }
        if self.spec.has_matrix_blocks() {
            if self.tiles.get().is_none() {
                self.tiles_read()?;
            } else if let Some(tiles) = self.tiles.get_mut() {
                tiles.follow(&matrix_tiles_io::FileTilesRead(&self.file))?;
            }
        }
        // Keyed storage likewise: its generation is adopted where its ring
        // is, and a keyed-only publication answers `0`.
        self.follow_keyed()?;
        // A log region's records are published with the file's ring (the
        // matrix's, or keyed storage's own in a file without a matrix): the
        // generation just adopted names their end, and the file's length
        // says nothing about them.
        if self.has_log_region() {
            return self.follow_log_region();
        }
        let from = self.snapshot.len();
        if !self.frame_published_records(from)? {
            return Ok(0);
        }
        self.adopt_framed_records(from)
    }

    /// How far this handle trails what the file has published: what
    /// [`follow`](Self::follow) would adopt now, without adopting it.
    ///
    /// `committed_len` is this handle's end ([`Self::committed_len`]);
    /// `records_behind` and `bytes_behind` are the records and bytes past it
    /// up to the newest commit point (under a transaction-marker policy) or
    /// the last whole record (under any other). A record written and not yet
    /// committed is not counted, as `follow` would not adopt it. Bookkeeping
    /// records a commit appends after its marker (segments, open digests)
    /// are not counted either, so `follow` may report a few more bytes.
    ///
    /// The records are framed once: they are kept in the handle's follow
    /// buffer, and the `follow` that adopts them does not read them again.
    /// A read-write handle is never behind. Matrix and keyed generations are
    /// not counted; `matrix_generation` reports those.
    pub fn snapshot_status(&mut self) -> Result<crate::SnapshotStatus> {
        let _permit = self.ensure_not_poisoned()?;
        let from = self.snapshot.len();
        let mut status = crate::SnapshotStatus {
            committed_len: from,
            records_behind: 0,
            bytes_behind: 0,
        };
        if self.mode == OpenMode::ReadWrite {
            return Ok(status);
        }
        if !self.same_creation()? {
            return Err(Error::FileRecreated);
        }
        if self.has_log_region() {
            (status.records_behind, status.bytes_behind) = self.log_region_behind()?;
            return Ok(status);
        }
        if !self.frame_published_records(from)? {
            return Ok(status);
        }
        let pending = self
            .follow_scan
            .as_ref()
            .expect("a framed run is held by the follow scan");
        let progress = pending
            .progress
            .as_ref()
            .expect("pending scan owns progress");
        let end = if self.spec.commit_policy.is_transaction_marker() {
            progress.scanned.physical_end_at_commit.unwrap_or(from)
        } else {
            progress.scanned.physical_end(from)
        };
        status.bytes_behind = end.saturating_sub(from);
        status.records_behind =
            u64::try_from(pending.rows.adoptable_records(self.spec)).unwrap_or(u64::MAX);
        Ok(status)
    }

    /// Frames the records published past `from` into the follow scan, which
    /// keeps them for [`Self::adopt_framed_records`]: `true` when a commit
    /// point makes some of them adoptable. Adopts nothing, so a status query
    /// and the follow after it frame each record once.
    fn frame_published_records(&mut self, from: u64) -> Result<bool> {
        // The object, not the pathname. A rename may have put a different file
        // at the path, and framing *that* file's bytes at this handle's offsets
        // is the one thing this must never do. An idle poll reads the length
        // through the handle it holds; the handle is duplicated only to scan.
        let file_len = self.snapshot.file_len()?;
        if file_len < from {
            return Err(Error::InvalidMatrixLayout);
        }
        if file_len == from {
            return Ok(false);
        }
        // The length this follow frames to, measured after the check above.
        self.spec.read_limits.check_file_len(file_len)?;
        let mut file = self.snapshot.try_clone_file()?;
        let modified = file.raw().metadata()?.modified().ok();
        let mut pending = match self.follow_scan.take() {
            Some(pending) => pending,
            None => crate::__private::try_box(FollowScan::new(self.spec, from, &self.path)?)?,
        };
        let mut progress = pending.progress.take().expect("pending scan owns progress");
        let cached = progress.next > from;
        let epoch = pending.epoch();
        let unchanged_input = progress.from == from
            && pending.observed_len > from
            && file_len == pending.observed_len
            && modified.is_some()
            && modified == pending.observed_modified
            && epoch == pending.writer_epoch;
        if unchanged_input {
            // Nothing new to frame. What was framed is adoptable only when a
            // status query framed a commit point and nothing adopted it yet.
            let adoptable = adoptable_run(self.spec, &progress, from);
            pending.progress = Some(progress);
            self.follow_scan = Some(pending);
            return Ok(adoptable);
        }
        let reusable = progress.from == from
            && file_len >= pending.observed_len
            && (file_len != pending.observed_len || modified == pending.observed_modified)
            && (!cached || (epoch.is_some() && epoch == pending.writer_epoch));
        if !reusable {
            pending.rows.reset();
            progress = progress.renewed(self.spec, from, Some(from))?;
        }
        let resumed = progress.next > from;
        progress = resume_record_scan(
            self.spec,
            &mut file,
            progress,
            ScanIntent::Follow,
            &mut pending.rows,
            file_len,
            &mut pending.window,
        )?;
        // A pending prefix can change before it is committed (replacement or
        // writer recovery). Cached parse state must never authorize publication.
        // Replay once when a new commit is discovered, not on every idle poll.
        if resumed
            && progress
                .scanned
                .physical_end_at_commit
                .is_some_and(|end| end > from)
        {
            pending.rows.rewind_for_replay();
            progress = resume_record_scan(
                self.spec,
                &mut file,
                progress.renewed(self.spec, from, Some(from))?,
                ScanIntent::Follow,
                &mut pending.rows,
                file_len,
                &mut pending.window,
            )?;
        }
        pending.observed_len = file_len;
        pending.observed_modified = modified;
        pending.writer_epoch = epoch;
        let adoptable = adoptable_run(self.spec, &progress, from);
        pending.progress = Some(progress);
        self.follow_scan = Some(pending);
        Ok(adoptable)
    }

    /// Adopts the run [`Self::frame_published_records`] framed and found
    /// adoptable: the records up to its commit point join this handle.
    fn adopt_framed_records(&mut self, from: u64) -> Result<u64> {
        let mut pending = self
            .follow_scan
            .take()
            .expect("a framed run is held by the follow scan");
        let mut progress = pending.progress.take().expect("pending scan owns progress");
        pending.rows.finish(self.spec, &mut progress.scanned)?;
        let ScanProgress {
            scanned,
            all_sequences,
            ..
        } = progress;
        drop(all_sequences);
        let framed = &pending.rows;
        let logical_len = scanned.physical_end(from);
        if logical_len <= from {
            // A matrix generation can advance without a record commit marker.
            return Ok(0);
        }
        // Sequences are file-global and strictly increasing, and the scan's own
        // uniqueness check only sees the run it framed. The run begins after
        // everything this handle already holds, so its lowest sequence must
        // too. This is the check that the run really is this object's
        // continuation rather than bytes that came from somewhere else.
        let last_entry = framed.last_entry()?;
        if scanned
            .minimum_sequence
            .is_some_and(|lowest| match self.sequence_state {
                SequenceState::Available(next) => lowest < next,
                SequenceState::Exhausted => true,
            })
        {
            return Err(Error::InvalidCanonicalEncoding(
                "followed records repeat a sequence this handle already holds",
            ));
        }
        let mut next_progress = ScanProgress::new(self.spec, logical_len, 0, Some(logical_len))?;
        let snapshot = self.snapshot.with_len(logical_len)?;
        // A handle that keeps a list, or only a whole-file count, takes the
        // new records in; `extend` stores rows or bumps the count.
        if self.index.whole_file_count().is_some() {
            let first = self.index.len();
            let holding = first.checked_add(framed.record_count()).ok_or(
                Error::ResourceArithmeticOverflow {
                    resource: "record count",
                },
            )?;
            self.spec
                .read_limits
                .check(ReadLimitKey::Records, holding as u64)?;
            let mut segment = self.segment_cursor;
            for (at, entry) in framed.entries().enumerate() {
                let entry = entry?;
                segment.note_appended(first + at, entry.block_id, entry.checked_physical_end()?);
            }
            // Fallible staging ends here. On scratch I/O failure extend rolls
            // back its logical length, preserving the complete old snapshot.
            self.index.extend(framed.entries())?;
            self.segment_cursor = segment;
        }
        self.snapshot = snapshot;
        // The entries just installed describe records past the end the old
        // snapshot allowed, and a read beyond a snapshot's logical length is
        // refused rather than served.
        let snapshot = self.snapshot.clone();
        self.index.rebind(snapshot);
        // Merged, not replaced: a block with no record in this range keeps the
        // tail it already had.
        for (block_id, record_offset) in scanned.newest_pairs() {
            self.block_tails.note_appended(block_id, record_offset);
        }
        self.sequence_state = scanned.sequence_state();
        if let Some(entry) = last_entry {
            self.last_resident_block_id = Some(entry.block_id);
        }
        // A record just adopted may be the newest of its key.
        self.keyed_tails.invalidate_all();
        // Chunk records in the adopted run, filed into the directory if this
        // handle built one; read before the run's rows are released.
        pending.rows.reset();
        next_progress.scanned.reuse_tails_of(scanned);
        pending.progress = Some(next_progress);
        self.follow_scan = Some(pending);
        // And a matrix chunk record is an ordinary append-log record, so a run
        // may have brought new chunks. They are filed into the directory
        // rather than the directory being dropped: a dropped one is rebuilt
        // by walking the whole file on the next cell read, once per follow.
        // (A matrix generation that advanced without records leaves the
        // directory alone: it is built from records only.)
        Ok(logical_len - from)
    }
}

/// Whether a framed run holds records a follow adopts: under a
/// transaction-marker policy those up to a commit point past `from`, under
/// any other policy every whole record framed past it.
fn adoptable_run(spec: FormatSpec, progress: &ScanProgress, from: u64) -> bool {
    if spec.commit_policy.is_transaction_marker() {
        progress
            .scanned
            .physical_end_at_commit
            .is_some_and(|end| end > from)
    } else {
        progress.scanned.physical_end(from) > from
    }
}
