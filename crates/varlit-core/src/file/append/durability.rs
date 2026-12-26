// Rolling back a failed append, segment and index records, liveness flags, and
// the writer marker that recovery reads.

// Included by `append.rs`, whose module it shares.

impl VarlitFile {
    fn rollback_append(&mut self, snapshot: AppendSnapshot, operation_error: Error) -> Error {
        // The tail states are advanced only after the record is fully written,
        // so this normally truncates nothing; rebuilding when it does keeps
        // the `BlockTails::from_index` invariant unconditional.
        let truncated = self.index.len() > snapshot.index_len;
        self.index.truncate(snapshot.index_len);
        // Restore the one tail this append moved rather than rebuilding the
        // table from the resident index.
        //
        // **Unreachable today, and kept anyway.** Both rollback points are
        // above `block_tails.note_appended`, so a rollback always finds the
        // tail where it started and this restores it to itself — exactly as
        // the rebuild it replaces never actually ran, for the same reason.
        // What changed is which one is *correct if the ordering ever moves*:
        // rebuilding from the resident index drops a non-resident block's tail
        // entirely, and that tail is the only way back to its records. This is
        // also `O(1)` and allocation-free, which the rebuild was not
        //
        self.block_tails
            .restore(snapshot.block_id, snapshot.previous_block_tail);
        self.uncommitted_since_commit = snapshot.uncommitted_since_commit;
        self.commit_scope = snapshot.commit_scope;
        self.appended_since_digest = snapshot.appended_since_digest;
        self.last_resident_block_id = snapshot.last_resident_block_id;
        if truncated {
            self.keyed_tails.invalidate_all();
        }
        self.sequence_state = snapshot.sequence_state;
        self.segment_cursor = snapshot.segment_cursor;

        #[cfg(test)]
        let truncate_result =
            fail_rollback_if_requested().and_then(|()| self.file.cut(snapshot.eof));
        #[cfg(not(test))]
        let truncate_result = self.file.cut(snapshot.eof);
        // Back to the end of file this append started from — the offset the
        // truncate above just restored, and the one the next append's
        // `SEEK_END` would land on anyway. See `AppendSnapshot::eof`.
        let cursor_result = self.file.seek_to(snapshot.eof).map(|_| ());
        if let Some(source) = truncate_result.err().or_else(|| cursor_result.err()) {
            self.poison.poison();
            Error::WriteRollbackFailed {
                operation: "append record",
                source,
            }
        } else {
            operation_error
        }
    }

    /// Appends the segment record that closes this commit point.
    ///
    /// It must be the last record the commit point writes. Open finds the
    /// chain by reading the last record footer in the file, so any record
    /// appended after this one hides it — which costs the next open a full
    /// scan, never correctness.
    fn write_segment_record(&mut self) -> Result<()> {
        let start = self.segment_cursor.next_position;
        debug_assert!(start <= self.index.len());
        let covered_start = match self.segment_cursor.covered_start {
            Some(offset) => offset,
            None => append_log_start_for_file(self)?,
        };
        let preceding_records =
            u64::try_from(start).map_err(|_| Error::ResourceArithmeticOverflow {
                resource: "segment entry count",
            })?;
        // The record lands at the current end of file, and the trailer has to
        // name that offset before the header that would state it exists. The
        // append core budgets the same value from the same source and refuses
        // to write anywhere else, so the two cannot disagree.
        let record_offset = self.file.len()?;
        // The entries this segment covers are re-framed from the file rather
        // than kept: they are the records between the previous segment and
        // here, and the handle holds no row for them. The count is known, so
        // the walk is exact-size.
        let count = self.index.len() - start;
        let mut unused = Vec::new();
        let mut walk = RecordMap::new_page(
            self,
            &mut unused,
            Some(PageCursor::at(covered_start)),
            crate::file::ReadAhead::new()?,
        )?;
        let payload = encode_segment_payload(
            self.spec,
            CoveredEntries {
                walk: &mut walk,
                left: count,
            },
            covered_start,
            preceding_records,
            record_offset,
        )?;
        self.check_write()?;
        let info = self.ensure_write()?.write_record_with_prev_key(
            SEGMENT_BLOCK_ID,
            SEGMENT_VERSION,
            RECORD_FLAG_INTERNAL,
            0,
            &payload,
            None,
        )?;
        debug_assert_eq!(info.record_offset, record_offset);
        Ok(())
    }

