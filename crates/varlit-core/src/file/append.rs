// Appending records: plain, keyed and linked pushes, deletes and keyed
// operations, and the keyed tail map that remembers each key's latest record.
// Included into `file.rs` with `include!`, so it shares that module's scope.

impl VarlitFile {
    pub fn spec(&self) -> FormatSpec {
        self.spec.ordinary_read()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn snapshot(&self) -> &SnapshotFile {
        &self.snapshot
    }

    pub fn mode(&self) -> OpenMode {
        self.mode
    }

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
        self.publish_visible_end();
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
            self.publish_visible_end();
            return Ok(info);
        }
        let info = self.write_commit_marker()?;
        self.close_commit_point();
        // A commit without a barrier is visible at once, by contract.
        self.publish_visible_end();
        Ok(info)
    }

    fn commit_durable_marker(&mut self) -> Result<AppendInfo> {
        let _permit = self.ensure_write()?;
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
            self.publish_visible_end();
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
        self.publish_visible_end();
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
        self.file.publish_end(end)?;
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
    /// Under `transaction_marker(on_flush, linked)` a sync with uncommitted
    /// records writes a commit marker before its barrier. A failure after
    /// that marker is reported as [`Error::CommittedButDurabilityUnproven`],
    /// as [`Self::commit_durable`] reports it: the transaction is committed,
    /// and the response is to retry `sync`, not to re-run the transaction.
    pub fn sync(&mut self) -> Result<crate::CommitOutcome> {
        let _permit = self.ensure_not_poisoned()?;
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
        // The barrier above covers every record appended before it.
        if self.mode == OpenMode::ReadWrite && self.spec.commit_policy.linked() {
            match linked_commit {
                Some(info) => self.publish_linked_end(durable_before, info.sequence)?,
                None => self.publish_linked_end_uncounted(durable_before)?,
            }
        }
        self.publish_visible_end();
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
    /// handle it does nothing.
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
