// Appending records: plain, keyed and linked pushes, deletes and keyed
// operations, and the keyed tail map that remembers each key's latest record.
// Included into `file.rs` with `include!`, so it shares that module's scope.

impl VarlitFile {
    /// The format this handle operates under, with its read limits resolved against the standard
    /// defaults.
    pub fn spec(&self) -> FormatSpec {
        self.spec.ordinary_read()
    }

    /// The path this handle was opened or created with.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn snapshot(&self) -> &SnapshotFile {
        &self.snapshot
    }

    /// Whether this handle is read-only or read-write.
    pub fn mode(&self) -> OpenMode {
        self.mode
    }

    /// Appends `block` and returns the record's sequence. See [`Self::push_info`] for
    /// what is refused.
    pub fn push<T: VarlitBlock>(&mut self, block: &T) -> Result<u64> {
        Ok(self.push_info(block)?.sequence)
    }

    /// Appends a block without a keyed predecessor link.
    ///
    /// a keyed block cannot go through this entry point when the
    /// format enables `keyed_offset_chain`. `T: VarlitBlock` exposes no key, so
    /// this path can only write `prev_same_key_offset = None`, which silently
    /// truncates the physical keyed chain as soon as a second record shares a
    /// key. Such calls are rejected with
    /// [`Error::KeyedChainRequiresKeyedApi`]; use the generated keyed writer
    /// method or [`VarlitFile::push_keyed_info`], both of which maintain the
    /// chain. The bounded streaming writer already rejects the
    /// same combination.
    pub fn push_info<T: VarlitBlock>(&mut self, block: &T) -> Result<AppendInfo> {
        if self.spec.index_policy.keyed_offset_chain && T::IS_KEYED {
            return Err(Error::KeyedChainRequiresKeyedApi { block_id: T::ID });
        }
        self.push_with_prev_key_info(block, None)
    }

    /// Appends a keyed block through the generic API, linking it to the
    /// previous record with the same key.
    ///
    /// This is the generic equivalent of the generated `push_<block>` writer
    /// method. The predecessor comes from a per-block-id tail map that is
    /// built once from the resident index on first use for a given block type
    /// (`O(N)` decode of that block's records, exactly what the generated
    /// writer pays at open) and then maintained in O(1) per append. Formats
    /// without `keyed_offset_chain` skip the map entirely.
    ///
    /// Interleaving this with [`VarlitFile::push_with_prev_key_info`] for the
    /// same block id is supported but drops the cached map: a caller-supplied
    /// link carries no key the file can observe, so the next call here rebuilds.
    pub fn push_keyed<T>(&mut self, block: &T) -> Result<u64>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        Ok(self.push_keyed_info(block)?.sequence)
    }

    /// Appends a keyed block through the generic API, linking it to the
    /// previous record with the same key. See [`VarlitFile::push_keyed`].
    pub fn push_keyed_info<T>(&mut self, block: &T) -> Result<AppendInfo>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        // keyed generic entry points evaluate the compile-time
        // keyedness contract post-monomorphization.
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        if !self.spec.index_policy.keyed_offset_chain {
            return self.push_with_prev_key_info_unlinked(block, None);
        }
        let _permit = self.ensure_write()?;
        let key = encode_internal_key_payload::<T>(self.spec, &block.key())?;
        // every fallible part of the tail-cache update happens here,
        // strictly before the append that the update describes. See
        // [`VarlitFile::reserve_keyed_tail_slot`].
        let previous = self.reserve_keyed_tail_slot::<T>(&key)?;
        let info = self.push_with_prev_key_info_unlinked(block, previous)?;
        self.commit_keyed_tail(T::ID, key, info.record_offset);
        Ok(info)
    }

    /// Returns the maintained keyed tails for `T`, building them from the
    /// resident index the first time this block type is used.
    fn keyed_tail_map<T>(&mut self) -> Result<&mut KeyedTailMap>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        if !self.keyed_tails.tails.contains_key(&T::ID) {
            let spec = self.spec;
            crate::collections::ensure_registered_block::<T>(spec)?;
            let mut built = KeyedTailMap::default();
            let mut payload = Vec::new();
            let mut consume = |entry: RecordIndexEntry| -> Result<()> {
                let mut budget = MaterializationBudget::new(spec);
                let key = if entry.block_id == T::ID {
                    if entry.block_version != T::VERSION {
                        return Err(Error::BlockVersionMismatch {
                            block_id: T::ID,
                            expected: T::VERSION,
                            actual: entry.block_version,
                        });
                    }
                    budget.consume(entry.logical_payload_len_snapshot(spec, &self.snapshot)?)?;
                    entry.read_logical_payload_snapshot_into(spec, &self.snapshot, &mut payload)?;
                    let block: T = budget.decode(&payload, T::ENDIAN.unwrap_or(spec.endian))?;
                    Some(block.key())
                } else if entry.block_id == TOMBSTONE_BLOCK_ID {
                    budget.consume(entry.logical_payload_len_snapshot(spec, &self.snapshot)?)?;
                    entry.read_payload_snapshot_into(spec, &self.snapshot, &mut payload)?;
                    decode_internal_key_payload::<T>(spec.endian, &payload, &mut budget)?
                } else {
                    None
                };
                if let Some(key) = key {
                    let key = encode_internal_key_payload::<T>(spec, &key)?;
                    if let Some(offset) = built.get(&key)? {
                        let previous = fault_record_entry(&self.snapshot, spec, offset, true)?;
                        if (previous.sequence, previous.record_offset)
                            > (entry.sequence, entry.record_offset)
                        {
                            return Ok(());
                        }
                    }
                    built.reserve(spec, &key)?;
                    built.insert(key, entry.record_offset);
                }
                Ok(())
            };
            if let Some(kept) = self.index.kept() {
                for ordinal in 0..kept.len() {
                    if !directory_skips(&kept, ordinal, &[T::ID, TOMBSTONE_BLOCK_ID]) {
                        consume(kept.entry_at(ordinal)?)?;
                    }
                }
            } else {
                // Walk chains directly; no temporary directory proportional to
                // the records of a block is required to build the tail index.
                for id in [T::ID, TOMBSTONE_BLOCK_ID] {
                    for entry in self.block_chain(id)? {
                        consume(entry?)?;
                    }
                }
            }
            self.keyed_tails
                .tails
                .try_reserve(1)
                .map_err(|_| Error::AllocationFailed {
                    resource: "keyed tail cache",
                    requested: std::mem::size_of::<KeyedTailMap>() as u64,
                })?;
            self.keyed_tails.tails.insert(T::ID, built);
        }
        Ok(self.keyed_tails.tails.get_mut(&T::ID).unwrap())
    }

    /// Resolves `key`'s current predecessor *and* reserves the tail-cache slot
    /// the append that follows will occupy.
    ///
    /// The generic keyed mutation paths used to append first and only then
    /// grow the resident tail cache. That ordering could return `Err` from a
    /// cache reservation after the record or tombstone was already written,
    /// indexed and published in writer state: the caller read "nothing
    /// happened" while the record existed, and - worse - the stale cached
    /// predecessor survived, so the next generic keyed mutation on the same
    /// writer linked *around* the record that had in fact succeeded, silently
    /// truncating the physical keyed chain.
    ///
    /// Every fallible step - building the map from the resident index,
    /// the allocation arithmetic, and the `try_reserve` - therefore happens
    /// here, before the append. Only the infallible
    /// [`VarlitFile::commit_keyed_tail`] runs afterwards, so a generic keyed
    /// mutation can no longer fail after it has become authoritative.
    ///
    /// A key already present needs no capacity: its slot is overwritten in
    /// place.
    ///
    /// the growth is additionally *charged*, before it is taken,
    /// against [`ReadLimits::max_keyed_tail_bytes`]. `try_reserve` alone only
    /// reports an allocation the allocator refuses; the charge is what makes a
    /// large-but-satisfiable cache refusable by configured policy.
    ///
    /// The charged value is the map's inline storage,
    /// `(len + 1) * size_of::<(Vec<u8>, u64)>()`, plus the key payload bytes
    /// the map owns - here the payloads already resident plus the one about to
    /// be inserted. It is checked per keyed block id, not summed across block
    /// ids, and it excludes `HashMap` control bytes and load-factor slack.
    fn reserve_keyed_tail_slot<T>(&mut self, key: &[u8]) -> Result<Option<u64>>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        let spec = self.spec;
        let tails = self.keyed_tail_map::<T>()?;
        let previous = tails.get(key)?;
        if tails.offsets.contains_key(key) {
            return Ok(previous);
        }
        let requested = tails.charge_for(1, key.len() as u64)?;
        take_injected_keyed_tail_reservation_failure(requested)?;
        tails.reserve(spec, key)?;
        Ok(previous)
    }

    /// Records `key`'s new tail after the append became authoritative
    /// Infallible by construction.
    ///
    /// [`VarlitFile::reserve_keyed_tail_slot`] already reserved the slot, so the
    /// insert cannot allocate. If the reservation is nevertheless not
    /// observable - the map was dropped in between, or capacity is somehow
    /// gone - the cached map for this block id is *discarded* rather than left
    /// holding the superseded predecessor. Dropping it is allocation-free and
    /// always safe: the next generic keyed mutation rebuilds it from the
    /// resident index, which already contains this record. The one outcome
    /// this must never produce is a surviving stale predecessor.
    fn commit_keyed_tail(&mut self, block_id: u32, key: Vec<u8>, record_offset: u64) {
        let reservation_lost = take_injected_keyed_tail_commit_loss();
        match self.keyed_tails.tails.get_mut(&block_id) {
            Some(tails)
                if !reservation_lost
                    && (tails.offsets.contains_key(&key)
                        || tails.offsets.capacity() > tails.offsets.len()) =>
            {
                let payload_len = key.len() as u64;
                if tails.offsets.insert(key, record_offset).is_none() {
                    tails.key_payload_bytes = tails.key_payload_bytes.saturating_add(payload_len);
                }
            }
            _ => self.keyed_tails.invalidate(block_id),
        }
    }

    /// Appends `block` with a caller-supplied link to the previous record of the same key
    /// (`prev_same_key_offset`, a record offset) and returns its [`AppendInfo`]. A `Some` link is
    /// refused with [`Error::KeyedChainNotDeclared`] unless the format declares
    /// `keyed_offset_chain`. Drops the tail map [`Self::push_keyed`] keeps for this block id.
    pub fn push_with_prev_key_info<T: VarlitBlock>(
        &mut self,
        block: &T,
        prev_same_key_offset: Option<u64>,
    ) -> Result<AppendInfo> {
        self.refuse_unstored_predecessor(T::ID, prev_same_key_offset)?;
        // the caller owns this block's keyed chain, so any tail map
        // this file cached for the block id can no longer be trusted - the
        // record's key is not observable here.
        self.keyed_tails.invalidate(T::ID);
        self.push_with_prev_key_info_unlinked(block, prev_same_key_offset)
    }

    fn push_with_prev_key_info_unlinked<T: VarlitBlock>(
        &mut self,
        block: &T,
        prev_same_key_offset: Option<u64>,
    ) -> Result<AppendInfo> {
        self.check_write()?;
        self.commit_if_transaction_full()?;
        // A keyed block placed in keyed storage lives in the heap: a log
        // copy would be a second, stale version no keyed read sees.
        if T::IS_KEYED && self.spec.keyed_block_in_place(T::ID) {
            return Err(Error::KeyedStorageRequiresPut { block_id: T::ID });
        }
        let mandatory = T::IMMEDIATE || block.immediate_if();
        self.ensure_user_block::<T>()?;
        if T::KIND == BlockKind::Matrix {
            return Err(Error::BlockKindMismatch {
                expected: BlockKind::Fixed,
                actual: T::KIND,
            });
        }
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        // Taken out and put back on every path, including the error one: the
        // buffer belongs to the writer, and a failed encode must not cost it.
        // Same shape as `StreamWriter::push_info`.
        let mut buffer = std::mem::take(&mut self.record_buffer);
        // A variable record long enough to be stored in chunks gets its chunk
        // header and table written in front of it, so room for them is kept
        // ahead of every encoded payload and the payload is stored from where
        // it was encoded. The room is zeroed once and kept between pushes.
        let room = if T::KIND == BlockKind::Variable {
            record_chunks::plain_prefix_room(
                self.spec
                    .read_limits
                    .require(ReadLimitKey::LogicalPayloadLen)?
                    .unwrap_or(u64::MAX),
            )
            .unwrap_or(0)
        } else {
            0
        };
        let result = (|| {
            keep_room(&mut buffer, room)?;
            encode_logical_payload_limited_after(self.spec, block, endian, &mut buffer)?;
            self.ensure_write()?.write_user_record(
                T::ID,
                T::VERSION,
                T::KIND,
                &mut buffer,
                room,
                prev_same_key_offset,
            )
        })();
        self.record_buffer = buffer;
        let info = result?;
        self.apply_immediate::<T>(info, crate::ImmediateOperation::Append, mandatory)?;
        Ok(info)
    }

    /// Appends a tombstone for `key`, linking it to the previous record with
    /// the same key.
    ///
    /// this used to write `prev_same_key_offset = None` and truncate
    /// the physical keyed chain. It now resolves and maintains the predecessor
    /// through the same tail map as [`VarlitFile::push_keyed_info`].
    pub fn delete<T>(&mut self, key: &T::Key) -> Result<u64>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        Ok(self.delete_info::<T>(key)?.sequence)
    }

    /// Appends a tombstone for `key` and returns the full [`AppendInfo`].
    ///
    /// This is [`VarlitFile::delete`] with the append description the generated
    /// keyed writers return, and it is the single implementation both routes
    /// use. Its ordering is the one property that matters: every fallible step
    /// (the tail-map build, the key encoding, the slot charge and reservation)
    /// happens strictly before the tombstone is appended, and the only step
    /// after the authoritative mutation is the infallible, allocation-free,
    /// user-code-free `VarlitFile::commit_keyed_tail` (invariant 3).
    pub fn delete_info<T>(&mut self, key: &T::Key) -> Result<AppendInfo>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        if !self.spec.index_policy.keyed_offset_chain {
            return self.delete_with_prev_key_info_unlinked::<T>(key, None);
        }
        let _permit = self.ensure_write()?;
        // The tombstone payload *is* the canonical internal key payload, and
        // it is also the tail map's key. Encoding it once here and handing the
        // same bytes to both consumers keeps the delete path at one key
        // encoding per record; it used to encode twice.
        let key_payload = encode_internal_key_payload::<T>(self.spec, key)?;
        // reserve before the tombstone becomes authoritative; see
        // [`VarlitFile::reserve_keyed_tail_slot`].
        let previous = self.reserve_keyed_tail_slot::<T>(&key_payload)?;
        let info = self.write_tombstone_payload::<T>(&key_payload, previous)?;
        self.commit_keyed_tail(T::ID, key_payload, info.record_offset);
        Ok(info)
    }

    /// Builds the keyed tail map for `T` now rather than on first keyed
    /// mutation.
    ///
    /// Generated keyed writers call this at construction. The cache spills to
    /// a private temporary index when `max_keyed_tail_bytes` is reached; key
    /// cardinality does not refuse the open. Formats without `keyed_offset_chain`
    /// maintain no tail map, so this is a no-op for them.
    ///
    /// Hidden: only generated code calls it, from the generated writer's
    /// `from_inner`.
    #[doc(hidden)]
    pub fn prime_keyed_tails<T>(&mut self) -> Result<()>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        if !self.spec.index_policy.keyed_offset_chain {
            return Ok(());
        }
        self.keyed_tail_map::<T>()?;
        Ok(())
    }

    /// Appends a tombstone for `key` with a caller-supplied link to the previous record of that
    /// key. The link is refused, and the tail map dropped, as in [`Self::push_with_prev_key_info`].
    pub fn delete_with_prev_key_info<T>(
        &mut self,
        key: &T::Key,
        prev_same_key_offset: Option<u64>,
    ) -> Result<AppendInfo>
    where
        T: VarlitKeyedBlock,
    {
        self.refuse_unstored_predecessor(T::ID, prev_same_key_offset)?;
        // the caller owns this block's keyed chain; drop the cached
        // tail map so a later maintained append rebuilds it.
        self.keyed_tails.invalidate(T::ID);
        self.delete_with_prev_key_info_unlinked::<T>(key, prev_same_key_offset)
    }

    /// Refuses a caller-given predecessor the format has no field for: the
    /// record footer stores one only under `keyed_offset_chain`, and a link
    /// the caller believes written but that is dropped would break its chain
    /// silently.
    fn refuse_unstored_predecessor(&self, block_id: u32, previous: Option<u64>) -> Result<()> {
        if previous.is_some() && !self.spec.index_policy.keyed_offset_chain {
            return Err(Error::KeyedChainNotDeclared { block_id });
        }
        Ok(())
    }

    fn delete_with_prev_key_info_unlinked<T>(
        &mut self,
        key: &T::Key,
        prev_same_key_offset: Option<u64>,
    ) -> Result<AppendInfo>
    where
        T: VarlitKeyedBlock,
    {
        // keyed generic entry points evaluate the compile-time
        // keyedness contract post-monomorphization; the registration below
        // stays as the runtime backstop. This terminal site also covers the
        // VarlitFile::delete and VarlitReader/VarlitWriter delete wrappers.
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        if self.spec.keyed_block_in_place(T::ID) {
            return Err(Error::KeyedStorageRequiresPut { block_id: T::ID });
        }
        let _permit = self.ensure_write()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        // The writer's own buffer holds the tombstone, as it holds a record.
        let mut payload = std::mem::take(&mut self.record_buffer);
        let result = encode_internal_key_payload_into::<T>(self.spec, key, &mut payload)
            .and_then(|()| self.write_tombstone_payload::<T>(&payload, prev_same_key_offset));
        self.record_buffer = payload;
        result
    }

    /// Appends a tombstone whose canonical internal key payload is already
    /// encoded.
    ///
    /// Split out of `delete_with_prev_key_info_unlinked` so the maintained
    /// delete path can encode the key exactly once and use the same bytes for
    /// the tail map and for the record.
    fn write_tombstone_payload<T>(
        &mut self,
        payload: &[u8],
        prev_same_key_offset: Option<u64>,
    ) -> Result<AppendInfo>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.check_write()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        self.commit_if_transaction_full()?;
        let info = self.ensure_write()?.write_record_with_prev_key(
            TOMBSTONE_BLOCK_ID,
            1,
            RECORD_FLAG_INTERNAL,
            0,
            payload,
            prev_same_key_offset,
        )?;
        self.apply_immediate::<T>(info, crate::ImmediateOperation::Delete, T::IMMEDIATE)?;
        Ok(info)
    }

    /// Appends the merge operation `op` for `key` as an internal record and returns its sequence.
    /// `T` must be a block of the format. Merging applies it to the key's value with
    /// [`VarlitMerge::apply_op`](crate::VarlitMerge::apply_op).
    pub fn push_op<T>(&mut self, key: &T::Key, op: &T::Op) -> Result<u64>
    where
        T: VarlitMerge,
    {
        let _permit = self.ensure_write()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let payload = encode_internal_op_payload::<T>(self.spec, key, op)?;
        self.commit_if_transaction_full()?;
        self.write_record(OP_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, &payload)
    }

    /// Appends the metadata entry `key` = `value` as an internal record and returns its sequence.
    /// The entry's size is checked against the logical payload limit before it is encoded.
    pub fn write_metadata(&mut self, key: &str, value: &[u8]) -> Result<u64> {
        // Encoded as (String, Vec<u8>): an 8-byte length prefix per part.
        const METADATA_ENVELOPE_LEN: u64 = 16;
        let _permit = self.ensure_write()?;
        // reject an oversized entry with the typed limit error before
        // the caller's key and value are cloned or encoded.
        let entry_len = (key.len() as u64)
            .checked_add(value.len() as u64)
            .and_then(|len| len.checked_add(METADATA_ENVELOPE_LEN))
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "metadata entry length",
            })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::LogicalPayloadLen, entry_len)?;
        let payload = encode_logical_payload_limited(
            self.spec,
            &(key.to_string(), value.to_vec()),
            self.spec.endian,
        )?;
        self.commit_if_transaction_full()?;
        self.write_record(METADATA_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, &payload)
    }

    /// Persist all preceding writes. Does not append a transaction commit marker.
    pub fn immediate(&mut self) -> Result<()> {
        self.sync().map(|_| ())
    }

    /// Install OR-combined conditions for native user appends and deletions.
    pub fn set_immediate_policy(&mut self, policy: crate::ImmediatePolicy) -> Result<()> {
        let _permit = self.ensure_write()?;
        self.immediate_state.policy = policy.validate()?;
        Ok(())
    }

    fn apply_immediate<T: VarlitBlock>(
        &mut self,
        info: AppendInfo,
        operation: crate::ImmediateOperation,
        mandatory: bool,
    ) -> Result<()> {
        let bytes = self.snapshot.len().saturating_sub(info.record_offset);
        self.immediate_state.advance(1, bytes);
        let event = self
            .immediate_state
            .event(T::ID, operation, info, bytes, 0, 0);
        if (mandatory || self.immediate_state.policy.matches(event))
            && let Err(error) = self.immediate()
        {
            // Keyed wrappers have not updated their tail caches yet.
            self.poison.poison();
            return Err(crate::immediate::appended_immediate_error(
                info.sequence,
                error,
            ));
        }
        Ok(())
    }

    /// Makes a pathname created by this handle durable, at most once.
    fn sync_created_pathname_once(&mut self) -> Result<()> {
        if !self.pending_pathname_parent_sync {
            return Ok(());
        }
        match sync_parent_directory_with(
            &self.path,
            self.pending_parent_directory.as_ref(),
            self.spec.device_flush,
        ) {
            Ok(()) => {
                self.pending_pathname_parent_sync = false;
                self.pending_parent_directory = None;
                Ok(())
            }
            Err(error) => Err(crate::fallible::boxed_path_error(
                error,
                &self.path,
                Error::ErrorContextAllocationFailed {
                    context: crate::AllocationFailureContext::ParentSyncPending,
                },
                |path, source| Error::PublishedButParentSyncPending { path, source },
            )),
        }
    }

    /// Reads the writer lock marker of the file at `path` without opening the file. `None` when
    /// there is no marker or it is empty; [`Error::WriterLockMalformed`] when the marker cannot be
    /// read.
    pub fn inspect_writer_lock<P: AsRef<Path>>(path: P) -> Result<Option<WriterLockInfo>> {
        read_writer_lock_info(path.as_ref())
    }

    /// The write-side guard: poison check plus open-mode check, returning the
    /// witness the guarded operations demand. See [`Self::ensure_not_poisoned`].
    fn check_write(&self) -> Result<()> {
        self.check_mutation(WRITER_POISON_CONTEXT)?;
        match self.mode {
            OpenMode::ReadWrite => Ok(()),
            OpenMode::ReadOnly => Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "file was opened read-only",
            ))),
        }
    }

    fn ensure_write(&mut self) -> Result<FileMutationPermit<'_>> {
        self.check_write()?;
        self.writer_permit(WRITER_POISON_CONTEXT)
    }

    /// The one poison check for this writer, and the only source of the
    /// witness its guarded operations demand.
    ///
    /// Shape B, mechanical enforcement. `PoisonFlag` owns the state
    /// and lives in `crate::writer_permit`, so nothing in this ~12000-line file
    /// can read or assign it. Every function that puts bytes into an already
    /// published generation — the append core, and the one in-place record
    /// rewrite — takes the [`MutationPermit`] this returns, by reference, so a
    /// mutating method written later cannot reach the disk without having asked
    /// for one. See `crate::writer_permit` for what that makes impossible.
    fn ensure_not_poisoned(&mut self) -> Result<FileMutationPermit<'_>> {
        self.writer_permit(WRITER_POISON_CONTEXT)
    }

    /// Handles a failed atomic publication for a copy-on-write writer.
    ///
    /// Pre-publication failures leave the target untouched, so the temp file
    /// is deleted and the writer stays usable. An indeterminate outcome
    /// ([`Error::ReplacePublicationIndeterminate`]) means the pathname state
    /// is unknown: the temp file is preserved for out-of-band reconciliation
    /// and the writer is poisoned so a blind retry cannot publish over an
    /// unknown generation.
    fn fail_publication(&mut self, temp_path: &Path, error: Error) -> Error {
        if matches!(error, Error::ReplacePublicationIndeterminate { .. }) {
            self.poison.poison();
        } else {
            let _ = remove_file(temp_path);
        }
        error
    }

    /// Classifies the outcome of a matrix mutation and poisons the writer when
    /// the failure could have left disk and memory disagreeing.
    ///
    /// INVARIANT 3. The narrow [`Error::Io`] predicate is **deliberate**, and
    /// round 10 re-derived it rather than inheriting it. The review's
    /// offered two corrections — prepare the allocation before the disk write,
    /// or poison on every error raised after on-disk mutation begins — and the
    /// first was taken. That choice is what makes this predicate correct: every
    /// disk write in `crate::matrix` is now paired with an *infallible*
    /// in-memory install (`commit_byte_write`, `commit_current_write_bit`, the
    /// page-index mirror resynchronisation), so a matrix mutation is a sequence
    /// of individually atomic sub-steps. A typed refusal raised between two of
    /// them — `LimitExceeded` from a later page charge, `AllocationFailed` from
    /// a later first-touch page, `InvalidMatrixLayout` from later geometry —
    /// leaves the file and memory agreeing on everything the earlier sub-steps
    /// did, so the writer stays usable and the caller can retry. That contract
    /// is asserted by
    /// `matrix_integrity_scaling.rs::a_failed_page_allocation_cannot_leave_a_bit_on_disk`,
    /// which injects exactly such a failure at both first-touch boundaries and
    /// requires the same writer to keep working.
    ///
    /// Poisoning on *any* post-write error was implemented and rejected on that
    /// evidence: it converts those clean refusals into an unusable writer.
    /// `Error::Io` remains the right trigger because a failed write is the one
    /// case where what reached the file is unknown.
    ///
    /// The obligation this leaves on future work is therefore not "widen the
    /// predicate" but "keep the pairing": any new fallible step placed *between*
    /// a matrix disk write and its in-memory twin reopens , and must be
    /// moved ahead of the write instead.
    fn finish_matrix_mutation<T>(&mut self, result: Result<T>) -> Result<T> {
        if matches!(&result, Err(Error::Io(_))) {
            self.poison.poison();
        }
        result
    }

    /// A failed durability operation leaves the writer unfit to continue.
    /// Barrier callbacks precede generation publication and propagate their
    /// original errors. Publication/hook outcomes are classified by the caller.
    fn poison_after_started_matrix_error<T>(&mut self, result: Result<T>) -> Result<T> {
        if result.is_err() {
            self.poison.poison();
        }
        result
    }

    fn ensure_user_block<T: VarlitBlock>(&self) -> Result<()> {
        if T::ID >= RESERVED_BLOCK_ID_START {
            return Err(Error::ReservedBlockId(T::ID));
        }
        Ok(())
    }

    fn publish_sequence(&mut self, sequence: u64) {
        debug_assert_eq!(self.sequence_state, SequenceState::Available(sequence));
        self.sequence_state = SequenceState::after_publishing(sequence);
    }

    #[cfg(test)]
    fn push_info_for_test(&mut self, block_id: u32, payload: &[u8]) -> Result<AppendInfo> {
        self.check_write()?;
        self.ensure_write()?
            .write_record_with_prev_key(block_id, 1, 0, 0, payload, None)
    }

    pub(crate) fn write_record(
        &mut self,
        block_id: u32,
        block_version: u16,
        flags: u16,
        payload: &[u8],
    ) -> Result<u64> {
        self.check_write()?;
        Ok(self
            .ensure_write()?
            .write_record_with_prev_key(block_id, block_version, flags, 0, payload, None)?
            .sequence)
    }
}