    /// Whether this commit point should close a segment.
    ///
    /// Three conditions, and the third is the one that matters: a segment is
    /// only written once everything it would cover is committed. Under a
    /// transaction-marker policy that means the commit marker is already down.
    /// A segment that covered uncommitted records would outlive them — the next
    /// writer open truncates them — and would then describe a file that no
    /// longer exists.
    fn needs_index_segment(&self) -> bool {
        // The digest, when both options are on, is appended *after* the segment
        // and is itself a resident record — so it advances `index.len()` past
        // the cursor and would make the next idle flush think a commit point
        // was left uncovered. It would then write a segment, which makes the
        // digest stale, which writes another digest, and the file grows forever
        // on a handle nothing is appending to. Only a trailing digest can be in
        // this position, so subtracting it is the whole correction.
        let trailing_digest =
            usize::from(self.last_resident_block_id == Some(OPEN_DIGEST_BLOCK_ID));
        self.spec.index_policy.segment_on_flush
            && self.segment_cursor.next_position < self.index.len() - trailing_digest
            && !(self.spec.commit_policy.is_transaction_marker()
                && self.has_uncommitted_since_last_commit())
    }

    /// Writes the segment record if one is due, and reports nothing if it
    /// could not be written.
    ///
    /// INVARIANT 3. Every caller runs this *after* the record its operation is
    /// accountable for is in the file, and for a commit point that record is
    /// the commit marker. The segment is derived from records that are already
    /// durable, so its failure cannot make the operation not have happened; the
    /// next open answers a missing or torn segment with the full scan. Turning
    /// it into an error here would tell a caller to re-run a transaction that
    /// is already committed.
    ///
    /// A failed append rolls itself back, and a failed *rollback* poisons the
    /// writer, so a failure this swallows is still visible: the next operation
    /// on this handle refuses.
    fn write_index_segment_if_needed(&mut self) {
        if self.mode != OpenMode::ReadWrite || !self.needs_index_segment() {
            return;
        }
        let _ = self.write_segment_record();
    }

    /// Appends whatever this commit point owes the *next open*, in the order
    /// the next open looks for it.
    ///
    /// Both are found from the end of the file, so both are last and their
    /// order is the reverse of the order they are read: the digest goes after
    /// the segment because the digest is the one probed at `file_len`. A
    /// segment appended behind it would hide it, which is the same reason both
    /// come after the commit marker.
    ///
    /// INVARIANT 3, inherited from `write_index_segment_if_needed`: every
    /// caller runs this after the record its operation is accountable for is in
    /// the file, and neither of these can make that record not have happened.
    /// A missing or torn one is answered by the next open with the full scan.
    fn close_commit_point(&mut self) {
        self.write_index_segment_if_needed();
        self.write_open_digest_if_needed();
        // Last, and deliberately after both, so the slot's tails include the
        // records this commit point itself appended.
        //
        // Not for the reader's sake: the slot names a commit *offset*, not a
        // file length, so a reader corroborating it walks forward from the same
        // marker either way and still lands on the end of the file — that is
        // what the segment arm of the walk is for. What the order buys is the
        // slot's own `SEGMENT` entry. Written first, it would name the previous
        // commit point's segment, and corroboration cannot catch that: a stale
        // segment offset still frames as a segment record. It is only wrong as
        // a chain link, which is the same silent breakage a stale table causes
        // anywhere else.
        // `the_slot_names_the_segment_from_its_own_commit_point` in
        // `header_tails_segment_combo.rs` is the assertion that holds this.
        self.write_header_tails_if_needed();
    }

