// Flushing, committing, syncing, checkpointing and closing a writer.

// Included by `append.rs`, whose module it shares.

impl VarlitFile {
    /// Hands buffered bytes to the operating system and closes a commit point. A
    /// read-write handle of a format that commits on flush first appends a commit marker
    /// over the records appended since the last one. Requests no storage barrier; see
    /// [`Self::sync`].
    pub fn flush(&mut self) -> Result<crate::CommitOutcome> {
        let _permit = self.ensure_not_poisoned()?;
        self.write_embedded_manifest_if_needed()?;
        let mut committed = None;
        // First, before the checkpoint and before the marker. A chunk is an
        // ordinary record: writing the chunk after the marker would leave it outside the
        // committed prefix, and writing it after the checkpoint would leave it out
        // of the index that checkpoint serialises.
        if self.mode == OpenMode::ReadWrite
            && self.spec.commit_policy.marker_on_flush()
            && self.has_uncommitted_since_last_commit()
        {
            committed = Some(self.write_commit_marker()?);
        }
        // Last, and after the marker: the chain is found from the end of the
        // file, so anything appended behind this record hides it.
        self.close_commit_point();
        self.file.flush()?;
        self.publish_visible_end(false);
        Ok(self.commit_outcome(committed))
    }

    /// Commits what was appended since the last commit, without a barrier.
    /// [`crate::CommitOutcome::Split`] when the writer committed pieces of it on
    /// its own because the transaction reached the format's
    /// [`crate::TransactionLimit`].
    pub fn commit(&mut self) -> Result<crate::CommitOutcome> {
        let info = self.commit_marker()?;
        Ok(self.commit_outcome(Some(info)))
    }

    /// [`Self::commit`], durable: the marker and everything before it are
    /// behind a barrier when this returns.
    pub fn commit_durable(&mut self) -> Result<crate::CommitOutcome> {
        let info = self.commit_durable_marker()?;
        Ok(self.commit_outcome(Some(info)))
    }

    /// What a call that may commit reports, taking the count of the commits
    /// the writer made on its own: `committed` is the marker it wrote (or the
    /// newest one it stands on), `None` when it committed nothing, in which
    /// case the count waits for the next commit.
    fn commit_outcome(&mut self, committed: Option<AppendInfo>) -> crate::CommitOutcome {
        match committed {
            None => crate::CommitOutcome::NotCommitted,
            Some(info) => match std::mem::take(&mut self.auto_commits) {
                0 => crate::CommitOutcome::Committed(info),
                auto_commits => crate::CommitOutcome::Split {
                    last: info,
                    auto_commits,
                },
            },
        }
    }

    /// Commits the open transaction on its own when it already holds the
    /// format's [`crate::TransactionLimit`] bytes plus `staged` bytes not yet
    /// written, before a user record is appended: so a crash never leaves
    /// more than about the limit uncommitted, and nothing an open does with
    /// that tail grows past it. The commit is the one [`Self::commit`]
    /// makes, or under a linked policy the one [`Self::commit_durable`]
    /// makes: a linked writer open checks only [`crate::LINKED_COMMIT_BOUND`]
    /// past the published end and cuts the rest, and only a durable commit
    /// moves that end. It is counted for the next commit's
    /// [`crate::CommitOutcome`].
    ///
    /// Before the record, not after: when the commit fails, the push fails
    /// with nothing of its own written, so retrying it appends it once.
    fn commit_if_transaction_full(&mut self) -> Result<()> {
        if !self.transaction_full(0)? {
            return Ok(());
        }
        if self.spec.commit_policy.linked() {
            self.commit_durable_marker()?;
        } else {
            self.commit_marker()?;
        }
        self.auto_commits = self.auto_commits.saturating_add(1);
        Ok(())
    }