/// A failure of a `sync` step that follows the linked marker it wrote.
///
/// With a marker the transaction is committed, so the failure is
/// [`Error::CommittedButDurabilityUnproven`], as from
/// [`VarlitFile::commit_durable`]: a bare `Err` would let the caller re-run
/// work already recorded, since the retried `sync` finds nothing to commit.
/// Without one it is the failure as it is.
#[cold]
fn after_linked_marker(linked_commit: Option<AppendInfo>, source: Error) -> Error {
    match linked_commit {
        Some(info) => crate::fallible::boxed_error(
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
        ),
        None => source,
    }
}

/// The `left` resident records a segment covers, framed from the file.
struct CoveredEntries<'w, 'a> {
    walk: &'w mut RecordMap<'a>,
    left: usize,
}

impl Iterator for CoveredEntries<'_, '_> {
    type Item = Result<RecordIndexEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        // The counter and the file must agree: a walk that ends early means
        // the records the counter saw installed are not where it framed.
        Some(self.walk.frame().and_then(|entry| {
            entry.ok_or(Error::InvalidCanonicalEncoding(
                "a segment covers records the file does not hold",
            ))
        }))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for CoveredEntries<'_, '_> {}

impl VarlitFile {
    /// The newest commit marker, from the per-block tails the handle keeps in
    /// O(1) rather than from a directory it may not hold.
    fn newest_commit_marker(&self) -> Result<Option<RecordIndexEntry>> {
        self.block_tails
            .tail(COMMIT_BLOCK_ID)
            .map(|offset| fault_record_entry(&self.snapshot, self.spec, offset, true))
            .transpose()
    }
}

include!("append/probes.rs");
include!("append/durability.rs");
include!("append/commit.rs");
