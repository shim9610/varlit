// Replacing a fixed-size record in place.

// Included by `mutation.rs`, whose module it shares.

impl VarlitFile {
    /// Replaces the `index`-th record of the fixed block `T` (counting only `T`'s records, from
    /// zero) with `block`, which must encode to the same length ([`Error::ReplaceSizeMismatch`]
    /// otherwise). The file is copied with that one record patched and the copy published in its
    /// place. The record takes a new sequence, which is returned. Not supported with a hash chain,
    /// a log region or `segment_on_flush`.
    pub fn replace_fixed<T: VarlitBlock>(&mut self, index: usize, block: &T) -> Result<u64> {
        let _permit = self.ensure_write()?;
        self.ensure_in_place_replacement_allowed()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        if T::KIND != BlockKind::Fixed {
            return Err(Error::BlockKindMismatch {
                expected: BlockKind::Fixed,
                actual: T::KIND,
            });
        }
        // resolution and the target-version refusal are one step, and
        // there is no other way to address the target. See `ReplacementTarget`.
        let resolved =
            ReplacementTarget::resolve::<T>(&self.resident_directory("replace_block")?, index)?;
        let target_position = resolved.position();

        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        let payload = encode_logical_payload_limited(self.spec, block, endian)?;
        let payload_len =
            u64::try_from(payload.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::RecordPayloadLen, payload_len)?;
        self.spec
            .read_limits
            .check(ReadLimitKey::LogicalPayloadLen, payload_len)?;
        let old_len = resolved.entry().payload_len;
        if old_len != payload_len {
            return Err(Error::ReplaceSizeMismatch {
                old: old_len,
                new: payload_len,
            });
        }
        self.ensure_generation_rewrite_allowed()?;
        self.validate_source_generation()?;

        let sequence = self.sequence_state.available()?;
        let entry = resolved.entry().clone();
        let mut footer_bytes = [0; crate::width::small(RECORD_FOOTER_LEN)];
        let footer = if let Some(footer_offset) = entry.footer_offset {
            self.snapshot
                .read_exact_at(footer_offset, &mut footer_bytes)?;
            &footer_bytes[..]
        } else {
            &[]
        };
        let header = RecordHeaderFields {
            block_id: entry.block_id,
            block_version: entry.block_version,
            flags: entry.flags,
            sequence,
            payload_len: entry.payload_len,
            checksum: 0,
            uncompressed_len_hint: entry.uncompressed_len_hint,
        };
        let checksum =
            checksum_record_fields(self.spec, entry.record_offset, header, &payload, footer)?;
        let header_bytes = encode_native_record_header(
            RecordHeaderFields { checksum, ..header },
            entry.record_offset,
            record_footer_len(self.spec),
        )?;
        let record_offset = entry.record_offset;
        let payload_offset = entry.payload_offset;

        // A handle that keeps a record list gets the new generation's list.
        // One that keeps none needs nothing from a walk: the patch is the same
        // size in the same place, so every offset, tail and segment position
        // stands, and only the patched record is checked in the copy.
        let new_index = if self.index.is_retained() {
            let mut new_index = RewriteDirectory::new(self.spec);
            let records = self.resident_directory("replace_block")?;
            for (position, source) in records.iter().enumerate() {
                let mut updated = source?;
                if position == target_position {
                    updated.sequence = sequence;
                    updated.checksum = checksum;
                }
                new_index.push(updated)?;
            }
            Some(new_index)
        } else {
            None
        };

        // The copy below reproduces the header verbatim, warm region included,
        // and that table would describe a file whose true sequence maximum is
        // no longer the one it can be derived from. See
        // `header_tails_invalidation`.
        let cold_tails = self.header_tails_invalidation()?;

        let (temp_path, temp_file) = create_rewrite_temp_file(&self.path, Some(&self.file))?;
        let mut temp_file = temp_file
            .with_device_flush(self.spec.device_flush)
            .with_len_limit(self.spec.read_limits.file_len_limit());
        let prepare_result = (|| -> Result<()> {
            if let Ok(permissions) = self.file.permissions() {
                temp_file.raw().set_permissions(permissions)?;
            }
            // A byte-for-byte copy, anchors included: the replacement has the
            // same header and so the same layout, and only the patched record
            // differs.
            self.snapshot.copy_physical_to(temp_file.raw_mut())?;
            temp_file.set_layout(self.file.anchor_layout());
            // The patched record takes a new sequence, which the copied
            // anchors' summaries past it must count in their high-water mark.
            temp_file.raise_summary_sequences_from(record_offset, sequence)?;
            temp_file.overwrite_at(record_offset, &header_bytes)?;
            temp_file.overwrite_at(payload_offset, &payload)?;
            if let Some((offset, cold)) = cold_tails.as_ref() {
                temp_file.overwrite_at(*offset, cold)?;
            }
            temp_file.flush()?;
            temp_file.sync_all()?;
            match &new_index {
                Some(new_index) => validate_generation_file(
                    self.spec,
                    &mut temp_file,
                    append_log_start_for_file(self)?,
                    new_index,
                )?,
                None => {
                    // The copy is the validated snapshot byte for byte; what
                    // changed is the one record, framed and checksummed here.
                    let len = temp_file.len()?;
                    let mut accounting = ScanAccounting::default();
                    match read_record_entry_at(
                        &self.spec,
                        &mut temp_file,
                        len,
                        record_offset,
                        ScanChecks {
                            partial_boundary: None,
                            checksum_boundary: None,
                            verify_checksums: true,
                            follows_writer: false,
                        },
                        &mut accounting,
                    )? {
                        RecordRead::Entry(patched)
                            if patched.sequence == sequence && patched.checksum == checksum => {}
                        _ => {
                            return Err(Error::InvalidCanonicalEncoding(
                                "the patched record does not read back",
                            ));
                        }
                    }
                }
            }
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
                self.rebind_published_generation(sequence, new_index, &mut published)
            }
            Ok(ReplaceDurability::ParentSyncPending(sync_error)) => {
                // Publication already happened: the pathname resolves to the
                // new generation, so the writer must move there regardless.
                //
                // `?` here would drop `sync_error` if the rebind failed
                // too, and `PublishedButRebindFailed` alone cannot say that
                // the published pathname is not yet durable. Both facts are
                // preserved instead.
                match self.rebind_published_generation(sequence, new_index, &mut published) {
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

    /// Replaces a fixed record by mutating this file object directly.
    ///
    /// # Errors
    ///
    /// the target is selected by block id, so a version mismatch between
    /// `T` and the stored record is refused with
    /// [`Error::BlockVersionMismatch`], exactly as [`VarlitFile::replace_fixed`]
    /// does. Otherwise `T`'s payload would be written under the stored
    /// record's older version header. The refusal is not a step this function
    /// performs; it is a precondition of resolving the target at all. See
    /// `ReplacementTarget`.
    ///
    /// # Safety
    ///
    /// The caller must exclude every reader, writer, mapping, raw reference,
    /// handle, thread, and process for this operation and for the lifetime of
    /// every view that could observe the affected object.
    ///
    /// For a keyed block in a format with `keyed_offset_chain`, the caller
    /// must additionally **not change the record's key** . This entry
    /// point takes `T: VarlitBlock`, which exposes no key, so the requirement
    /// cannot be checked here, and unlike the copy-on-write paths there is no
    /// new generation in which the chain could be rebuilt: records appended
    /// after this one already carry `prev_same_key_offset` pointers into it,
    /// and rewriting its key in place would leave them linking a record that
    /// now claims a different key. Ordinary keyed replacement enforces the
    /// same-key contract through
    /// [`crate::VarlitReplaceBlock::validate_replacement`]; here it is part of
    /// the unsafe contract.
    ///
    /// What this function *does* guarantee, whether or not the contract is
    /// honoured, is that no resident keyed-tail cache survives the mutation:
    /// the affected block's tail map is dropped **before** the first byte is
    /// written, so a stale predecessor can never be read afterwards, not even
    /// if the write fails part-way or the contract above is violated.
    #[allow(
        unsafe_code,
        reason = "an `unsafe fn` whose exclusivity contract the caller accepts"
    )]
    pub unsafe fn replace_fixed_in_place_exclusive<T: VarlitBlock>(
        &mut self,
        index: usize,
        block: &T,
    ) -> Result<u64> {
        self.check_write()?;
        self.ensure_in_place_replacement_allowed()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        if T::KIND != BlockKind::Fixed {
            return Err(Error::BlockKindMismatch {
                expected: BlockKind::Fixed,
                actual: T::KIND,
            });
        }
        // resolution and the target-version refusal are one step, and
        // there is no other way to address the target. See `ReplacementTarget`.
        let target =
            ReplacementTarget::resolve::<T>(&self.resident_directory("replace_block")?, index)?;
        let payload = encode_logical_payload_limited(
            self.spec,
            block,
            T::ENDIAN.unwrap_or(self.spec.endian),
        )?;
        let payload_len =
            u64::try_from(payload.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::RecordPayloadLen, payload_len)?;
        self.spec
            .read_limits
            .check(ReadLimitKey::LogicalPayloadLen, payload_len)?;
        let entry = target.entry().clone();
        if entry.payload_len != payload_len {
            return Err(Error::ReplaceSizeMismatch {
                old: entry.payload_len,
                new: payload_len,
            });
        }
        self.ensure_generation_rewrite_allowed()?;
        self.validate_source_generation()?;
        let sequence = self.sequence_state.available()?;
        let entry = target.entry().clone();
        let mut footer_bytes = [0; crate::width::small(RECORD_FOOTER_LEN)];
        let footer = if let Some(footer_offset) = entry.footer_offset {
            self.snapshot
                .read_exact_at(footer_offset, &mut footer_bytes)?;
            &footer_bytes[..]
        } else {
            &[]
        };
        let header = RecordHeaderFields {
            block_id: entry.block_id,
            block_version: entry.block_version,
            flags: entry.flags,
            sequence,
            payload_len,
            checksum: 0,
            uncompressed_len_hint: entry.uncompressed_len_hint,
        };
        let checksum =
            checksum_record_fields(self.spec, entry.record_offset, header, &payload, footer)?;
        let header_bytes = encode_native_record_header(
            RecordHeaderFields { checksum, ..header },
            entry.record_offset,
            record_footer_len(self.spec),
        )?;
        // Before the record changes, not after: this mutates the live file, so
        // the ordering is the only thing standing between a crash here and a
        // file whose header table outlives the invariant it was derived under.
        // See `header_tails_invalidation`.
        self.retire_header_tails_in_place()?;
        let write_result = self.ensure_write()?.overwrite_record_bytes_in_place(
            target,
            sequence,
            &header_bytes,
            &payload,
        );
        if let Err(error) = write_result {
            self.poison.poison();
            return Err(error);
        }
        // No index update. `overwrite_record_bytes_in_place` above wrote and
        // flushed a header carrying this sequence and this checksum, and the
        // entry for this position is rebuilt from that header — so the restamp
        // this used to perform would copy the file's own bytes onto themselves.
        self.publish_sequence(sequence);
        Ok(sequence)
    }
}