    /// Whether the open transaction, with `staged` more bytes, has reached
    /// the format's transaction limit. Never for a policy without markers.
    fn transaction_full(&self, staged: u64) -> Result<bool> {
        if self.mode != OpenMode::ReadWrite
            || !self.spec.commit_policy.is_transaction_marker()
            || (!self.has_uncommitted_since_last_commit() && staged == 0)
        {
            return Ok(false);
        }
        let Some(limit) = self.spec.transaction_limit.bytes() else {
            return Ok(false);
        };
        // The transaction starts at the newest marker; before the first, at
        // the published end or the start of the log. The marker's own bytes
        // count toward it: a limit is a bound, not a byte-exact size.
        let start = match self.block_tails.tail(COMMIT_BLOCK_ID) {
            Some(offset) => offset,
            None => match self.file.published_end() {
                Some(end) => end,
                None => append_log_start_for_file(self)?,
            },
        };
        let pending = self
            .snapshot
            .len()
            .saturating_sub(start)
            .saturating_add(staged);
        Ok(pending >= limit)
    }

    fn commit_marker(&mut self) -> Result<AppendInfo> {
        let _permit = self.ensure_write()?;
        if !self.spec.commit_policy.is_transaction_marker() {
            return Err(Error::InvalidFormatSpec(
                "commit markers require transaction_marker commit policy",
            ));
        }
        self.write_embedded_manifest_if_needed()?;
        if !self.has_uncommitted_since_last_commit()
            && let Some(entry) = self.newest_commit_marker()?
        {
            let info = AppendInfo::from(&entry);
            self.close_commit_point();
            self.publish_visible_end(false);
            return Ok(info);
        }
        let info = self.write_commit_marker()?;
        self.close_commit_point();
        // A commit without a barrier is visible at once, by contract.
        self.publish_visible_end(false);
        Ok(info)
    }

    /// Checks what the file holds when the last barrier failed, before the
    /// next one acknowledges it.
    ///
    /// What the failed barrier was to cover has been written again
    /// ([`crate::durability::Unsynced`]), from the file as it reads. A file
    /// system that drops the pages it could not write leaves the file reading
    /// as storage has it: records are then missing from it, and making that
    /// durable is not what the caller asks for. Costs a read of the whole
    /// file, once per failed barrier.
    pub(super) fn check_after_failed_barrier(&mut self) -> Result<()> {
        if !self.file.barrier_has_failed() {
            return Ok(());
        }
        let header_len = append_log_start_for_file(self)?;
        self.file.check_header(self.spec, header_len)?;
        self.verify_all()?;
        if self.mode == OpenMode::ReadWrite {
            self.write_header_state_again()?;
        }
        self.file.checked_after_barrier();
        Ok(())
    }

    /// A barrier that what is written next takes for proof of every byte
    /// before it. One repeated after a failure proves that only once the file
    /// was checked: storage may have dropped what an earlier handle left
    /// unsynced, and this one would never write it again.
    pub(super) fn prove_what_is_written(&mut self) -> Result<()> {
        self.check_after_failed_barrier()?;
        self.file.flush()?;
        self.file.sync_all()?;
        Ok(())
    }

    /// Writes again what this writer keeps in the header and the ring's
    /// header, after a barrier that failed.
    ///
    /// They are overwritten in place, so a page the file system dropped reads
    /// as an earlier publication and passes every check, while this handle
    /// remembers the newer one as written and would not write it again:
    /// readers would stay at the earlier end after a barrier that succeeded.
    #[cold]
    #[inline(never)]
    fn write_header_state_again(&mut self) -> Result<()> {
        // Outside a transaction-marker policy the block is withdrawn. Under
        // one, the publication after the barrier compares with the file.
        self.file.adopt_published_end_again()?;
        if !self.spec.commit_policy.is_transaction_marker() {
            self.file.withdraw_published_end()?;
        }
        self.write_liveness_flags(LIVENESS_FLAG_DIRTY)?;
        if self.tiles.get().is_some_and(|tiles| tiles.is_writer()) {
            self.with_tiles(|tiles, store| tiles.ring_mut()?.write_header_again(store))?;
        }
        if self.keyed_ring_is_open() {
            self.with_keyed_writer(|_, ring, store| ring.write_header_again(store))?;
        }
        Ok(())
    }

