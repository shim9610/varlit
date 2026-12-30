// Defragmenting: rewriting the file without the records marked dead.

// Included by `mutation.rs`, whose module it shares.

impl VarlitFile {
    /// Rewrites the file without the records marked dead.
    ///
    /// Publishes by the same route `replace_*` uses — a temp file in the same
    /// directory, synced, then renamed over the pathname — so a reader open
    /// across it keeps its own generation whole and `is_current` /
    /// `reopen_readonly` are how it moves. The cost of that route is peak disk:
    /// both generations exist at once.
    ///
    /// Every internal record is kept. Commit markers stay where they are, and
    /// the derived ones — index checkpoints, segments, open digests — are
    /// rebuilt from the records already written rather than copied, because
    /// their payloads *are* record offsets and this moves them.
    ///
    /// # The part that is not a delta
    ///
    /// `replace_block` resizes one record and removes none, so a single
    /// subtraction translates every chain link. Here each survivor moves by a
    /// different amount and some predecessors are gone, so the links are
    /// remapped through a table per chain. Substituting a uniform delta does
    /// not publish a corrupt file: it is refused at write time with
    /// `InvalidRecordFooter`, because every link is resolved against the prefix
    /// already written and must name an earlier record of the same block.
    /// Measured, rather than assumed.
    ///
    /// A link whose whole chain was dropped is **cleared**, not pointed
    /// somewhere plausible.
    ///
    /// # Cost
    ///
    /// One rewritten generation and private page-compressed metadata. The
    /// directory and chain remapping share the existing index buffer budget;
    /// their temporary disk storage scales with record count. Publication
    /// adopts the completed directory without writing a second copy. It needs
    /// the resident directory, so a lazily opened handle refuses by name.
    pub fn defragment(&mut self) -> Result<DefragmentReport> {
        let _permit = self.ensure_write()?;
        self.refuse_with_hash_chain(
            "defragment is not supported with a hash chain: it drops and moves records the chain covers",
        )?;
        if self.spec.liveness_policy != LivenessPolicy::FooterFlags {
            return Err(Error::InvalidFormatSpec(
                "defragment requires liveness: footer_flags — without it no record is ever dead",
            ));
        }
        if !self.spec.layout.is_varlit_native_default() {
            return Err(Error::InvalidFormatSpec(
                "defragment is not supported for custom physical layouts",
            ));
        }
        if self.spec.has_matrix_blocks() {
            return Err(Error::InvalidFormatSpec(
                "defragment is not supported for matrix storage",
            ));
        }
        // Keyed-storage pages are records updated in place; a copying
        // rewrite would move them out from under the heap's metadata.
        self.refuse_with_log_region("defragment is not supported on a file with a log region")?;
        if self.spec.keyed_storage.is_some() {
            return Err(Error::InvalidFormatSpec(
                "defragment is not supported for keyed storage",
            ));
        }
        self.ensure_generation_rewrite_allowed()?;

        let bytes_before = self.file.physical_len()?;
        let mut new_index = RewriteDirectory::new(self.spec);
        let mut markers = RewrittenMarkers::new();
        // One entry per record, per chain: a survivor maps its old offset to
        // its new one, and a dropped record inherits whatever its own
        // predecessor in that chain resolved to. Absent means "nothing in this
        // chain survived".
        let mut remap = OffsetRemap::new(self.spec);

        let rewrite_append_start = append_log_start_for_file(self)?;
        let mut segment_start = 0usize;
        let mut segment_covered_start: Option<u64> = None;
        let mut dropped = 0usize;
        let (temp_path, temp_file) = create_rewrite_temp_file(&self.path, Some(&self.file))?;
        let mut temp_file = temp_file
            .with_device_flush(self.spec.device_flush)
            .with_len_limit(self.spec.read_limits.file_len_limit());
        let prepare_result = (|| -> Result<()> {
            if let Ok(permissions) = self.file.permissions() {
                temp_file.raw().set_permissions(permissions)?;
            }
            let replacement_extensions =
                header_extensions_for_replacement(self.spec, &self.header_extensions)?;
            write_native_file_header(&mut temp_file, self.spec, &replacement_extensions)?;
            // The replacement carries this spec's anchors from its append log
            // on, as its header now says.
            temp_file.set_layout(self.spec.effective_anchors().layout(rewrite_append_start));
            let mut source_end = rewrite_append_start;
            let records = self.resident_directory("defragment")?;
            let mut source_window = SourceWindow::new();
            let mut rewrite_summary = RewriteSummary::new();
            for source_entry in records.iter() {
                let source_entry = source_entry?;
                let old_offset = source_entry.record_offset;
                // Prove directory coverage while copying, including records
                // dropped below. Serialized rows cannot skip bytes or name an
                // embedded header. This reuses headers already read here.
                if old_offset != source_end {
                    return Err(Error::InvalidCanonicalEncoding(
                        "defragment source directory is not contiguous",
                    ));
                }
                source_end = source_entry.checked_physical_end()?;
                // Internal records carry commit and navigation state, never
                // user liveness. Refuse a damaged mark before publishing a
                // generation that could erase its commit boundary.
                if source_entry.block_id >= RESERVED_BLOCK_ID_START && source_entry.is_dead() {
                    return Err(Error::InvalidRecordFooter {
                        offset: source_entry.footer_offset.unwrap_or(old_offset),
                    });
                }
                if source_entry.is_dead() {
                    // Dropped. A link that pointed here has to reach past it to
                    // whatever this record itself pointed at, in the same
                    // chain — which is already resolved, because predecessors
                    // are written before their successors.
                    let block = source_entry
                        .prev_same_block_offset
                        .map(|offset| remap.get(offset, Chain::Block))
                        .transpose()?
                        .flatten();
                    let key = source_entry
                        .prev_same_key_offset
                        .map(|offset| remap.get(offset, Chain::Key))
                        .transpose()?
                        .flatten();
                    remap.push(old_offset, block, key)?;
                    dropped += 1;
                    continue;
                }
                let mut updated = source_entry.clone();
                let checkpoint_payload;
                let payload = if source_entry.block_id == INDEX_BLOCK_ID {
                    RewritePayload::Index(IndexPayload {
                        entries: &new_index,
                        start: 0,
                        covered_start: None,
                        record_offset: temp_file.stream_position()?,
                    })
                } else if source_entry.block_id == SEGMENT_BLOCK_ID {
                    let record_offset = temp_file.stream_position()?;
                    RewritePayload::Index(IndexPayload {
                        entries: &new_index,
                        start: segment_start,
                        covered_start: Some(segment_covered_start.unwrap_or(rewrite_append_start)),
                        record_offset,
                    })
                } else if source_entry.block_id == OPEN_DIGEST_BLOCK_ID {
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
                    ChainRemap::Tables(&remap),
                    &new_index,
                )?;
                remap.push(
                    old_offset,
                    Some(updated.record_offset),
                    Some(updated.record_offset),
                )?;
                if updated.block_id == SEGMENT_BLOCK_ID {
                    segment_covered_start = Some(updated.checked_physical_end()?);
                    segment_start = new_index.len() + 1;
                }
                debug_assert!(
                    new_index
                        .last()
                        .is_none_or(|last| last.record_offset < updated.record_offset)
                );
                rewrite_summary.note(&updated)?;
                markers.note(&updated);
                new_index.push(updated)?;
            }
            if source_end != self.snapshot.len() {
                return Err(Error::CorruptTail { offset: source_end });
            }
            temp_file.flush()?;
            temp_file.sync_all()?;
            validate_replacement_generation_file(
                self.spec,
                &mut temp_file,
                rewrite_append_start,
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
        // All chain links and replacement coverage have been validated. The
        // remap is no longer needed; release its heap and spill file before
        // adopting (and optionally compacting) the new private directory.
        drop(remap);

        // Only the two fields the rebind actually reads: it returns this value
        // (which this operation discards in favour of its own report) and names
        // `sequence` in the poisoned-publication error. `record_offset` and the
        // payload lengths would describe a single replaced record, which this
        // operation does not have — so they are zero rather than plausible, and
        // the value never leaves this function.
        let info = ReplacementInfo {
            sequence: new_index.maximum_sequence(),
            record_offset: 0,
            old_payload_len: 0,
            new_payload_len: 0,
            old_physical_len: bytes_before,
            new_physical_len: 0,
        };
        match publish_replacement(
            &mut published,
            &temp_path,
            &self.path,
            &self.file,
            self.spec.device_flush,
        ) {
            Ok(ReplaceDurability::Durable) => {
                self.rebind_replacement_generation(info, new_index, markers.scope, &mut published)?;
            }
            Ok(ReplaceDurability::ParentSyncPending(sync_error)) => {
                return match self.rebind_replacement_generation(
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
                };
            }
            Err(error) => {
                // The pin first: the temp's removal should not wait on it.
                drop(published);
                return Err(self.fail_publication(&temp_path, error));
            }
        }
        Ok(DefragmentReport {
            records_dropped: dropped,
            bytes_before,
            bytes_after: self.file.physical_len()?,
        })
    }
}