    /// Rewrites the header tail slot for the commit point just closed.
    ///
    /// Failure is swallowed for the same reason the segment's and the digest's
    /// are: the commit marker is already in the file, so the transaction has
    /// happened and reporting an error here would entitle the caller to re-run
    /// it. A slot that was not written is a slot a later open does not adopt —
    /// it names an older commit marker, the forward walk does not reach the end
    /// of the file, and the open falls back to the scan. Slow, never wrong.
    /// Writes the liveness block's flags in place.
    ///
    /// Two callers and two values: a writer open sets `DIRTY`, and a clean
    /// release clears it. Everything between is unchanged, which is the point —
    /// this is not a heartbeat, it is a bracket.
    fn write_liveness_flags(&mut self, flags: u16) -> Result<()> {
        if self.spec.liveness_policy != LivenessPolicy::FooterFlags {
            return Ok(());
        }
        let header_len = append_log_start_for_file(self)?;
        let Some(extent) =
            mutable_header_block_extent(header_len, &self.header_extensions, LIVENESS_MAGIC)?
        else {
            return Ok(());
        };
        let block = encode_liveness_block(flags);
        // The payload only: the framing this seeks past is the magic and the
        // declared length, which must not move.
        self.file
            .overwrite_header_region(extent.payload_offset, &block[8..])?;
        // Kept in step so a later read of this handle's own cached region does
        // not disagree with the file it just wrote.
        let start = extent.payload_in_extensions;
        if let Some(window) = self
            .header_extensions
            .get_mut(start..start + LIVENESS_PAYLOAD_LEN)
        {
            window.copy_from_slice(&block[8..]);
        }
        Ok(())
    }

    /// Takes over the file's published end for this writer, and publishes
    /// what the file holds once it is durable.
    ///
    /// Called by every read-write open after recovery, and after a
    /// replacement rebinds the handle. An earlier writer may have left bytes
    /// it never synced, so what is published here is synced first; that
    /// barrier is paid only when the published end moves.
    pub(super) fn open_published_end(&mut self) -> Result<()> {
        if self.mode != OpenMode::ReadWrite {
            return Ok(());
        }
        let header_len = append_log_start_for_file(self)?;
        let Some(slots_at) = published_end_slots_at(header_len, &self.header_extensions)? else {
            return Ok(());
        };
        self.file.adopt_published_end(slots_at)?;
        // Outside a transaction-marker policy a record is visible once
        // written, so a native writer bounds no reader. The block is there
        // for stream writers, which publish the end of each durable sync
        // (their recovery root); a native writer that takes the file over
        // withdraws it, and its own recovery has already cut any torn tail.
        if !self.spec.commit_policy.is_transaction_marker() {
            return self.file.withdraw_published_end();
        }
        let end = self.snapshot.len();
        let marker = self.block_tails.tail(COMMIT_BLOCK_ID);
        if self.file.published_end() != Some(end) {
            self.file.sync_data()?;
            self.file.publish_end(end, marker)?;
        }
        Ok(())
    }

    /// Lets readers adopt everything this writer has written, after a
    /// publication: after the barrier of a durable one, at once for one
    /// that promises visibility without durability (`commit`, `flush`).
    ///
    /// Best-effort, like the header tails: the publication has happened, so
    /// a failure must not read as one that did not. A slot that was not
    /// written leaves readers at the previous end until the next publication
    /// or writer open moves it; they never see more than was published.
    ///
    /// `after_barrier` says that a barrier completed since the last append.
    /// The slot then names the newest commit marker durable, which is what
    /// keeps the next open from taking damage before it for a torn tail.
    pub(super) fn publish_visible_end(&mut self, after_barrier: bool) {
        // A linked commit publishes only after a barrier, in
        // `publish_linked_end`: a published end it did not make durable is one
        // a writer open could not bound its check by.
        if self.mode == OpenMode::ReadWrite
            && self.spec.commit_policy.is_transaction_marker()
            && !self.spec.commit_policy.linked()
        {
            let end = self.snapshot.len();
            let durable = after_barrier
                .then(|| self.block_tails.tail(COMMIT_BLOCK_ID))
                .flatten();
            let _ = self.file.publish_end(end, durable);
        }
    }