    fn commit_durable_marker(&mut self) -> Result<AppendInfo> {
        let _permit = self.ensure_write()?;
        self.check_after_failed_barrier()?;
        if !self.spec.commit_policy.is_transaction_marker() {
            return Err(Error::InvalidFormatSpec(
                "commit markers require transaction_marker commit policy",
            ));
        }
        self.write_embedded_manifest_if_needed()?;
        // The durable end before this commit: a linked commit that moves the
        // published end further than the bound makes it durable at once.
        let durable_before = self.file.published_end();
        if !self.has_uncommitted_since_last_commit()
            && let Some(entry) = self.newest_commit_marker()?
        {
            let info = AppendInfo::from(&entry);
            self.close_commit_point();
            self.file.flush()?;
            self.file.sync_all()?;
            if self.spec.commit_policy.linked() {
                self.publish_linked_end(durable_before, info.sequence)?;
                self.sync_created_pathname_once()?;
                self.immediate_state.reset();
                return Ok(info);
            }
            // After a completed barrier the newest marker is the anchor.
            self.anchor_after_barrier(entry.record_offset);
            self.publish_visible_end(true);
            // a durable commit on a file this handle created must
            // also establish the pathname; this happens once, not per commit.
            let publication = self.publish_matrix_generation();
            self.poison_after_started_matrix_error(publication)?;
            self.sync_created_pathname_once()?;
            self.immediate_state.reset();
            return Ok(info);
        }
        // The link of a hash chain is one of the records the marker commits:
        // behind the barrier below with them, not beside the marker after
        // it, where a power loss could keep the marker and lose the link.
        self.link_chain_before_commit()?;
        self.file.flush()?;
        // A single-barrier commit does not order the records before the
        // marker: the marker names them, and open verifies that they arrived
        // whole before treating it as a commit point.
        //
        // A linked commit does not order them either: its marker carries the
        // CRC of every byte it commits, and a writer open checks it.
        if !self.spec.commit_policy.single_barrier() && !self.spec.commit_policy.linked() {
            self.file.sync_data()?;
            // The marker below names everything before it proven.
            self.proven_after_barrier();
        }
        let info = self.write_commit_marker_for(true)?;
        // The segment closes the commit point, so it is appended after the
        // marker and before the durability request that makes both durable.
        // `close_commit_point` cannot report a failure for the same
        // reason the two steps below do not report theirs as a bare `Err`: the
        // commit has happened.
        self.close_commit_point();
        // INVARIANT 3: `write_commit_marker` is the authoritative commit. From
        // here the marker record is in the file and a reader that opens it
        // after a clean process exit sees the transaction as committed, so a
        // failure of the durability request that follows must not be reported
        // as a bare `Err` — that would entitle the caller to believe nothing
        // happened and re-run the transaction, appending a second marker for
        // work already recorded. Both remaining steps therefore report typed
        // published outcomes: content durability as
        // `CommittedButDurabilityUnproven`, and the created pathname's
        // directory entry as `PublishedButParentSyncPending`, which
        // `sync_created_pathname_once` already produces and which leaves the
        // request pending so a later `sync` retries it.
        if let Err(source) = self.flush_and_sync_all() {
            return Err(crate::fallible::boxed_error(
                source,
                Error::ErrorContextAllocationFailed {
                    context: crate::AllocationFailureContext::Committed {
                        sequence: info.sequence,
                    },
                },
                |source| Error::CommittedButDurabilityUnproven {
                    sequence: info.sequence,
                    source,
                },
            ));
        }
        self.anchor_after_barrier(info.record_offset);
        if self.spec.commit_policy.linked() {
            self.publish_linked_end(durable_before, info.sequence)?;
            self.sync_created_pathname_once()?;
            self.immediate_state.reset();
            return Ok(info);
        }
        // Only now, with the barrier complete, may readers adopt the marker.
        self.publish_visible_end(true);
        let publication = self.publish_matrix_generation();
        self.poison_after_started_matrix_error(publication)?;
        self.sync_created_pathname_once()?;
        self.immediate_state.reset();
        Ok(info)
    }

