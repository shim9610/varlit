// Replacing by rewriting the whole generation, and rebinding readers to it.

// Included by `mutation.rs`, whose module it shares.

impl VarlitFile {
    /// Publishes a replacement by rewriting the complete file generation.
    ///
    /// # Not for a format that writes a record footer
    ///
    /// Refused with `InvalidFormatSpec("replace is not supported for
    /// record-footer formats")`, which is every format declaring an offset
    /// chain, `segment_on_flush`, or any commit policy other than
    /// [`CommitPolicy::None`]. Use [`replace_block`](Self::replace_block)
    /// there: it does the same whole-file republish and does maintain the
    /// footer, translating both chain offsets and checking each predecessor
    /// against the prefix it has already written.
    ///
    /// The refusal is a statement about *this* routine rather than about the
    /// operation. Its record writer emits header and payload and stops — no
    /// footer, and both chain fields cleared — so a file it produced for such a
    /// format would frame perfectly and carry no chain at all.
    ///
    /// [`Error::PublishedButRebindFailed`] means publication already succeeded.
    /// Do not retry blindly; discard this poisoned writer and reopen the path.
    ///
    /// [`Error::PublishedButParentSyncPending`] also means publication already
    /// succeeded; the writer was rebound to the published generation and stays
    /// usable, but the rename is not yet guaranteed durable against power loss
    /// until the parent directory is synced (for example by a later successful
    /// publication or an explicit directory sync).
    pub fn replace_rewrite<T: VarlitBlock>(&mut self, index: usize, block: &T) -> Result<u64> {
        let _permit = self.ensure_write()?;
        self.refuse_with_hash_chain(
            "replace_rewrite is not supported with a hash chain: it changes a record the chain covers",
        )?;
        if self.spec.spec_needs_record_footer() {
            return Err(Error::InvalidFormatSpec(
                "replace is not supported for record-footer formats",
            ));
        }
        if self.spec.has_matrix_blocks() {
            return Err(Error::InvalidFormatSpec(
                "native rewrite is not supported for matrix files",
            ));
        }
        self.refuse_with_log_region("native rewrite is not supported on a file with a log region")?;
        if self.spec.keyed_storage.is_some() {
            return Err(Error::InvalidFormatSpec(
                "native rewrite is not supported for keyed storage",
            ));
        }
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        // resolution and the target-version refusal are one step, and
        // there is no other way to address the target. See `ReplacementTarget`.
        let resolved =
            ReplacementTarget::resolve::<T>(&self.resident_directory("replace_block")?, index)?;
        let target_position = resolved.position();
        let sequence = self.sequence_state.available()?;
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        let encoded = encode_logical_payload_limited(self.spec, block, endian)?;
        let replacement = prepare_user_record_payload(self.spec, T::ID, T::KIND, &encoded)?;
        let replacement_len = u64::try_from(replacement.bytes.len())
            .map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::RecordPayloadLen, replacement_len)?;
        self.ensure_generation_rewrite_allowed()?;
        self.validate_source_generation()?;

        let mut new_index = RewriteDirectory::new(self.spec);