    /// Takes the object: records whether the *previous* writer released it
    /// cleanly, then marks it held by this one.
    ///
    /// Order matters and is the whole content of the mechanism — the read has
    /// to happen before the write, or every open reports itself as the crash it
    /// is looking for. Called only from a read-write open, because the question
    /// "was this abandoned" is only answerable by somebody who could take the
    /// object: a reader that finds the bit set cannot tell an abandoned file
    /// from one a healthy writer is appending to right now.
    fn mark_writer_open(&mut self) -> Result<()> {
        self.read_crash_verdict()?;
        // A writer's matrix is opened now: its open puts every publication
        // the ring holds in place before anything else is written.
        self.ensure_tiles_writer()?;
        self.write_liveness_flags(LIVENESS_FLAG_DIRTY)
    }

    /// Reads whether the previous writer released the file, before this one
    /// writes its own mark over the answer.
    fn read_crash_verdict(&mut self) -> Result<()> {
        if self.spec.liveness_policy != LivenessPolicy::FooterFlags {
            return Ok(());
        }
        let header_len = append_log_start_for_file(self)?;
        self.opened_after_crash = decode_liveness_flags(header_len, &self.header_extensions)?
            .is_some_and(|flags| flags & LIVENESS_FLAG_DIRTY != 0);
        Ok(())
    }