    /// Publishes the end of the newest linked marker after the barrier that
    /// made it durable. When that end lies more than
    /// [`crate::LINKED_COMMIT_BOUND`] past `durable_before`, a second barrier
    /// makes the published end itself durable before the commit returns, so
    /// a writer open never has to look further than the bound past the
    /// published end it finds.
    ///
    /// The commit has happened by the time this runs, so a failure is
    /// reported as [`Error::CommittedButDurabilityUnproven`]: the caller must
    /// not re-run it.
    fn publish_linked_end(&mut self, durable_before: Option<u64>, sequence: u64) -> Result<()> {
        self.publish_linked_end_uncounted(durable_before)
            .map_err(|source| {
                crate::fallible::boxed_error(
                    source,
                    Error::ErrorContextAllocationFailed {
                        context: crate::AllocationFailureContext::Committed { sequence },
                    },
                    |source| Error::CommittedButDurabilityUnproven { sequence, source },
                )
            })
    }

    /// [`Self::publish_linked_end`] reporting a failure as it is, for a sync
    /// that committed nothing of its own.
    fn publish_linked_end_uncounted(&mut self, durable_before: Option<u64>) -> Result<()> {
        let end = self.linked_link_start()?;
        if self.file.published_end() == Some(end) {
            return Ok(());
        }
        let before = match durable_before {
            Some(end) => end,
            None => append_log_start_for_file(self)?,
        };
        // Called after a barrier, which covered the newest marker.
        let marker = self.block_tails.tail(COMMIT_BLOCK_ID);
        self.file.publish_end(end, marker)?;
        if end.saturating_sub(before) > crate::LINKED_COMMIT_BOUND {
            self.file.sync_data()?;
        }
        Ok(())
    }

    /// A completed storage barrier makes `marker_offset` the newest marker
    /// known durable, so a single-barrier scope restarts after it.
    fn anchor_after_barrier(&mut self, marker_offset: u64) {
        if self.spec.commit_policy.single_barrier() {
            self.commit_scope.anchor_at(Some(marker_offset));
        }
        self.proven_after_barrier();
    }

    /// Flushes the buffered writer and syncs the file contents.
    ///
    /// Split out so the post-commit-marker durability request in
    /// [`Self::commit_durable`] has exactly one failure point to classify.
    fn flush_and_sync_all(&mut self) -> Result<()> {
        take_injected_commit_durability_failure()?;
        self.file.flush()?;
        self.file.sync_all()?;
        Ok(())
    }

    /// Publishes this writer's staged matrix and keyed storage changes, if
    /// any. A format with both publishes them through one ring, as one
    /// generation: keyed storage stages its part and publishes the ring.
    fn publish_matrix_generation(&mut self) -> Result<()> {
        if self.spec.keyed_storage.is_some() && self.spec.has_matrix_blocks() {
            if self.keyed.get().is_some() {
                self.publish_keyed()?;
            }
            return self.publish_tiles();
        }
        self.publish_tiles()?;
        self.publish_keyed().map(drop)
    }

    /// Whether this writer holds matrix or keyed storage changes not yet
    /// published.
    fn in_place_is_dirty(&self) -> bool {
        self.matrix_is_dirty() || self.keyed_is_dirty()
    }