        let (temp_path, temp_file) = create_rewrite_temp_file(&self.path, Some(&self.file))?;
        let mut temp_file = temp_file
            .with_device_flush(self.spec.device_flush)
            .with_len_limit(self.spec.read_limits.file_len_limit());
        let prepare_result = (|| -> Result<()> {
            if let Ok(permissions) = self.file.permissions() {
                temp_file.raw().set_permissions(permissions)?;
            }
            // Write back the region this file carries, not the one `spec`
            // would generate: regenerating drops any block this build does not
            // know and moves the append log out from under the index. The one
            // exception is a mutable block, which is reset to cold rather than
            // carried forward describing offsets this file will not have.
            let replacement_extensions =
                header_extensions_for_replacement(self.spec, &self.header_extensions)?;
            write_native_file_header(&mut temp_file, self.spec, &replacement_extensions)?;
            // The replacement carries this spec's anchors from its append log
            // on, as its header now says.
            temp_file.set_layout(
                self.spec
                    .effective_anchors()
                    .layout(append_log_start_for_file(self)?),
            );
            let records = self.resident_directory("replace_block")?;
            let mut source_window = SourceWindow::new();
            let mut rewrite_summary = RewriteSummary::new();
            for (position, source_entry) in records.iter().enumerate() {
                let source_entry = source_entry?;
                let mut updated = source_entry.clone();
                let checkpoint_payload;
                let payload = if position == target_position {
                    updated.sequence = sequence;
                    updated.flags = replacement.flags;
                    updated.uncompressed_len_hint = replacement.uncompressed_len_hint;
                    RewritePayload::Bytes(&replacement.bytes)
                } else if source_entry.block_id == INDEX_BLOCK_ID {
                    RewritePayload::Index(IndexPayload {
                        entries: &new_index,
                        start: 0,
                        covered_start: None,
                        record_offset: temp_file.stream_position()?,
                    })
                } else if source_entry.block_id == OPEN_DIGEST_BLOCK_ID {
                    // A digest payload is block-tail offsets and its own
                    // start offset, and a rewrite moves both, so copying the
                    // bytes would publish a generation whose digest describes
                    // the file it replaced.
                    //
                    // It is rebuilt including this record's own sequence. The
                    // claim that stood here — that a digest "closes a commit
                    // point and never describes itself" — is what made the
                    // high-water mark one too low; see
                    // `rebuilt_open_digest_payload`. The trailer check does
                    // not catch it: the lazy open accepts the digest and
                    // resumes on a sequence that is already taken.
                    let record_offset = temp_file.stream_position()?;
                    checkpoint_payload = rebuilt_open_digest_payload(
                        self.spec,
                        &new_index,
                        source_entry.sequence,
                        record_offset,
                    )?;
                    RewritePayload::Bytes(&checkpoint_payload)
                } else {
                    RewritePayload::Snapshot {
                        offset: source_entry.payload_offset,
                        len: source_entry.payload_len,
                    }
                };
                updated = rewrite_record_streaming(
                    self.spec,
                    &self.snapshot,
                    &mut source_window,
                    &rewrite_summary,
                    &mut temp_file,
                    updated,
                    payload,
                )?;
                rewrite_summary.note(&updated)?;
                new_index.push(updated)?;
            }
            temp_file.flush()?;
            temp_file.sync_all()?;
            validate_generation_file(
                self.spec,
                &mut temp_file,
                append_log_start_for_file(self)?,
                &new_index,
            )?;
            Ok(())
        })();
        match prepare_result {
            Ok(()) => {}
            Err(error) => {
                drop(temp_file);
                let _ = remove_file(&temp_path);
                return Err(error);
            }
        }
        // Closes the temp, keeping what ties the reopen after the rename to
        // this object rather than to whatever the path names by then.
        let mut published = seal_replacement_temp(temp_file, &temp_path)?;

