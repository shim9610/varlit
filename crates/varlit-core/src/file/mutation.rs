// Changing records already written: dead marks, in-place replacement, rewrites
// and defragmentation, under the mutation permit. Included into `file.rs` with
// `include!`, so it shares that module's scope.

impl VarlitFile {
    /// Replaces a native user record while preserving its sequence number.
    ///
    /// The new generation is validated and synced before atomic publication.
    /// Existing readers remain attached to the old generation.
    pub fn replace_block<T: VarlitReplaceBlock>(
        &mut self,
        index: usize,
        block: &T,
    ) -> Result<ReplacementInfo> {
        let _permit = self.ensure_write()?;
        self.refuse_with_hash_chain(
            "replace_block is not supported with a hash chain: it changes a record the chain covers",
        )?;
        if !self.spec.layout.is_varlit_native_default() {
            return Err(Error::InvalidFormatSpec(
                "replacement is not supported for custom physical layouts",
            ));
        }
        if self.spec.has_matrix_blocks() || T::KIND == BlockKind::Matrix {
            return Err(Error::InvalidFormatSpec(
                "replacement is not supported for matrix storage",
            ));
        }
        // Log records never change once written; a region holds them
        // packed, with nothing to replace in place (log-as-matrix, "Lost
        // functions").
        self.refuse_with_log_region("replace_block is not supported on a file with a log region")?;
        if self.spec.keyed_storage.is_some() {
            return Err(Error::InvalidFormatSpec(
                "replace_block is not supported for keyed storage",
            ));
        }
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        // resolution and the target-version refusal are one step, and
        // there is no other way to address the target. See `ReplacementTarget`.
        let resolved =
            ReplacementTarget::resolve::<T>(&self.resident_directory("replace_block")?, index)?;
        let target_position = resolved.position();
        let target = resolved.entry().clone();
        let mut materialization = MaterializationBudget::new(self.spec);
        let old_logical_len = target.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
        materialization.consume(old_logical_len)?;
        let old_payload = target.read_logical_payload_snapshot(self.spec, &self.snapshot)?;
        let old: T = materialization.decode(&old_payload, T::ENDIAN.unwrap_or(self.spec.endian))?;
        T::validate_replacement(&old, block)?;

        let encoded = encode_logical_payload_limited(
            self.spec,
            block,
            T::ENDIAN.unwrap_or(self.spec.endian),
        )?;
        let replacement = prepare_user_record_payload(self.spec, T::ID, T::KIND, &encoded)?;
        let replacement_len = u64::try_from(replacement.bytes.len())
            .map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::RecordPayloadLen, replacement_len)?;
        let old_physical_len = target
            .checked_physical_end()?
            .checked_sub(target.record_offset)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "replacement physical length",
            })?;
        let new_physical_len = RECORD_HEADER_LEN
            .checked_add(replacement_len)
            .and_then(|len| len.checked_add(record_footer_len(self.spec)))
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "replacement physical length",
            })?;
        let info = ReplacementInfo {
            sequence: target.sequence,
            record_offset: target.record_offset,
            old_payload_len: target.payload_len,
            new_payload_len: replacement_len,
            old_physical_len,
            new_physical_len,
        };

        self.ensure_generation_rewrite_allowed()?;
        self.validate_source_generation()?;
        let mut new_index = RewriteDirectory::new(self.spec);
        let mut markers = RewrittenMarkers::new();

        let rewrite_append_start = append_log_start_for_file(self)?;
        // Segment coverage in the new generation, tracked exactly as the
        // writer's `SegmentCursor` tracks it in the old one.
        let mut segment_start = 0usize;
        let mut segment_covered_start: Option<u64> = None;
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
            temp_file.set_layout(self.spec.effective_anchors().layout(rewrite_append_start));
            let records = self.resident_directory("replace_block")?;
            let mut source_window = SourceWindow::new();
            let mut rewrite_summary = RewriteSummary::new();
            for (position, source_entry) in records.iter().enumerate() {
                let source_entry = source_entry?;
                let mut updated = source_entry.clone();
                let checkpoint_payload;
                let payload = if position == target_position {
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
                } else if source_entry.block_id == SEGMENT_BLOCK_ID {
                    // A segment payload is record offsets, and this rewrite
                    // moves them. Copying the bytes would publish a generation
                    // whose chain describes the file it replaced.
                    let record_offset = temp_file.stream_position()?;
                    RewritePayload::Index(IndexPayload {
                        entries: &new_index,
                        start: segment_start,
                        covered_start: Some(segment_covered_start.unwrap_or(rewrite_append_start)),
                        record_offset,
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
                } else if source_entry.block_id == COMMIT_BLOCK_ID
                    && let Some(payload) =
                        markers.payload(self.spec, &source_entry, temp_file.stream_position()?)
                {
                    payload
                } else {
                    RewritePayload::Snapshot {
                        offset: source_entry.payload_offset,
                        len: source_entry.payload_len,
                    }
                };
                updated = rewrite_replacement_record_streaming(
                    self.spec,
                    &self.snapshot,
                    &mut source_window,
                    &rewrite_summary,
                    &mut temp_file,
                    updated,
                    payload,
                    ChainRemap::Uniform(info),
                    &new_index,
                )?;
                if updated.block_id == SEGMENT_BLOCK_ID {
                    segment_covered_start = Some(updated.checked_physical_end()?);
                    segment_start = new_index.len() + 1;
                }
                // What makes the rewrite directory's binary search legal:
                // each record is written at `output.stream_position()` and
                // pushed in that order, so the prefix is strictly increasing in
                // `record_offset`. Asserted here, where the invariant is made,
                // because that is O(1) — asserting sortedness inside the lookup
                // would reintroduce the O(N) it exists to remove.
                debug_assert!(
                    new_index
                        .last()
                        .is_none_or(|last| last.record_offset < updated.record_offset)
                );
                rewrite_summary.note(&updated)?;
                markers.note(&updated);
                new_index.push(updated)?;
            }
            temp_file.flush()?;
            temp_file.sync_all()?;
            validate_replacement_generation_file(
                self.spec,
                &mut temp_file,
                append_log_start_for_file(self)?,
                &new_index,
            )?;
            Ok(())
        })();
        if let Err(error) = prepare_result {
            drop(temp_file);
            let _ = remove_file(&temp_path);
            return Err(error);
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
                self.rebind_replacement_generation(info, new_index, markers.scope, &mut published)
            }
            Ok(ReplaceDurability::ParentSyncPending(sync_error)) => {
                // Publication already happened: the pathname resolves to the
                // new generation, so the writer must move there regardless.
                //
                // `?` here would drop `sync_error` if the rebind failed
                // too, and `PublishedButRebindFailed` alone cannot say that
                // the published pathname is not yet durable. Both facts are
                // preserved instead.
                match self.rebind_replacement_generation(
                    info,
                    new_index,
                    markers.scope,
                    &mut published,
                ) {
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

    /// Publishes a same-size fixed replacement through a copy-on-write file
    /// generation.
    ///
    /// [`Error::PublishedButRebindFailed`] means publication already succeeded.
    /// Do not retry blindly; discard this poisoned writer and reopen the path.
    ///
    /// [`Error::PublishedButParentSyncPending`] also means publication already
    /// succeeded; the writer was rebound to the published generation and stays
    /// usable, but the rename is not yet guaranteed durable against power loss
    /// until the parent directory is synced (for example by a later successful
    /// publication or an explicit directory sync).
    /// Refuses an in-place record mutation on a segment-chained format.
    ///
    /// A segment payload records the header fields of every record it covers,
    /// and an in-place replacement restamps the sequence and checksum of a
    /// record that is already covered. Nothing rewrites the segment behind it,
    /// so the chain would keep describing the record as it was - and open would
    /// have no way to notice, because it reads no data record.
    ///
    /// Patching the covering segment instead was considered and is the shape
    /// §4A.5 rejected for the index anchor: an in-place rewrite of a derived
    /// structure, with a tear window a lock-free `open_readonly` can observe.
    /// So this is a capability trade rather than a repair: in-place fixed
    /// replacement and the segment chain are alternatives, and
    /// `replace_block` - which publishes a whole new generation, and re-encodes
    /// every segment payload against the new offsets - is available under both.
    /// Refuses a whole-generation rewrite for a format with a non-resident
    /// block.
    ///
    /// Both rewrite paths rebuild the new generation by iterating the resident
    /// index, which no longer mirrors every record: a non-resident block's
    /// records would be absent from the copy and silently dropped from the
    /// published file. This is a format-level refusal rather than a per-block
    /// one, because the loss is of blocks the caller did not name.
    fn ensure_generation_rewrite_allowed(&self) -> Result<()> {
        if self.spec.has_matrix_blocks() {
            return Err(Error::InvalidFormatSpec(
                "record generation replacement is not supported for matrix storage",
            ));
        }
        if self.spec.has_non_resident_blocks() {
            return Err(Error::InvalidFormatSpec(
                "a generation rewrite is not supported for a format with a non-resident block",
            ));
        }
        Ok(())
    }

    fn ensure_in_place_replacement_allowed(&self) -> Result<()> {
        self.refuse_with_hash_chain(
            "in-place replacement is not supported with a hash chain: it changes records the chain covers",
        )?;
        // A record of a region is packed into region records with others, so
        // it has no place of its own to patch; without this refusal the
        // resolved position fails the generation check and reads as damage.
        self.refuse_with_log_region(
            "in-place replacement is not supported on a file with a log region",
        )?;
        if self.spec.index_policy.segment_on_flush {
            return Err(Error::InvalidFormatSpec(
                "in-place replacement is not supported for segment_on_flush formats",
            ));
        }
        // The digest is the same shape of hazard as the segment above, and it
        // is worse in what it costs. `replace_fixed` publishes by copying the
        // generation byte for byte and patching one record, so it rewrites no
        // derived record at all - while assigning the replacement a *fresh*
        // sequence, which raises the file's true maximum above the mark the
        // copied digest still reports.
        //
        // A scan recounts and is unaffected, which is why `checkpoint_on_flush`
        // needs no refusal here and was measured not to. The digest is the one
        // derived record a lazy open *trusts instead of recounting*: it seeds
        // its writer with `sequence_high_water + 1`, so the next append lands
        // on the sequence the replacement took and the file stops opening with
        // `InvalidCanonicalEncoding("duplicate native record sequence")`.
        //
        // Measured before this refusal, on `crc32 + open_digest_on_flush`, 64
        // records: `replace_fixed` gave the replacement sequence 65, the digest
        // went on reporting 64, and the next lazy append also took 65.
        //
        // A capability trade, not a loss: `open_digest_on_flush` forces
        // `block_offset_chain` on, so `replace` routes such a format to
        // `replace_block`, which republishes and rebuilds the digest. Only a
        // caller naming this method directly sees the refusal.
        if self.spec.index_policy.open_digest_on_flush {
            return Err(Error::InvalidFormatSpec(
                "in-place replacement is not supported for open_digest_on_flush formats",
            ));
        }
        // A single-barrier marker names the checksum of every record it
        // commits, and a patched record has another: the transaction would
        // read as torn, refused by a reader and cut by the next writer.
        // `replace` routes these formats to `replace_block`, which builds the
        // markers again.
        if self.spec.commit_policy.single_barrier() {
            return Err(Error::InvalidFormatSpec(
                "in-place replacement is not supported with single-barrier commits",
            ));
        }
        Ok(())
    }

    /// Marks the record at `record_offset` dead.
    ///
    /// The one mutation varlit makes to a record that is not a rewrite of it.
    /// It sets a bit in the footer's trailing word — four bytes, outside the
    /// record checksum — and touches nothing else: the payload is not read, no
    /// checksum is recomputed, no record moves, and the file does not grow.
    ///
    /// # What a dead record is, and is not
    ///
    /// It is **advisory**. The record is still framed, still read back by
    /// `blocks`, `scan` and `record_map`, and still part of every chain that
    /// points at it. Nothing is hidden, because hiding it would silently change
    /// what a chain walk means and would make the mark a data-loss operation
    /// rather than a note. What consumes it is a defragmenting rewrite, which
    /// is the operation that can actually drop a record and rebuild the chains
    /// that named it.
    ///
    /// Read it back with [`RecordIndexEntry::is_dead`].
    ///
    /// # Refusals
    ///
    /// - `InvalidFormatSpec` unless the format declares
    ///   `liveness: footer_flags`; without it the word is a reserved field that
    ///   every reader requires to be zero.
    /// - `ReservedBlockId` for an internal record. Marking a commit marker or a
    ///   segment dead would make a defragmenter drop the very records that say
    ///   where the commit boundary is.
    /// - Whatever framing the record at `record_offset` fails with, if it is
    ///   not a record.
    ///
    /// Membership is checked in the private offset directory. Unproven lazy,
    /// serialized-directory and non-resident offsets use an incremental boundary
    /// directory. Each frame is discovered once per snapshot lineage; reverse,
    /// random and repeated requests reuse exact membership. The first request
    /// can scan a prefix. Boundary rows borrow the existing index-buffer budget
    /// and spill eight bytes per discovered record to temporary storage as needed.
    /// A small stack window amortizes reads of adjacent small records; large
    /// payloads are skipped. No payload-sized allocation is made.
    ///
    /// # Durability
    ///
    /// Not synced here. The mark rides the next `flush`/`commit`/`sync` like
    /// any other write; a crash before one leaves the record alive, which is
    /// the safe direction — a defragmenter that has not been told keeps data it
    /// could have dropped.
    pub fn mark_record_dead(&mut self, record_offset: u64) -> Result<()> {
        self.set_record_mutable_flags(record_offset, RECORD_MUTABLE_FLAG_DEAD)
    }

    fn set_record_mutable_flags(&mut self, record_offset: u64, set: u32) -> Result<()> {
        let _permit = self.ensure_write()?;
        self.refuse_with_hash_chain(
            "marking records dead is not supported with a hash chain: defragment would drop records the chain covers",
        )?;
        if self.spec.liveness_policy != LivenessPolicy::FooterFlags {
            return Err(Error::InvalidFormatSpec(
                "marking a record requires liveness: footer_flags",
            ));
        }
        let use_sequence_hint =
            self.index.has_sequence_hint() && !self.index.has_uniform_boundary(record_offset);
        if !use_sequence_hint {
            self.require_native_record_boundary(record_offset)?;
        }
        let parsed = fault_record_entry_for_mark_with(
            self.snapshot.len(),
            self.index.len(),
            self.spec,
            record_offset,
            |at, bytes| self.snapshot.read_exact_at(at, bytes),
        );
        let entry = match parsed {
            Ok(entry) => entry,
            Err(error) => {
                // Preserve the original boundary-error priority on malformed
                // or interior offsets even when parsing was attempted first.
                if use_sequence_hint {
                    self.require_native_record_boundary(record_offset)?;
                }
                return Err(error);
            }
        };
        if use_sequence_hint
            && !self
                .index
                .matches_sequence_hint(record_offset, entry.sequence)?
        {
            self.require_native_record_boundary(record_offset)?;
            // A genuine row with a sequence gap does not fit this hint. Keep
            // later marks on the established lookup path for this generation.
            self.index.disable_sequence_hint();
        }
        self.write_framed_record_flags(&entry, set)
    }

    #[inline]
    fn require_native_record_boundary(&mut self, record_offset: u64) -> Result<()> {
        if self.index.has_verified_boundary(record_offset)? {
            Ok(())
        } else {
            self.require_uncached_native_boundary(record_offset)
        }
    }

    #[cold]
    #[inline(never)]
    fn require_uncached_native_boundary(&mut self, record_offset: u64) -> Result<()> {
        let append_start = append_log_start_for_file(self)?;
        // A handle without a list proves the boundary from the nearest anchor
        // at or before it: the anchor names the record spanning it, written by
        // the writer and not reachable from user payload, so walking forward
        // from that record's start reaches every boundary up to the target.
        // At most one anchor spacing is framed, wherever the target lies.
        if !self.index.is_retained()
            && record_offset >= append_start
            && record_offset < self.snapshot.len()
            && !self.index.boundary_cached(record_offset)?
            && let Some(start) = self.anchored_walk_start(record_offset)?
            && start > self.index.boundary_frontier().unwrap_or(append_start)
        {
            return self.walk_to_boundary(start, record_offset);
        }
        self.index.verify_boundary(append_start, record_offset)
    }

    /// Where a boundary walk to `offset` may start: the record spanning the
    /// nearest intact anchor at or before it. `None` before the first anchor,
    /// without anchors, or when that anchor is damaged, which leaves the
    /// caller on the cached proof.
    fn anchored_walk_start(&self, offset: u64) -> Result<Option<u64>> {
        let Some(layout) = self.file.anchor_layout() else {
            return Ok(None);
        };
        let k = layout.anchors_before(offset.saturating_add(1));
        if k == 0 {
            return Ok(None);
        }
        let append_start = append_log_start_for_file(self)?;
        Ok(self
            .snapshot
            .anchor(k)?
            .map(|anchor| anchor.record_start)
            .filter(|start| *start >= append_start && *start <= offset))
    }

    /// Frames forward from `start` and succeeds only if a record begins at
    /// exactly `offset`.
    fn walk_to_boundary(&self, start: u64, offset: u64) -> Result<()> {
        let mut window = crate::file::ReadAhead::new()?;
        let mut at = start;
        while at < offset {
            let entry = window.frame(&self.snapshot, self.spec, at)?;
            validate_record_entry(&self.spec, &entry)?;
            let end = entry.checked_physical_end()?;
            if end <= at || end > self.snapshot.len() {
                return Err(Error::CorruptTail { offset: at });
            }
            at = end;
        }
        if at == offset {
            Ok(())
        } else {
            Err(Error::InvalidCanonicalEncoding(
                "offset is not a native record boundary",
            ))
        }
    }

    #[inline]
    fn write_framed_record_flags(&mut self, entry: &RecordIndexEntry, set: u32) -> Result<()> {
        validate_record_entry(&self.spec, entry)?;
        if entry.block_id >= RESERVED_BLOCK_ID_START {
            return Err(Error::ReservedBlockId(entry.block_id));
        }
        let Some(footer_offset) = entry.footer_offset else {
            return Err(Error::InvalidFormatSpec(
                "marking a record requires a record footer",
            ));
        };
        let Some(word_offset) =
            footer_offset.checked_add(RECORD_FOOTER_LEN - RECORD_FOOTER_MUTABLE_LEN)
        else {
            return Err(Error::ResourceArithmeticOverflow {
                resource: "record footer offset",
            });
        };
        let updated = entry.mutable_flags | set;
        if updated == entry.mutable_flags {
            // Already marked. Skipping the write is not an optimisation — it
            // keeps a repeated mark from being a repeated dirtying of a page
            // that readers may be faulting.
            return Ok(());
        }
        self.file
            .overwrite_record_mutable_flags(word_offset, updated.to_le_bytes())?;
        Ok(())
    }

    /// Whether the record at `record_offset` is marked dead.
    ///
    /// Frames the record and reads its footer, so this costs one record's
    /// worth of positional reads. Reading a run of entries through
    /// [`record_map`](Self::record_map) and asking each
    /// [`RecordIndexEntry::is_dead`] costs the same framing once.
    pub fn record_is_dead(&self, record_offset: u64) -> Result<bool> {
        let entry = fault_record_entry(&self.snapshot, self.spec, record_offset, false)?;
        Ok(entry.is_dead())
    }
}

include!("mutation/defragment.rs");
include!("mutation/replace_fixed.rs");
include!("mutation/rewrite.rs");