    /// Requests durable persistence of everything written so far.
    ///
    /// This syncs the file's contents and, for a pathname this handle created,
    /// its parent directory entry exactly once. Without the second
    /// step a power loss could leave a fully synced object with no name on
    /// platforms that require an explicit directory sync, which would not be
    /// "durably persisted" in any useful sense; the atomic replacement path
    /// already syncs the parent and reports a pending parent sync, so creation
    /// now makes the same guarantee through the same machinery.
    ///
    /// The parent sync costs one directory fsync per created file, never
    /// recurs, and is not on the append path. A failed parent sync is reported
    /// as [`Error::PublishedButParentSyncPending`] - the contents are durable
    /// and the pathname is visible, only its directory entry's durability is
    /// unconfirmed - and leaves the request pending, so a later `sync` retries
    /// it.
    ///
    /// Durable is not committed: under a `transaction_marker` policy that is
    /// not `linked` this writes no commit marker and returns
    /// [`CommitOutcome::NotCommitted`](crate::CommitOutcome::NotCommitted).
    /// Records appended since the last marker stay uncommitted, readers do
    /// not see them, and the next writer open cuts them; call
    /// [`Self::commit_durable`], or [`Self::flush`] or [`Self::commit`]
    /// first.
    ///
    /// Under `transaction_marker(on_flush, linked)` a sync with uncommitted
    /// records writes a commit marker before its barrier. A failure after
    /// that marker is reported as [`Error::CommittedButDurabilityUnproven`],
    /// as [`Self::commit_durable`] reports it: the transaction is committed,
    /// and the response is to retry `sync`, not to re-run the transaction.
    pub fn sync(&mut self) -> Result<crate::CommitOutcome> {
        let _permit = self.ensure_not_poisoned()?;
        self.check_after_failed_barrier()?;
        // A committed chunked cell lives in memory until its chunk is written,
        // so syncing the file without writing the chunk made `sync()` return `Ok` having
        // made nothing durable — while the same call on a region row did.
        // A linked on-flush format commits what it holds: a sync is a durable
        // commit, as a stream sync was.
        let durable_before = self.file.published_end();
        let mut linked_commit = None;
        if self.mode == OpenMode::ReadWrite
            && self.spec.commit_policy.linked()
            && self.spec.commit_policy.marker_on_flush()
            && self.has_uncommitted_since_last_commit()
        {
            self.write_embedded_manifest_if_needed()?;
            linked_commit = Some(self.write_commit_marker_for(true)?);
        }
        if self.mode == OpenMode::ReadWrite {
            // The write is an ordinary record append, so it lands *past* any
            // digest or segment this file already ends with — and a digest that
            // is not the last record is one no lazy open can use. `flush` writes out
            // before it closes the commit point for exactly this reason; `sync`
            // written and stopped, silently demoting every later
            // `open_readonly_lazy` on the file to a full scan.
            //
            // Re-closing is cheap but no longer free, and the count matters:
            // the segment and the digest are each predicated on there being
            // something new to describe, so an idle close appends nothing. The
            // header tail region is not — it has no such predicate, because its
            // write is an overwrite of a fixed extent rather than an append, so
            // an idle close costs one positional slot-sized write — 176
            // bytes on a two-block format, 12 more per declared block; the 360
            // the author guide quotes is the whole two-slot region — and advances
            // the slot generation. It never grows the file and it is never on
            // the append path; `the_region_write_is_one_write_per_commit_point`
            // is what holds that to a count.
            self.close_commit_point();
        }
        // A log region's records are published with the ring: its tail entry
        // joins the generation the publication below commits, with the hash
        // chain's head over them when the format declares one.
        //
        // From here a linked marker written above is the authoritative
        // commit, so every failure up to the barrier is reported through
        // `after_linked_marker`, as `commit_durable` reports its own.
        if self.mode == OpenMode::ReadWrite
            && let Err(error) = self
                .fold_chain_into_region_tail()
                .and_then(|()| self.stage_log_region_tail())
        {
            self.poison.poison();
            return Err(after_linked_marker(linked_commit, error));
        }
        if self.mode == OpenMode::ReadWrite
            && let Err(error) = self.cover_log_records()
        {
            self.poison.poison();
            return Err(after_linked_marker(linked_commit, error));
        }
        // A matrix publication ends in a full barrier of this same file, which
        // makes every record appended before it durable too: one barrier, not
        // a second one for the records alone.
        if self.mode == OpenMode::ReadWrite && self.in_place_is_dirty() {
            if let Err(error) = self.publish_matrix_generation() {
                self.poison.poison();
                return Err(after_linked_marker(linked_commit, error));
            }
        } else {
            let injected = match linked_commit {
                Some(_) => take_injected_commit_durability_failure(),
                None => Ok(()),
            };
            if let Err(error) = injected.and_then(|()| self.file.sync_all().map_err(Error::Io)) {
                return Err(after_linked_marker(linked_commit, error));
            }
        }
        // The barrier above covers every record appended before it. With
        // nothing uncommitted behind the newest single-barrier marker, that
        // marker is durable and the next one is anchored at it, as after
        // `commit_durable`: a later tear then takes back only what was
        // written after this sync.
        if self.mode == OpenMode::ReadWrite
            && self.spec.commit_policy.single_barrier()
            && !self.has_uncommitted_since_last_commit()
            && let Some(marker) = self.block_tails.tail(COMMIT_BLOCK_ID)
        {
            self.anchor_after_barrier(marker);
        }
        self.proven_after_barrier();
        if self.mode == OpenMode::ReadWrite && self.spec.commit_policy.linked() {
            match linked_commit {
                Some(info) => self.publish_linked_end(durable_before, info.sequence)?,
                None => self.publish_linked_end_uncounted(durable_before)?,
            }
        }
        self.publish_visible_end(true);
        self.sync_created_pathname_once()?;
        self.immediate_state.reset();
        Ok(self.commit_outcome(linked_commit))
    }