        match publish_replacement(
            &mut published,
            &temp_path,
            &self.path,
            &self.file,
            self.spec.device_flush,
        ) {
            Ok(ReplaceDurability::Durable) => {
                self.rebind_published_generation(sequence, Some(new_index), &mut published)
            }
            Ok(ReplaceDurability::ParentSyncPending(sync_error)) => {
                // Publication already happened: the pathname resolves to the
                // new generation, so the writer must move there regardless.
                //
                // `?` here would drop `sync_error` if the rebind failed
                // too, and `PublishedButRebindFailed` alone cannot say that
                // the published pathname is not yet durable. Both facts are
                // preserved instead.
                match self.rebind_published_generation(sequence, Some(new_index), &mut published) {
                    Ok(_) => Err(crate::fallible::boxed_path_error(
                        sync_error,
                        &self.path,
                        Error::ErrorContextAllocationFailed {
                            context: crate::AllocationFailureContext::ParentSyncPending,
                        },
                        |path, source| Error::PublishedButParentSyncPending { path, source },
                    )),
                    Err(rebind_error) => Err(rebind_error.with_pending_parent_sync(sync_error)),
                }
            }
            Err(error) => {
                // The pin first: the temp's removal should not wait on it.
                drop(published);
                Err(self.fail_publication(&temp_path, error))
            }
        }
    }

    /// Replaces the record at `index`, by whichever route the format supports.
    ///
    /// **The route is not a choice the caller can make.** It used to be — this
    /// took a `ReplaceStrategy` — and that was wrong in a way measurable rather
    /// than stylistic: on a format declaring an offset chain or a commit
    /// policy, *both* of the two strategies refused, and the implementation
    /// that works was reachable only by naming
    /// [`replace_block`](Self::replace_block) directly. What decides is the
    /// declaration, so the declaration decides here:
    ///
    /// | format | route | why |
    /// | --- | --- | --- |
    /// | writes a record footer | [`replace_block`](Self::replace_block) | it is the only route that maintains the offset chains a footer carries |
    /// | no footer, fixed block | [`replace_fixed`](Self::replace_fixed) | cheapest — copies the generation and patches one same-length record |
    /// | no footer, otherwise | [`replace_rewrite`](Self::replace_rewrite) | a whole-file republish, with no footer to maintain |
    ///
    /// All three stay public for a caller who wants to name one and be refused
    /// loudly if the format cannot serve it. This is the door for a caller who
    /// wants the replacement rather than a particular mechanism.
    ///
    /// # Bound
    ///
    /// `VarlitReplaceBlock` rather than `VarlitBlock`, which the footer route
    /// needs for its key-preservation check. That costs derived blocks nothing:
    /// the macro emits the impl for every one — trivially `Ok` where there is
    /// no key, and a `ReplacementKeyMismatch` check where there is. Only a
    /// hand-written block needs the one-line impl.
    ///
    /// Returns the replacement record's sequence.
    pub fn replace<T: VarlitReplaceBlock>(&mut self, index: usize, block: &T) -> Result<u64> {
        if self.spec.spec_needs_record_footer() {
            return self.replace_block(index, block).map(|info| info.sequence);
        }
        if T::KIND == BlockKind::Fixed {
            return self.replace_fixed(index, block);
        }
        self.replace_rewrite(index, block)
    }

    fn rebind_published_generation(
        &mut self,
        sequence: u64,
        new_index: Option<RewriteDirectory>,
        published: &mut PublishedObject,
    ) -> Result<u64> {
        let rebind = (|| -> Result<(PrimaryFile, SnapshotFile)> {
            // The published generation is a new file object; the single-writer
            // object lock must move with the writer. It was taken on the
            // replacement before publication, and the writer takes it over
            // before anything here can fail, so the published object is never
            // unlocked, even when the rebind fails; only a Windows volume that
            // published through `ReplaceFileW` had to close it, and it is
            // locked below instead.
            let adopted = match self._lock.as_mut() {
                Some(lock) => match published.take_locked_guard() {
                    Some(guard) => {
                        lock.adopt_native_guard(guard);
                        true
                    }
                    None => false,
                },
                None => false,
            };
            #[cfg(test)]
            fail_rebind_after_publish_if_requested()?;
            let file = self.open_primary_generation(published)?;
            if !adopted && let Some(lock) = self._lock.as_mut() {
                lock.bind_native(file.raw(), &self.path)?;
            }
            let snapshot = SnapshotFile::new(file.try_clone()?)?;
            Ok((file, snapshot))
        })();

        match rebind {
            Ok((file, snapshot)) => {
                self.file = RecordFile::new(
                    file.with_device_flush(self.spec.device_flush)
                        .with_len_limit(self.spec.read_limits.file_len_limit()),
                );
                self.snapshot = snapshot;
                self.forget_proven_end();
                let Some(new_index) = new_index else {
                    // Same-size, same-place: offsets, tails and the segment
                    // cursor all stand; the count is unchanged.
                    let count = self.index.whole_file_count().unwrap_or(self.index.len());
                    self.index = ResidentIndex::none_retained_counting(
                        self.snapshot.clone(),
                        self.spec,
                        count,
                    );
                    self.keyed_tails.invalidate_all();
                    self.header_extensions =
                        header_extensions_for_replacement(self.spec, &self.header_extensions)?;
                    // The new file object's published-end slots have to be
                    // adopted, or this writer publishes none of its later
                    // commits and readers stay at the copy's end.
                    self.open_published_end()?;
                    self.publish_sequence(sequence);
                    return Ok(sequence);
                };
                let last_resident_block_id = new_index.last().map(|entry| entry.block_id);
                // Rebinding succeeded and the complete new directory is ready.
                // Release the old private rows before optional compaction; an
                // assignment alone would keep them alive throughout its RHS.
                // The derived per-handle state comes from the new generation's
                // directory either way; whether the handle then keeps that
                // directory is what it kept before. A handle that kept no
                // record list does not start keeping one because it rewrote.
                // Record offsets moved, so every cached generic keyed tail is
                // stale.
                let derived = derive_index_state(directory_records(&new_index), true)?;
                let kept = self.index.is_retained();
                self.index = ResidentIndex::none_retained_counting(
                    self.snapshot.clone(),
                    self.spec,
                    new_index.record_count(),
                );
                if kept {
                    self.index = new_index.into_resident(self.snapshot.clone(), self.spec);
                }
                self.block_tails = derived.block_tails.expect("tails were requested");
                self.segment_cursor = derived.segment_cursor;
                // The same wholesale replacement: the newest entry is a
                // different record now, so the append-path shortcut that names
                // its block id is stale too.
                self.last_resident_block_id = last_resident_block_id;
                self.keyed_tails.invalidate_all();
                // Both callers publish a generation whose mutable header blocks
                // are cold — `replace_rewrite` because it writes a fresh header
                // through `header_extensions_for_replacement`, `replace_fixed`
                // because it writes the cold region over its byte copy — so the
                // cached region has to say so too, exactly as
                // `rebind_replacement_generation` does. A cache left warm over
                // a cold file makes the next commit write generation `N + 1`
                // while a reader still prefers a warm slot claiming `N`.
                self.header_extensions =
                    header_extensions_for_replacement(self.spec, &self.header_extensions)?;
                // As in `rebind_replacement_generation`: take over the new
                // file object's published end (blank after `replace_rewrite`,
                // the copied one after `replace_fixed`) and publish its end.
                self.open_published_end()?;
                self.publish_sequence(sequence);
                Ok(sequence)
            }
            Err(source) => {
                self.poison.poison();
                // the caller folds in a parent-directory sync failure it
                // already observed, via `Error::with_pending_parent_sync`.
                Err(crate::fallible::boxed_error(
                    source,
                    Error::ErrorContextAllocationFailed {
                        context: crate::AllocationFailureContext::PublishedRebind {
                            sequence,
                            parent_sync_pending: false,
                        },
                    },
                    |source| Error::PublishedButRebindFailed {
                        sequence,
                        source,
                        parent_sync: None,
                    },
                ))
            }
        }
    }

    /// Opens the generation now at this handle's path, with the anchors its
    /// header records from this file's append log start.
    ///
    /// The path is only where the replacement was renamed to; what it names
    /// now is decided by the directory. A header that matches the spec says the
    /// file is of this format, not that it is the replacement, so the opened
    /// object is compared with `published` here, before the caller moves the
    /// writer lock to it or writes anything. A mismatch is an error like any
    /// other failed reopen: the caller poisons the writer and reports
    /// [`Error::PublishedButRebindFailed`].
    fn open_primary_generation(&self, published: &PublishedObject) -> Result<PrimaryFile> {
        publication_window("replace.published", &self.path);
        let reopened = crate::primary_file::open_data_file(
            OpenOptions::new().read(true).write(true),
            &self.path,
        )?;
        published.ensure_is(&reopened)?;
        let mut file = PrimaryFile::new(reopened, None);
        let (_, _, anchors, _) = read_file_header_anchored(self.spec, &mut file)?;
        file.set_layout(anchors.layout(append_log_start_for_file(self)?));
        Ok(file)
    }

    fn rebind_replacement_generation(
        &mut self,
        info: ReplacementInfo,
        new_index: RewriteDirectory,
        scope: CommitScope,
        published: &mut PublishedObject,
    ) -> Result<ReplacementInfo> {
        let rebind = (|| -> Result<(PrimaryFile, SnapshotFile)> {
            // The published generation is a new file object; the single-writer
            // object lock must move with the writer. It was taken on the
            // replacement before publication, and the writer takes it over
            // before anything here can fail, so the published object is never
            // unlocked, even when the rebind fails; only a Windows volume that
            // published through `ReplaceFileW` had to close it, and it is
            // locked below instead.
            let adopted = match self._lock.as_mut() {
                Some(lock) => match published.take_locked_guard() {
                    Some(guard) => {
                        lock.adopt_native_guard(guard);
                        true
                    }
                    None => false,
                },
                None => false,
            };
            #[cfg(test)]
            fail_rebind_after_publish_if_requested()?;
            let file = self.open_primary_generation(published)?;
            if !adopted && let Some(lock) = self._lock.as_mut() {
                lock.bind_native(file.raw(), &self.path)?;
            }
            let snapshot = SnapshotFile::new(file.try_clone()?)?;
            Ok((file, snapshot))
        })();

        match rebind {
            Ok((file, snapshot)) => {
                self.file = RecordFile::new(
                    file.with_device_flush(self.spec.device_flush)
                        .with_len_limit(self.spec.read_limits.file_len_limit()),
                );
                self.snapshot = snapshot;
                // The rewrite kept count of what the newest marker of the new
                // generation does not commit yet, and synced it all.
                self.commit_scope = scope;
                let last_resident_block_id = new_index.last().map(|entry| entry.block_id);
                // Rebinding succeeded and the complete new directory is ready.
                // Release the old private rows before optional compaction; an
                // assignment alone would keep them alive throughout its RHS.
                // The derived per-handle state comes from the new generation's
                // directory either way; whether the handle then keeps that
                // directory is what it kept before. A handle that kept no
                // record list does not start keeping one because it rewrote.
                // Record offsets moved, so every cached generic keyed tail is
                // stale.
                let derived = derive_index_state(directory_records(&new_index), true)?;
                let kept = self.index.is_retained();
                self.index = ResidentIndex::none_retained_counting(
                    self.snapshot.clone(),
                    self.spec,
                    new_index.record_count(),
                );
                if kept {
                    self.index = new_index.into_resident(self.snapshot.clone(), self.spec);
                }
                self.block_tails = derived.block_tails.expect("tails were requested");
                self.segment_cursor = derived.segment_cursor;
                // The same wholesale replacement: the newest entry is a
                // different record now, so the append-path shortcut that names
                // its block id is stale too.
                self.last_resident_block_id = last_resident_block_id;
                self.keyed_tails.invalidate_all();
                // The published file carries a *cold* mutable header block —
                // the rewrite could not carry the old offsets forward — so the
                // cached region has to say so too. Same length either way, which
                // is why nothing derived from `header_extensions.len()` moves.
                self.header_extensions =
                    header_extensions_for_replacement(self.spec, &self.header_extensions)?;
                // The published header's mutable blocks were reset to cold, and
                // one of them is the liveness bit. This handle still holds the
                // object, so leaving it clear would tell the *next* open that
                // the last writer released cleanly — and if this one then dies,
                // `mark_tail` would not run and `truncate_tail` would cut a tail
                // nobody was told about. Re-asserted rather than left to the
                // next open to notice, because by then it is the wrong answer.
                //
                // Not `mark_writer_open`: that re-reads the block for the
                // handle's own crash verdict, which would clobber the verdict
                // this handle already established at its open.
                self.write_liveness_flags(LIVENESS_FLAG_DIRTY)?;
                // The replacement's published end was reset to blank slots
                // with the other mutable blocks (see
                // `header_extensions_for_replacement`); this writer takes it
                // over and publishes the new generation's end.
                self.open_published_end()?;
                Ok(info)
            }
            Err(source) => {
                self.poison.poison();
                // the caller folds in a parent-directory sync failure it
                // already observed, via `Error::with_pending_parent_sync`.
                Err(crate::fallible::boxed_error(
                    source,
                    Error::ErrorContextAllocationFailed {
                        context: crate::AllocationFailureContext::PublishedRebind {
                            sequence: info.sequence,
                            parent_sync_pending: false,
                        },
                    },
                    |source| Error::PublishedButRebindFailed {
                        sequence: info.sequence,
                        source,
                        parent_sync: None,
                    },
                ))
            }
        }
    }

    fn validate_source_generation(&self) -> Result<()> {
        let current_len = self.file.len()?;
        if current_len != self.snapshot.len() {
            return Err(Error::InvalidCanonicalEncoding(
                "native file changed after it was indexed",
            ));
        }
        // What is validated is the handle's kept record list against the
        // file. A handle that keeps none has nothing that could have drifted:
        // every position it answers is read from the file itself.
        let Some(kept) = self.index.kept() else {
            return Ok(());
        };
        let mut file = self.snapshot.try_clone_file()?;
        validate_generation_index(self.spec, &mut file, append_log_start_for_file(self)?, kept)
    }
}
