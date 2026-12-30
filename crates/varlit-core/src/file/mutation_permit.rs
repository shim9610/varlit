// Writes under the file's mutation permit.

// Included by `file.rs`, whose module it shares.

impl FileMutationPermit<'_> {
    /// Overwrites an already-indexed record's header and payload in place.
    ///
    ///  and , mechanical enforcement. This function holds no addressing
    /// and no invalidation of its own: it takes a [`ReplacementTarget`], whose
    /// only constructor performed the `T::VERSION` refusal, and turns it into a
    /// [`RecordOverwrite`], whose only constructor drops the target block's
    /// resident keyed-tail map. The write is then performed by
    /// `RecordFile::overwrite_indexed_record`, which consumes the
    /// [`RecordOverwrite`] by value and is the only route to those bytes,
    /// because the raw handle is unnameable outside `mod record_file`.
    ///
    /// So the two properties below are not properties of this function that a
    /// sibling could fail to repeat; they are properties of *addressing an
    /// already-indexed record at all*:
    ///
    /// * The invalidation runs **before** the first byte reaches disk, so it
    ///   also covers a write that fails half-way, a poisoned writer that is
    ///   later inspected, and a caller that violates the same-key contract.
    /// * It is infallible and allocation-free (a `HashMap::remove`), so it
    ///   introduces no fallible step of its own, in either direction of
    ///   invariant 3.
    ///
    /// Round 12 stated the same guarantee for a function that a new seek/write
    /// pair elsewhere in this file could simply bypass, and re-verification
    /// compiled exactly that bypass. The bypass no longer builds.
    fn overwrite_record_bytes_in_place(
        &mut self,
        target: ReplacementTarget,
        sequence: u64,
        header_bytes: &[u8],
        payload: &[u8],
    ) -> Result<()> {
        self.check()?;
        // Both preconditions are discharged by constructing the permission:
        // the version refusal happened in `ReplacementTarget::resolve`, and
        // `prepare` drops the keyed-tail map before the write below.
        let writer: &mut VarlitFile = self;
        let write = RecordOverwrite::prepare(target, &mut writer.keyed_tails)?;
        writer
            .file
            .overwrite_indexed_record(write, sequence, header_bytes, payload)
    }
    /// Appends the user record encoded at `buffer[room..]`; see
    /// [`prepare_user_record_payload_in_room`] for what the room is for.
    fn write_user_record(
        &mut self,
        block_id: u32,
        block_version: u16,
        kind: BlockKind,
        buffer: &mut [u8],
        room: usize,
        prev_same_key_offset: Option<u64>,
    ) -> Result<AppendInfo> {
        self.check()?;
        let payload = prepare_user_record_payload_in_room(self.spec, block_id, kind, buffer, room)?;
        self.write_record_with_prev_key(
            block_id,
            block_version,
            payload.flags,
            payload.uncompressed_len_hint,
            &payload.bytes,
            prev_same_key_offset,
        )
    }
    /// The crate's single record-append core.
    ///
    /// Shape B, mechanical enforcement. It used to call
    /// [`VarlitFile::ensure_write`] itself, which is a convention: a sibling append
    /// helper written next month could seek and `write_all` without one, which
    /// is precisely the defect  was in `stream.rs`. It now demands the
    /// [`MutationPermit`] instead, so the check is the caller's precondition
    /// and the compiler enforces that every route to an append has made it.
    fn commit_scope_initialized(&self) -> bool {
        self.commit_scope.initialized
    }

    /// One barrier per handle: what an earlier handle left unsynced is made
    /// durable before the newest marker becomes this handle's anchor.
    fn initialize_commit_scope(&mut self) -> Result<()> {
        self.prove_what_is_written()?;
        let anchor = self.block_tails.tail(COMMIT_BLOCK_ID);
        self.commit_scope.anchor_at(anchor);
        Ok(())
    }

    fn commit_scope_marker(&self) -> scan::CommitMarkerV2 {
        self.commit_scope.marker()
    }

    fn write_record_with_prev_key(
        &mut self,
        block_id: u32,
        block_version: u16,
        flags: u16,
        uncompressed_len_hint: u32,
        payload: &[u8],
        prev_same_key_offset: Option<u64>,
    ) -> Result<AppendInfo> {
        self.write_record_payload(
            block_id,
            block_version,
            flags,
            uncompressed_len_hint,
            AppendPayload::Bytes(payload),
            prev_same_key_offset,
        )
    }

    /// Appends an in-place matrix record whose payload is `prefix` followed
    /// by zeros up to `len` bytes, written without a buffer of that size.
    pub(super) fn append_zeroed_matrix_record(
        &mut self,
        block_version: u16,
        prefix: &[u8],
        len: u64,
    ) -> Result<AppendInfo> {
        self.write_record_payload(
            MATRIX_TILE_BLOCK_ID,
            block_version,
            RECORD_FLAG_INTERNAL | RECORD_FLAG_IN_PLACE,
            0,
            AppendPayload::Zeroed { prefix, len },
            None,
        )
    }

    /// Appends an in-place matrix record of `len` payload bytes left as a
    /// hole (see [`AppendPayload::Hole`]).
    pub(super) fn append_hole_matrix_record(
        &mut self,
        block_version: u16,
        len: u64,
    ) -> Result<AppendInfo> {
        self.write_record_payload(
            MATRIX_TILE_BLOCK_ID,
            block_version,
            RECORD_FLAG_INTERNAL | RECORD_FLAG_IN_PLACE,
            0,
            AppendPayload::Hole { len },
            None,
        )
    }

    fn write_record_payload(
        &mut self,
        block_id: u32,
        block_version: u16,
        flags: u16,
        uncompressed_len_hint: u32,
        payload: AppendPayload<'_>,
        prev_same_key_offset: Option<u64>,
    ) -> Result<AppendInfo> {
        self.check()?;
        // No log record goes into a chained file before its commit point can
        // link it, except those an open closes a marked tail with.
        if block_id != MATRIX_TILE_BLOCK_ID
            && block_id != CHAIN_LINK_BLOCK_ID
            && !self.commits_marked_tail_unlinked()
        {
            self.require_chain_hash()?;
        }
        let payload_len = payload.len()?;
        self.spec
            .read_limits
            .check(ReadLimitKey::RecordPayloadLen, payload_len)?;
        let logical_len = match payload {
            AppendPayload::Bytes(bytes) => record_logical_len_from_parts(
                self.spec,
                block_id,
                flags,
                uncompressed_len_hint,
                bytes,
            )?,
            // Only in-place records, never compressed or chunked, are
            // appended zeroed or as holes: their logical length is their
            // length.
            AppendPayload::Zeroed { .. } | AppendPayload::Hole { .. } => {
                if flags & RECORD_FLAG_IN_PLACE == 0
                    || flags & (RECORD_FLAG_COMPRESSED | RECORD_FLAG_CHUNKED) != 0
                {
                    return Err(Error::InvalidCanonicalEncoding(
                        "zeroed append of a record that is not in place",
                    ));
                }
                payload_len
            }
        };
        self.spec
            .read_limits
            .check(ReadLimitKey::LogicalPayloadLen, logical_len)?;
        // A file with a log region keeps its log records there: user
        // records, and the tombstones, ops and metadata entries of the
        // history (a delete is a record, not a removal). Storage records are
        // still appended to the file; nothing else is.
        if self.has_log_region() && block_id != MATRIX_TILE_BLOCK_ID {
            return match payload {
                AppendPayload::Bytes(bytes)
                    if block_id < RESERVED_BLOCK_ID_START
                        || (matches!(
                            block_id,
                            TOMBSTONE_BLOCK_ID | OP_BLOCK_ID | METADATA_BLOCK_ID
                        ) && prev_same_key_offset.is_none()) =>
                {
                    self.write_log_region_record(
                        block_id,
                        block_version,
                        flags,
                        uncompressed_len_hint,
                        bytes,
                    )
                }
                _ => Err(log_region_io::log_region_refusal(
                    "a file with a log region holds user records, tombstones, ops and metadata entries only: manifests and markers are not supported",
                )),
            };
        }
        if self.spec.commit_policy.single_barrier() && !self.commit_scope.initialized {
            self.initialize_commit_scope()?;
        }

        let record_count =
            self.index
                .len()
                .checked_add(1)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "record count",
                })?;
        self.spec.read_limits.check(
            ReadLimitKey::Records,
            u64::try_from(record_count).map_err(|_| Error::ResourceArithmeticOverflow {
                resource: "record count",
            })?,
        )?;
        // Shape A, mechanical enforcement. The limit charge and the
        // mirror reservation are a precondition of the write below, and the
        // token they produce is the only thing that can install the entry
        // afterwards. See `mod reserved_index_slot`.
        let spec = self.spec;
        // H1, and the only per-block branch the index append has ever had.
        // Internal records are always resident: the manifest, commit markers,
        // checkpoints and segments are varlit's own bookkeeping and every open
        // path expects to find them.
        let resident = block_id >= RESERVED_BLOCK_ID_START || spec.block_is_resident(block_id);
        let index_slot = self.index.reserve(|| index_bytes_for_count(record_count))?;

        let sequence = self.sequence_state.available()?;
        let snapshot = AppendSnapshot {
            // PERF: the end of file is state this writer already maintains, so
            // asking the kernel for it once per record bought nothing. Every
            // construction of `self.snapshot` seeds it from the PHYSICAL length
            // (`SnapshotFile::new` at create, at `open_locked`, at
            // `open_recover_locked` and at both rebind sites) and every
            // successful append rewrites it from the witness the write itself
            // produced; `rollback_append` truncates back to the same `eof` it
            // started from and leaves `self.snapshot` alone.
            //
            // This is not blind trust. `RecordFile::append_record_at_end` still
            // performs its own `seek(SeekFrom::End(0))` and refuses any offset
            // that is not the one budgeted here, so a value that ever drifted
            // yields the existing typed refusal and a rollback — never a write
            // over live data. Removing that check along with the syscall is the
            // positional-write redesign, and is deliberately not what this is.
            eof: self.linear_len(),
            sequence_state: self.sequence_state,
            index_len: self.index.len(),
            segment_cursor: self.segment_cursor,
            block_id,
            previous_block_tail: self.block_tails.tail(block_id),
            uncommitted_since_commit: self.uncommitted_since_commit,
            appended_since_digest: self.appended_since_digest,
            commit_scope: self.commit_scope,
            last_resident_block_id: self.last_resident_block_id,
        };
        let record_offset = snapshot.eof;
        let payload_offset = record_offset.checked_add(RECORD_HEADER_LEN).ok_or(
            Error::ResourceArithmeticOverflow {
                resource: "file length",
            },
        )?;
        let payload_end =
            payload_offset
                .checked_add(payload_len)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "file length",
                })?;
        let prospective_len = payload_end
            .checked_add(record_footer_len(self.spec))
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "file length",
            })?;
        // The one length check of the append path, before anything is
        // written: see `admit_append_end`.
        admit_append_end(self.spec, block_id, prospective_len)?;
        // the predecessor comes from the maintained tail table, not
        // from a reverse scan of the resident index.
        let prev_same_block_offset = if self.spec.index_policy.block_offset_chain {
            self.block_tails.tail(block_id)
        } else {
            None
        };
        let prev_same_key_offset = if self.spec.index_policy.keyed_offset_chain {
            prev_same_key_offset
        } else {
            None
        };
        let footer = if self.spec.spec_needs_record_footer() {
            Some(encode_record_footer(RecordFooterFields {
                prev_same_block_offset,
                prev_same_key_offset,
                // A record being appended is alive by construction.
                mutable_flags: 0,
            })?)
        } else {
            None
        };
        let header = RecordHeaderFields {
            block_id,
            block_version,
            flags,
            sequence,
            payload_len,
            checksum: 0,
            uncompressed_len_hint,
        };
        let footer_bytes = footer.as_ref().map_or(&[][..], |bytes| &bytes[..]);
        // An in-place record's checksum leaves its payload out.
        let checksum = checksum_record_fields(
            self.spec,
            record_offset,
            header,
            payload.bytes(),
            footer_bytes,
        )?;
        let header_bytes = encode_native_record_header(
            RecordHeaderFields { checksum, ..header },
            record_offset,
            record_footer_len(self.spec),
        )?;
        let footer_offset = if footer.is_some() {
            payload_end
                .checked_add(RECORD_FOOTER_LEN)
                .ok_or(Error::LengthOverflow { value: payload_len })?;
            Some(payload_end)
        } else {
            None
        };
        // The append is the second and last route to record bytes on disk
        // (`mod record_file`). It seeks to the end itself and refuses an
        // offset that is not the one budgeted above, so this path cannot land
        // inside an already-indexed record even if `record_offset` were wrong.
        // What an anchor this record reaches records for an open to resume
        // from: the state before this record, known only to a handle that
        // knows the whole file's record count.
        let writer: &mut VarlitFile = &mut *self;
        let summary = WriterSummary {
            tails: &writer.block_tails,
            records_before: writer.index.whole_file_count(),
            sequence_high_water: sequence.checked_sub(1),
            segment: &writer.segment_cursor,
        };
        let write_result = writer.file.append_record_at_end(
            &index_slot,
            record_offset,
            &header_bytes,
            payload,
            footer.as_ref().map(|bytes| &bytes[..]),
            Some(&summary),
            || {
                #[cfg(test)]
                fail_append_after_header_if_requested()?;
                Ok(())
            },
        );
        let written = match write_result {
            Ok(written) => written,
            Err(error) => return Err(self.rollback_append(snapshot, error)),
        };

        // The budgeted extent and the extent actually written are computed
        // independently — one from the header/payload/footer lengths above, the
        // other from the offset `SEEK_END` returned plus the bytes `write_all`
        // took — so they agreeing is a real check on both.
        debug_assert_eq!(written.end_offset(), prospective_len);
        // The write above is the proof that the file reaches this offset, so
        // the rebind needs no `fstat` of its own — that was the second
        // per-record metadata syscall on this path. `with_written_len` is still
        // fallible and still growth-only, so the rollback arm is unchanged.
        let extended = match self.log.as_ref() {
            Some(log) => log.linear.with_written_len(written),
            None => self.snapshot.with_written_len(written),
        };
        let new_snapshot = match extended {
            Ok(snapshot) => snapshot,
            Err(error) => return Err(self.rollback_append(snapshot, error)),
        };

        let committed =
            !self.spec.commit_policy.is_transaction_marker() || block_id == COMMIT_BLOCK_ID;
        let entry = RecordIndexEntry {
            block_id,
            block_version,
            flags,
            sequence,
            record_offset,
            payload_offset,
            payload_len,
            checksum,
            uncompressed_len_hint,
            footer_offset,
            prev_same_block_offset,
            prev_same_key_offset,
            // Appended, therefore alive.
            mutable_flags: 0,
            committed,
        };
        let info = AppendInfo::from(&entry);
        // In a file with a log region the handle's record list is the
        // region's: a storage record appended to the file extends only the
        // file's own snapshot.
        if let Some(log) = self.log.as_mut() {
            drop(index_slot);
            log.linear = new_snapshot;
            self.block_tails.note_appended(block_id, record_offset);
            self.uncommitted_since_commit = true;
            self.appended_since_digest = true;
            self.publish_sequence(sequence);
            return Ok(info);
        }
        self.index
            .install_verified_boundary(record_offset, prospective_len);
        // A non-resident block's record is written, sequenced, chained and
        // recoverable exactly as any other; it is simply not mirrored in
        // memory, which is what stops resident cost tracking record count.
        //
        // Three things are deliberately *not* skipped with it. Sequences are
        // file-global and gapless, so `publish_sequence` below runs either way.
        // `BlockTails` is what makes the footer chain walkable and is
        // `O(blocks)`, not `O(records)` - it is the only way back to a
        // non-resident record, so it is maintained for every block. And the
        // record's own footer chain went to disk above, not to memory.
        if resident {
            self.last_resident_block_id = Some(block_id);
            self.index.install(index_slot, &entry);
            // Single index append site: keep the segment cursor in lockstep
            // with the resident index. It counts resident entries, so a
            // non-resident record must not advance it.
            let ordinal = self.index.len() - 1;
            self.segment_cursor
                .note_appended(ordinal, block_id, prospective_len);
        } else {
            drop(index_slot);
        }
        self.block_tails.note_appended(block_id, record_offset);
        if self.spec.commit_policy.single_barrier() {
            self.commit_scope.note(&entry);
        }
        // The marker itself clears the flag; a segment record is written after
        // the marker it certifies and must not set it again, or a repeated idle
        // flush would write marker, segment, marker, segment forever.
        self.uncommitted_since_commit = match block_id {
            COMMIT_BLOCK_ID => false,
            // A digest is written after the marker it describes, for the same
            // reason a segment is, so it needs the same exemption. Without it
            // the digest sets the flag, the next idle flush writes a marker
            // because the flag is set, and the file grows forever on a handle
            // nothing is appending to.
            SEGMENT_BLOCK_ID | OPEN_DIGEST_BLOCK_ID => self.uncommitted_since_commit,
            _ => true,
        };
        // Maintained for every record, resident or not — that is the whole
        // point of it. The digest is the one record that clears it: it is
        // written last and describes everything before it, including itself.
        self.appended_since_digest = block_id != OPEN_DIGEST_BLOCK_ID;
        if block_id < 0xFFFF_FF00 {
            self.immediate_state.note_unsynced();
        }
        self.snapshot = new_snapshot;
        // The directory's entries are rebuilt from the file, and the record
        // just installed is past the end of the snapshot this handle held a
        // moment ago — `SnapshotFile` refuses a read beyond its logical length
        // rather than serving it, so without this the entry for the newest
        // record would be unreadable until something else rebound. One `Arc`
        // refcount bump and a `u64` copy: no allocation and no syscall, which
        // is what lets it sit here.
        let snapshot = self.snapshot.clone();
        self.index.rebind(snapshot);
        self.publish_sequence(sequence);
        Ok(info)
    }
    /// The one place the region reaches the disk.
    ///
    /// Writes the payload at its fixed offset and syncs before updating the
    /// cached copy, so a crash mid-write leaves the file and this handle
    /// agreeing about which generation of the region is on disk.
    fn commit_header_slots(
        &mut self,
        extent: MutableHeaderExtent,
        used: usize,
        entries: &[u8],
        sealed: bool,
    ) -> Result<()> {
        self.check()?;
        let payload = encode_header_slots_payload(self.spec, used, entries, sealed)?;
        self.commit_header_slots_payload(extent, &payload)
    }

    fn commit_header_slots_payload(
        &mut self,
        extent: MutableHeaderExtent,
        payload: &[u8],
    ) -> Result<()> {
        self.check()?;
        if payload.len() != extent.payload_len {
            // A region this build did not write: its geometry is not the one
            // encoded here, and overwriting it would corrupt whatever it is.
            return Err(Error::InvalidFormatSpec(
                "header_slots region length disagrees with the declaration",
            ));
        }
        self.file
            .overwrite_header_region(extent.payload_offset, payload)?;
        self.file.sync_data()?;
        self.header_extensions
            [extent.payload_in_extensions..extent.payload_in_extensions + extent.payload_len]
            .copy_from_slice(payload);
        Ok(())
    }
}