    /// Syncs, then puts everything published in place and empties the
    /// write-ahead ring, now instead of when the ring next fills.
    ///
    /// Matrix cells, keyed storage values and log region records are
    /// published through the write-ahead ring and copied to their places
    /// later, by a checkpoint. Without this call a checkpoint runs when a
    /// publication finds the ring full, inside that `sync` or inside the put
    /// that filled it, and takes as long as the publications it gathered.
    /// Calling it at a moment the caller chooses (between steps, while it
    /// computes the next one) moves that pause there, and each call costs
    /// as much as what was published since the last one: in the 1 GB `sim`
    /// benchmark, a call after every step did not lower steps per second
    /// and halved the slowest steps and the followers' lag
    /// ([benchmarks](https://github.com/shim9610/varlit/blob/main/docs/benchmarks.md#sim)).
    ///
    /// The checkpoint pays two barriers. A reader whose snapshot is older
    /// than the newest publication keeps answering from pages it already
    /// holds; a read that needs the file then gets
    /// [`Error::SnapshotExpired`](crate::Error::SnapshotExpired) instead of a
    /// mix of generations, as after a checkpoint the ring runs itself, and
    /// reads again after [`VarlitReader::follow`](crate::VarlitReader::follow).
    /// A file with no matrix, no keyed storage and no log region has no
    /// ring: the call then only syncs.
    ///
    /// # Errors
    ///
    /// The errors of [`Self::sync`]; `PermissionDenied` on a read-only
    /// handle. A failed checkpoint poisons the writer, as a failed
    /// publication does: what is published stays durable in the ring, and
    /// the next writer's open finishes the checkpoint.
    pub fn checkpoint(&mut self) -> Result<()> {
        self.check_write()?;
        self.sync()?;
        let _permit = self.ensure_not_poisoned()?;
        let result = if self.spec.has_matrix_blocks() {
            self.with_tiles(|tiles, store| tiles.ring_mut()?.checkpoint_all(store))
        } else if self.spec.keyed_storage.is_some() {
            self.with_keyed_writer(|_heap, ring, store| ring.checkpoint_all(store))
        } else {
            Ok(())
        };
        if result.is_err() {
            self.poison.poison();
        }
        result
    }

    /// Syncs, then releases the writer, reporting the failures a drop has
    /// to swallow.
    ///
    /// Dropping a writer releases it too, but promises no durability and
    /// cannot report an error. `close` makes everything appended durable
    /// with [`Self::sync`], marks the file cleanly closed and gives back the
    /// writer lock, each step reporting its own failure. On a read-only
    /// handle it does nothing. It commits what `sync` commits: under a
    /// `transaction_marker` policy that is not `linked`, records after the
    /// last marker are not committed by a close, and the next writer open
    /// cuts them.
    ///
    /// A failed sync leaves the handle to its drop, which keeps the file
    /// marked for recovery when the failure poisoned it.
    pub fn close(mut self) -> Result<()> {
        if self.mode != OpenMode::ReadWrite {
            return Ok(());
        }
        self.sync()?;
        self.mark_writer_closed()?;
        // Released: the drop that follows has nothing left to do.
        self.mode = OpenMode::ReadOnly;
        if let Some(lock) = self._lock.take() {
            lock.release()?;
        }
        Ok(())
    }
}