    /// Runs the last steps of a writer open. When one of them refuses the
    /// file, the handle is dropped as one that never was the writer: it
    /// publishes nothing, and the mark of a crashed predecessor stays for the
    /// next open to find.
    fn finish_writer_open<R>(
        mut self,
        steps: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<(Self, R)> {
        let finish = || {
            self.read_crash_verdict()?;
            steps(&mut self)
        };
        match finish() {
            Ok(done) => Ok((self, done)),
            Err(error) => {
                let marked = append_log_start_for_file(&self)
                    .and_then(|header_len| {
                        decode_liveness_flags(header_len, &self.header_extensions)
                    })
                    .is_ok_and(|flags| {
                        flags.is_some_and(|flags| flags & LIVENESS_FLAG_DIRTY != 0)
                    });
                if marked && !self.opened_after_crash {
                    let _ = self.mark_writer_closed();
                }
                self.mode = OpenMode::ReadOnly;
                Err(error)
            }
        }
    }

    /// Marks a crashed writer's uncommitted tail dead, then commits it.
    ///
    /// Called once, at the open that discovers the crash, and only under
    /// `RecoveryPolicy::MarkTail`. `from` is the end of the committed prefix —
    /// the point `TruncateTail` would have cut at.
    ///
    /// **The commit marker at the end is the load-bearing part.** Marking alone
    /// would leave the file ending past its last marker, and the next marker
    /// written would make `committed_prefix_len` treat this whole tail as
    /// committed — records the original writer never committed, becoming
    /// visible retroactively. Committing them *here*, flagged dead, is the
    /// honest statement: they arrived, they were never committed by their
    /// writer, they are kept, and a defragmenting rewrite may drop them.
    ///
    /// Costs two framing passes over the tail, four bytes per user record and
    /// one appended record. No prefix rescans or record-count-sized target list.
    fn recover_marked_tail(&mut self, from: u64) -> Result<usize> {
        // Walked directly rather than through `scan_records_range_at_len`, and that is
        // not a shortcut. Under a marker policy the scan applies
        // `committed_prefix_len` to whatever it framed and **clears the list**
        // when no marker is in range — which is exactly this range, by
        // definition. That behaviour is right for `follow`, whose question is
        // "what is committed"; here the question is the opposite one.
        let end = self.snapshot.len();
        let mut offset = from;
        let mut marked = 0usize;
        let mut framed_end = from;
        let mut highest: Option<u64> = None;
        while offset < end {
            let Ok(entry) = fault_record_entry(&self.snapshot, self.spec, offset, false) else {
                // A half-written record is the expected find in a crashed
                // writer's tail, not a surprise. Everything before it framed and
                // is kept; this and anything after it never became a record and
                // is cut below.
                break;
            };
            let Ok(next) = entry.checked_physical_end() else {
                break;
            };
            if next > end || next <= offset {
                break;
            }
            // The kept tail's sequences are *higher* than anything the handle
            // knows about: its high-water mark came from the committed prefix,
            // which the scan truncated at the marker. Without this the marker
            // appended below reuses a sequence a kept record already holds, and
            // the next open refuses the file with "duplicate native record
            // sequence" — measured, before this line existed.
            highest = highest.max(Some(entry.sequence));
            framed_end = next;
            offset = next;
        }
        if let Some(highest) = highest {
            let next = highest
                .checked_add(1)
                .map_or(SequenceState::Exhausted, SequenceState::Available);
            if let (SequenceState::Available(now), SequenceState::Available(want)) =
                (self.sequence_state, next)
                && want > now
            {
                self.sequence_state = next;
            } else if matches!(next, SequenceState::Exhausted) {
                self.sequence_state = next;
            }
        }
        // Cut whatever did not frame. Leaving it would put unframeable bytes
        // *before* the marker appended below, which every later scan would walk
        // into — worse than the truncation this policy exists to avoid, because
        // it would take the framed records with it.
        if framed_end < end {
            self.file.cut(framed_end)?;
            self.snapshot = self.snapshot.with_len(framed_end)?;
            let snapshot = self.snapshot.clone();
            self.index.rebind(snapshot);
        }
        // The first walk established this exact contiguous extent. Reuse its
        // boundary witness in a second streaming pass, without an input-sized
        // target vector or one prefix scan per marked record.
        offset = from;
        while offset < framed_end {
            let entry =
                fault_record_entry_prefixed::<128>(&self.snapshot, self.spec, offset, false)?;
            let next = entry.checked_physical_end()?;
            if next <= offset || next > framed_end {
                return Err(Error::CorruptTail { offset });
            }
            validate_record_entry(&self.spec, &entry)?;
            if entry.block_id < RESERVED_BLOCK_ID_START {
                self.write_framed_record_flags(&entry, RECORD_MUTABLE_FLAG_DEAD)?;
                marked += 1;
            }
            // Kept, so this handle holds it as an open of the file would:
            // counted, and the newest record of its block.
            if record_is_resident(self.spec, entry.block_id) {
                self.segment_cursor
                    .note_appended(self.index.len(), entry.block_id, next);
                self.last_resident_block_id = Some(entry.block_id);
                self.index.install_row_boundary(offset, next);
                self.index.extend(std::iter::once(Ok(entry.clone())))?;
            }
            self.block_tails.note_appended(entry.block_id, offset);
            offset = next;
        }
        // `write_commit_marker` directly, not `commit()`. `commit()` reuses the
        // existing marker when nothing has been appended since the last one —
        // and nothing has been, because marking rewrites footers rather than
        // appending. That short-circuit is right for an ordinary commit and
        // exactly wrong here: the file ends past its last marker precisely
        // because this handle appended nothing, and leaving it that way is the
        // retroactive-commit hazard the marker exists to close.
        //
        // Unconditional, including when zero records were marked: an empty tail
        // that framed nothing still moved the end past the marker.
        self.write_commit_marker()?;
        self.close_commit_point();
        Ok(marked)
    }

    /// Whether the writer that held this file before this handle died without
    /// releasing it.
    ///
    /// The durable half of a crash verdict, and the half varlit could not answer
    /// before:
    /// the other signal — "does the file end exactly at a commit point" — is
    /// positional, describes only a suffix, and is truncated away by this very
    /// open before anyone can ask.
    ///
    /// `false` for a read-only handle by construction: answering needs the
    /// object lock this handle does not hold, and a set bit on a file a healthy
    /// writer is appending to is not a crash.
    pub const fn opened_after_crash(&self) -> bool {
        self.opened_after_crash
    }

    /// Marks a clean release, and makes it durable before returning.
    ///
    /// The sync matters here and nowhere else in this pair: a cleared bit that
    /// never reaches the platter reads as a crash, which costs a recovery pass
    /// that had nothing to do. The *set* bit needs no such care, because the
    /// direction it errs in is the safe one.
    fn mark_writer_closed(&mut self) -> Result<()> {
        if self.spec.liveness_policy != LivenessPolicy::FooterFlags {
            return Ok(());
        }
        self.write_liveness_flags(0)?;
        self.file.sync_data()?;
        Ok(())
    }
}
