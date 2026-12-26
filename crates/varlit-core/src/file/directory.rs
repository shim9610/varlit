// Reading through the record directory: metadata, schema manifest, block and
// keyed chains, and the payload reads that start from a directory entry.
// Included into `file.rs` with `include!`, so it shares that module's scope.

impl VarlitFile {
    /// The newest value written for `key`, or `None`.
    ///
    /// Visits every metadata record — latest-wins needs the whole walk, so
    /// there is no early break — but only *materializes* the ones it returns.
    /// `split_metadata_payload` compares the stored key against the borrowed
    /// payload, and the decode that allocates a `String` and a `Vec<u8>` runs
    /// only for a record that matches and wins.
    ///
    /// `max_materialized_bytes` bounds one record here, not the sum over the
    /// walk: a lookup keeps at most one value alive, and charging the sum
    /// refused a healthy file whose *total* metadata exceeded the ceiling
    /// (`STANDARD` sets it to 1 GiB) even when the requested entry was the
    /// first record in the file.
    pub fn metadata(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let Some(entry) = self.newest_metadata_entry(key)? else {
            return Ok(None);
        };
        let mut budget = MaterializationBudget::new(self.spec);
        let mut payload = ScratchLoan::new(&self.record_cache);
        self.read_metadata_record(&entry, &mut budget, &mut payload)?;
        // Decoded through the accounted decoder exactly as before, so what a
        // returned value costs the budget is unchanged.
        let (_, value): (String, Vec<u8>) = budget.decode(&payload, self.spec.endian)?;
        Ok(Some(value))
    }

    /// The newest value written for `key`, copied into `out`; `false`, with
    /// `out` empty, when there is none.
    ///
    /// `out` is cleared first and ends exactly the value's length. Walks the
    /// same records as [`Self::metadata`] under the same limits: each record
    /// is charged against `max_materialized_bytes` and the value it yields
    /// is charged as well. A buffer that already has the capacity is reused;
    /// otherwise it grows through a fallible reservation
    /// ([`Error::AllocationFailed`]). On error `out` is valid but
    /// unspecified.
    pub fn metadata_into(&self, key: &str, out: &mut Vec<u8>) -> Result<bool> {
        out.clear();
        let Some(entry) = self.newest_metadata_entry(key)? else {
            return Ok(false);
        };
        self.metadata_value_into(&entry, out)?;
        Ok(true)
    }

    /// Appends the value of metadata record `entry` to `out`, charging the
    /// record and the value against `max_materialized_bytes`. `out` grows
    /// only past its capacity, and growth fails with `AllocationFailed`.
    pub(super) fn metadata_value_into(
        &self,
        entry: &RecordIndexEntry,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let mut budget = MaterializationBudget::new(self.spec);
        let mut payload = ScratchLoan::new(&self.record_cache);
        self.read_metadata_record(entry, &mut budget, &mut payload)?;
        let (_, value) = split_metadata_payload(&payload, self.spec.endian)?;
        budget.consume(value.len() as u64)?;
        out.try_reserve(value.len())
            .map_err(|_| Error::AllocationFailed {
                resource: "metadata value",
                requested: value.len() as u64,
            })?;
        out.extend_from_slice(value);
        Ok(())
    }

    /// Reads metadata record `entry` into `payload`, charging its logical
    /// length to a fresh `budget`.
    fn read_metadata_record(
        &self,
        entry: &RecordIndexEntry,
        budget: &mut MaterializationBudget,
        payload: &mut Vec<u8>,
    ) -> Result<()> {
        budget.reset();
        let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
        budget.consume(logical_len)?;
        entry.read_payload_snapshot_into(self.spec, &self.snapshot, payload)
    }

    /// The newest metadata record that carries `key`, or `None`. Every
    /// record walked is charged against `max_materialized_bytes` on its own;
    /// the caller reads the one returned again.
    fn newest_metadata_entry(&self, key: &str) -> Result<Option<RecordIndexEntry>> {
        // Without a kept list, a format that chains its blocks reaches its
        // metadata records newest-first through the chain: the first one that
        // carries `key` is the answer, and nothing else in the file is read.
        if !self.index.is_retained()
            && self.index.whole_file_count().is_some()
            && self.spec.index_policy.block_offset_chain
        {
            let mut budget = MaterializationBudget::new(self.spec);
            let mut payload = ScratchLoan::new(&self.record_cache);
            for entry in self.block_chain(METADATA_BLOCK_ID)? {
                let entry = entry?;
                budget.reset();
                let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
                budget.consume(logical_len)?;
                entry.read_payload_snapshot_into(self.spec, &self.snapshot, &mut payload)?;
                let (stored_key, _) = split_metadata_payload(&payload, self.spec.endian)?;
                if stored_key == key {
                    return Ok(Some(entry));
                }
            }
            return Ok(None);
        }
        self.metadata_in(&self.resident_directory("metadata")?, key)
    }

    fn metadata_in<D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        key: &str,
    ) -> Result<Option<RecordIndexEntry>> {
        let mut found: Option<(MergeOrder, RecordIndexEntry)> = None;
        let mut budget = MaterializationBudget::new(self.spec);
        // One payload buffer for the whole walk. It used to be one per record,
        // and the walk is over every record in the file.
        let mut payload = ScratchLoan::new(&self.record_cache);
        for record_ordinal in 0..dir.record_count() {
            if directory_skips(dir, record_ordinal, &[METADATA_BLOCK_ID]) {
                continue;
            }
            let entry = dir.record_at(record_ordinal)?;
            if entry.block_id != METADATA_BLOCK_ID {
                continue;
            }
            budget.reset();
            let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
            budget.consume(logical_len)?;
            entry.read_payload_snapshot_into(self.spec, &self.snapshot, &mut payload)?;
            let (stored_key, _) = split_metadata_payload(&payload, self.spec.endian)?;
            if stored_key != key {
                continue;
            }
            let order = MergeOrder::for_record(0, entry.sequence, record_ordinal);
            if found
                .as_ref()
                .is_none_or(|(old_order, _)| order >= *old_order)
            {
                found = Some((order, entry));
            }
        }
        Ok(found.map(|(_, entry)| entry))
    }

    /// **This allocates.** [`all_metadata_into`](Self::all_metadata_into) takes
    /// the caller's buffer instead.
    pub fn all_metadata(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let mut values = Vec::new();
        self.all_metadata_into(&mut values)?;
        Ok(values)
    }

    /// Fills the caller's buffer with every metadata pair.
    ///
    /// `out` is cleared and then extended. Sufficient outer capacity can be
    /// reused; metadata names and values still allocate separately, and a
    /// larger result may grow the buffer.
    pub fn all_metadata_into(&self, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
        self.all_metadata_into_in(&self.resident_directory("all_metadata")?, out)
    }

    fn all_metadata_into_in<D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        out: &mut Vec<(String, Vec<u8>)>,
    ) -> Result<()> {
        out.clear();
        let mut budget = MaterializationBudget::new(self.spec);
        let mut payload = ScratchLoan::new(&self.record_cache);
        for position in 0..dir.record_count() {
            if directory_skips(dir, position, &[METADATA_BLOCK_ID]) {
                continue;
            }
            let entry = dir.record_at(position)?;
            if entry.block_id != METADATA_BLOCK_ID {
                continue;
            }
            let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
            budget.consume(logical_len)?;
            entry.read_payload_snapshot_into(self.spec, &self.snapshot, &mut payload)?;
            // The pair's own slot is held as well as its decoded bytes.
            budget.consume(std::mem::size_of::<(String, Vec<u8>)>() as u64)?;
            out.try_reserve(1).map_err(|_| Error::AllocationFailed {
                resource: "metadata entries",
                requested: logical_len,
            })?;
            out.push(budget.decode(&payload, self.spec.endian)?);
        }
        Ok(())
    }

    /// The newest schema manifest stored in the file, decoded, or `None` when the file holds none.
    pub fn schema_manifest(&self) -> Result<Option<SchemaManifest>> {
        // The newest manifest is the newest record of its block, which the
        // handle already knows the offset of: one record read, not a walk.
        // Only where the tails are known complete — a handle that created the
        // file or opened it by scan — rather than taken from a summary that
        // may not carry internal blocks.
        if !self.index.is_retained() && self.index.whole_file_count().is_some() {
            let Some(offset) = self.block_tails.tail(MANIFEST_BLOCK_ID) else {
                return Ok(None);
            };
            let entry = fault_record_entry(&self.snapshot, self.spec, offset, true)?;
            if entry.block_id != MANIFEST_BLOCK_ID {
                return Err(Error::InvalidCanonicalEncoding(
                    "manifest tail names another block",
                ));
            }
            let mut budget = MaterializationBudget::new(self.spec);
            let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
            budget.consume(logical_len)?;
            let payload = entry.read_payload_snapshot(self.spec, &self.snapshot)?;
            return Ok(Some(decode_schema_manifest(&payload, &mut budget)?));
        }
        self.schema_manifest_in(&self.resident_directory("schema_manifest")?)
    }

    fn schema_manifest_in<D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
    ) -> Result<Option<SchemaManifest>> {
        let mut newest: Option<(MergeOrder, RecordIndexEntry)> = None;
        for record_ordinal in 0..dir.record_count() {
            if directory_skips(dir, record_ordinal, &[MANIFEST_BLOCK_ID]) {
                continue;
            }
            let entry = dir.record_at(record_ordinal)?;
            if entry.block_id != MANIFEST_BLOCK_ID {
                continue;
            }
            let order = MergeOrder::for_record(0, entry.sequence, record_ordinal);
            // `>=`, not `>`: this replaced a `max_by_key`, which returns the
            // *last* of several equal maxima.
            if newest.as_ref().is_none_or(|(best, _)| order >= *best) {
                newest = Some((order, entry));
            }
        }
        let Some((_, entry)) = newest else {
            return Ok(None);
        };
        let mut budget = MaterializationBudget::new(self.spec);
        let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
        budget.consume(logical_len)?;
        let payload = entry.read_payload_snapshot(self.spec, &self.snapshot)?;
        Ok(Some(decode_schema_manifest(&payload, &mut budget)?))
    }

    /// The record offset of the newest record of `block_id`, or `None` if the
    /// file holds none.
    ///
    /// H2. The entry point of the block offset chain, and the only way to reach
    /// a non-resident block: from here each record's footer names its
    /// predecessor. `&self`, answered from the maintained tail table without
    /// touching the resident index.
    pub fn block_tail_offset(&self, block_id: u32) -> Option<u64> {
        self.block_tails.tail(block_id)
    }

    /// Walks a block's records newest-first through the footer chain.
    ///
    /// H2, and the only way to read a non-resident block. Takes `&self`, reads
    /// positionally through the open snapshot, and materialises one entry at a
    /// time — the resident index is never consulted and never grown, so this
    /// costs the working set rather than the record count.
    ///
    /// Refuses without `block_offset_chain`: without it the footer carries no
    /// predecessor, and a walk would silently stop after one record rather than
    /// report that it cannot answer.
    pub fn block_chain(&self, block_id: u32) -> Result<BlockChain<'_>> {
        if !self.spec.index_policy.block_offset_chain {
            return Err(Error::InvalidFormatSpec(
                "block_chain requires block_offset_chain",
            ));
        }
        Ok(BlockChain {
            spec: self.spec,
            snapshot: &self.snapshot,
            block_id,
            next: self.block_tails.tail(block_id),
            visited: 0,
            floor: self.record_log_start()?,
        })
    }

    /// Walks one key's records, newest first, from `from`.
    ///
    /// Seed it with that key's newest offset --
    /// [`key_tail_offsets`](Self::key_tail_offsets) is where those come from --
    /// and the iterator follows
    /// [`prev_same_key_offset`](RecordIndexEntry::prev_same_key_offset) back
    /// through every earlier generation of the key. Turn an entry into a value
    /// with [`read_block_at`](Self::read_block_at) or
    /// [`decode_block_into`](Self::decode_block_into).
    ///
    /// **It crosses block ids, and that is deliberate** -- the one way it
    /// differs from [`Self::block_chain`], which refuses a step that leaves its
    /// block. A delete writes its tombstone under [`TOMBSTONE_BLOCK_ID`], and
    /// that tombstone carries a live predecessor and becomes the key's tail, so
    /// a walk that refused it would stop at the first deleted generation and
    /// look like an answer. Filter on `entry.block_id()` yourself; the walk will
    /// not filter for you.
    ///
    /// **Merge ops are not on this chain.** [`Self::push_op`] appends under
    /// [`OP_BLOCK_ID`] with `prev_same_key_offset` set to `None` and does not
    /// move the key's tail, so this walk never surfaces one. A history
    /// reconstructed from it alone omits every op-applied mutation; a caller
    /// using [`VarlitMerge`] has to fold the ops in by another route.
    /// Measured by `an_op_record_is_not_on_the_chain` in
    /// `crates/varlit/tests/keyed_chain_walk.rs`.
    ///
    /// Lazy and `&self`, exactly like `block_chain`: one offset is held, so a
    /// key with more generations than memory is still walkable. Each step is
    /// charged against `max_records`, and the chain must strictly decrease, so a
    /// crafted or damaged file cannot make the walk loop.
    ///
    /// Refuses without `keyed_offset_chain`: without it the writer records no
    /// predecessor at all
    /// ([`prev_same_key_offset`](RecordIndexEntry::prev_same_key_offset) is
    /// `None` on every record), so a walk would stop after one record rather
    /// than report that it cannot answer. Same refusal, for the same reason,
    /// that `block_chain` carries.
    pub fn keyed_chain(&self, from: u64) -> Result<KeyedChain<'_>> {
        if !self.spec.index_policy.keyed_offset_chain {
            return Err(Error::InvalidFormatSpec(
                "keyed_chain requires keyed_offset_chain",
            ));
        }
        Ok(KeyedChain {
            spec: self.spec,
            snapshot: &self.snapshot,
            next: Some(from),
            visited: 0,
            floor: self.record_log_start()?,
        })
    }

    /// Decodes the record at `record_offset` as `T`.
    ///
    /// The companion to [`Self::block_chain`]: the walk yields offsets and
    /// entries, this turns one into a value. Positional and `&self`, so a
    /// non-resident block is read without anything entering the resident index.
    ///
    /// `out` receives the value, reusing what it owns; `scratch` receives the
    /// record's bytes. On error `out` is valid but unspecified.
    pub fn read_block_at<T: VarlitBlock>(
        &self,
        record_offset: u64,
        scratch: &mut Vec<u8>,
        out: &mut T,
    ) -> Result<()> {
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let entry = read_record_entry_positional(self.spec, &self.snapshot, record_offset)?;
        if entry.block_id != T::ID {
            return Err(Error::UnregisteredBlock(entry.block_id));
        }
        if entry.block_version != T::VERSION {
            return Err(Error::BlockVersionMismatch {
                block_id: T::ID,
                expected: T::VERSION,
                actual: entry.block_version,
            });
        }
        let mut budget = MaterializationBudget::new(self.spec);
        decode_record_into(
            self.spec,
            &self.snapshot,
            &entry,
            scratch,
            &mut budget,
            &self.record_cache,
            out,
        )
    }

    /// Frames the record at `record_offset` into its index entry.
    ///
    /// The other half of [`Self::read_block_at`]. That one turns an offset into
    /// a *value* and discards the entry it framed to get there; this returns the
    /// entry, which is what a caller following a chain of their own needs -- the
    /// entry is where the next offset lives
    /// ([`prev_same_key_offset`](RecordIndexEntry::prev_same_key_offset),
    /// [`prev_same_block_offset`](RecordIndexEntry::prev_same_block_offset)).
    /// Without it a hand-written walk reads the value at hop one and has nowhere
    /// to go for hop two.
    ///
    /// It publishes no information [`Self::block_chain`] does not already hand
    /// out; it hands out the same entries by a route the caller steers.
    ///
    /// Positional and `&self`: two fixed-size reads through the snapshot, no
    /// allocation, and nothing enters the resident index -- so a walk over a
    /// file larger than memory costs the hops and not the file.
    ///
    /// **The offset is not trusted.** It is the caller's, so it may name
    /// anything; an extent outside this handle's snapshot is refused, and bytes
    /// that do not frame a record are refused. What it cannot do is reach
    /// outside this file, so the worst a wrong offset buys is an error or some
    /// other record of the same file. Identical in that respect to
    /// [`Self::read_payload_into`], which takes a whole caller-supplied entry.
    pub fn record_entry_at(&self, record_offset: u64) -> Result<RecordIndexEntry> {
        read_record_entry_positional(self.spec, &self.snapshot, record_offset)
    }

    /// Reads the stored bytes of a record the caller already holds an entry
    /// for, into a buffer the caller already owns.
    ///
    /// This is the half of "the host manages the memory" that the `_into`
    /// family alone does not give you. [`index_entries_into`](Self::index_entries_into)
    /// hands a host the index; this reads through it, bound to the object this
    /// handle opened rather than whatever the path names now. So the two
    /// halves of the pattern are: take the index into your buffer once, then
    /// read through it into your buffer as often as you like, both bound to
    /// this open handle.
    ///
    /// `out` ends exactly the record's stored length. Optional frame/CRC checks
    /// follow [`crate::ReadValidation`], identically to internal payload reads.
    /// `TRUSTED` accepts the supplied metadata while retaining extent and
    /// allocation limits.
    ///
    /// The caller supplies the entry. Snapshot extent checks remain mandatory;
    /// checksum mismatches are refused when the read policy verifies data CRCs.
    /// `TRUSTED` skips optional frame and data CRC checks. An entry cannot
    /// reach outside this file — every offset is validated against this
    /// handle's snapshot bounds — so the worst a wrong entry buys is an error
    /// or some other record of the same file.
    pub fn read_payload_into(&self, entry: &RecordIndexEntry, out: &mut Vec<u8>) -> Result<()> {
        entry.read_payload_snapshot_into(self.spec, &self.snapshot, out)
    }

    /// The same, decompressed if the record is compressed.
    ///
    /// For an uncompressed record this is a read straight into `out` with no
    /// copy. For a compressed one the decompressor produces its own buffer and
    /// `out` is replaced — said here because it is the one case where handing
    /// in a buffer does not save the allocation.
    pub fn read_logical_payload_into(
        &self,
        entry: &RecordIndexEntry,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        entry.read_logical_payload_cached(self.spec, &self.snapshot, out, &self.record_cache)
    }

    /// Decodes a record the caller already holds an entry for, reading its
    /// bytes through the caller's buffer.
    ///
    /// The value is decoded into `out`, reusing the vectors and strings it
    /// already owns; `scratch` keeps the last record's bytes. With both
    /// buffers reused, a steady walk of same-shaped uncompressed records
    /// allocates nothing; decompression may still allocate. On error `out` is
    /// valid but unspecified.
    ///
    /// Refuses an entry whose block id or version is not `T`'s, exactly as
    /// [`read_block_at`](Self::read_block_at) does. Unlike `read_block_at` it
    /// does not re-read the record header to find that out — the caller's entry
    /// already says it, which is the point of having kept the entry.
    pub fn decode_block_into<T: VarlitBlock>(
        &self,
        entry: &RecordIndexEntry,
        scratch: &mut Vec<u8>,
        out: &mut T,
    ) -> Result<()> {
        self.check_block_entry::<T>(entry)?;
        let mut budget = MaterializationBudget::new(self.spec);
        decode_record_into(
            self.spec,
            &self.snapshot,
            entry,
            scratch,
            &mut budget,
            &self.record_cache,
            out,
        )
    }

    /// [`Self::decode_block_into`] as a fresh value, for crate checks that
    /// discard it.
    pub(crate) fn decode_block_owned<T: VarlitBlock>(
        &self,
        entry: &RecordIndexEntry,
        scratch: &mut Vec<u8>,
    ) -> Result<T> {
        let mut budget = MaterializationBudget::new(self.spec);
        self.read_block_payload::<T>(entry, scratch, &mut budget)?;
        budget.decode(scratch, T::ENDIAN.unwrap_or(self.spec.endian))
    }

    /// The entry is a record of block `T`, at `T`'s version.
    fn check_block_entry<T: VarlitBlock>(&self, entry: &RecordIndexEntry) -> Result<()> {
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        if entry.block_id != T::ID {
            return Err(Error::UnregisteredBlock(entry.block_id));
        }
        if entry.block_version != T::VERSION {
            return Err(Error::BlockVersionMismatch {
                block_id: T::ID,
                expected: T::VERSION,
                actual: entry.block_version,
            });
        }
        Ok(())
    }

    fn read_block_payload<T: VarlitBlock>(
        &self,
        entry: &RecordIndexEntry,
        scratch: &mut Vec<u8>,
        budget: &mut MaterializationBudget,
    ) -> Result<()> {
        self.check_block_entry::<T>(entry)?;
        let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
        budget.consume(logical_len)?;
        entry.read_logical_payload_snapshot_into(self.spec, &self.snapshot, scratch)?;
        Ok(())
    }

    /// This handle's own record directory, or the typed refusal that says who
    /// has it instead.
    ///
    /// Every position-based read goes through here rather than touching
    /// `self.index`, so a handle opened without a directory refuses by name
    /// instead of answering as though the file were empty.
    pub(super) fn resident_directory(&self, _operation: &'static str) -> Result<RecordList<'_>> {
        match self.index.kept() {
            Some(kept) => Ok(RecordList::Kept(kept)),
            None => Ok(RecordList::Walked(WalkedRecords::new(self)?)),
        }
    }

    /// The directory a read of `block_id`'s records alone goes through:
    /// the own log region of the block when the file keeps one for it (a
    /// walk of that region, which reads no other block's records), and
    /// [`Self::resident_directory`] otherwise.
    pub(super) fn block_directory(
        &self,
        block_id: u32,
        operation: &'static str,
    ) -> Result<RecordList<'_>> {
        if self.index.kept().is_none()
            && let Some(walk) = WalkedRecords::of_own_block(self, block_id)?
        {
            return Ok(RecordList::Walked(walk));
        }
        self.resident_directory(operation)
    }

    /// Reads that resolve positions through a directory **the caller supplies**.
    ///
    /// Every method on the returned view is the same read the handle offers,
    /// answered against `directory` instead of against the handle's own. The
    /// directory is anything implementing [`RecordDirectory`] — in practice the
    /// `Vec<RecordIndexEntry>` that [`index_entries_into`](Self::index_entries_into)
    /// or [`open_readonly_with_scratch`](Self::open_readonly_with_scratch)
    /// filled.
    ///
    /// ```ignore
    /// let mut index = Vec::new();
    /// let file = VarlitFile::open_readonly_with_scratch(spec, path, &mut index)?;
    /// // `index` is the file's record index; the handle has its own copy too.
    /// let blocks = file.with_directory(&index).blocks::<Point>()?;
    /// ```
    ///
    /// **Why this exists.** The handle keeps a 16-byte directory slot per
    /// record, and that is the last thing about a read that still scales with
    /// the file. A handle that stopped keeping it must not lose `blocks`,
    /// `scan` and the rest — it must ask whoever has the directory for it.
    /// This is that ask, and it is available whether or not the handle also
    /// has one, so the two can be compared on the same file.
    pub fn with_directory<'a, D: RecordDirectory + ?Sized>(
        &'a self,
        directory: &'a D,
    ) -> Result<DirectoryRead<'a, D>> {
        self.check_directory_describes_this_file(directory)?;
        Ok(DirectoryRead {
            file: self,
            directory,
        })
    }

    /// Refuses a directory whose entries are not where it says they are.
    ///
    /// A supplied directory is trusted offsets, and trusting an offset is
    /// correct — it is what makes handing over the scan buffer cheaper than
    /// keeping a resident index. What was never bounded is *which file* the
    /// offsets are trusted against. `reopen_readonly` made the unbounded
    /// version reachable in an ordinary sequence rather than by a mistake:
    /// build a directory, let a `replace_*` republish the pathname, reopen, and
    /// read through the directory you already had. Measured on an
    /// `integrity: none` format, eight records read back as zeros.
    ///
    /// # Why it is derived rather than declared
    ///
    /// The obvious fix — a provenance tag on the directory — cannot be applied
    /// to the directory that matters most. `Vec<RecordIndexEntry>` *is* the
    /// scan buffer, it is a foreign type, and no field can be added to it. So
    /// the check asks the file instead: re-frame what the directory claims and
    /// require the record to still be there. Same shape as the header-tail
    /// slot, which re-frames every offset it adopts rather than believing the
    /// table.
    ///
    /// # What it costs, and what it therefore does not check
    ///
    /// Two record headers, at `with_directory` rather than per read, so a walk
    /// of 600,000 records pays it once. Checking every entry would be a second
    /// full pass and would cost exactly what the supplied directory exists to
    /// avoid. The two checked are the first and the last, which is what catches
    /// the case this exists for: a republish moves every record by a uniform
    /// delta, so an entry at either end lands on a different record — a
    /// different sequence above all, since sequences are file-global and a
    /// rewrite preserves them per record rather than per offset.
    ///
    /// Be exact about the residual: this is a **disagreement detector, not an
    /// authenticator**. A directory that is wrong only in the middle passes, and
    /// a caller who fabricates entries that happen to frame correctly is not
    /// stopped. It converts the common accident into a typed refusal; it does
    /// not make a supplied directory a trusted input.
    ///
    /// An empty directory describes nothing and is accepted: there is no claim
    /// to disagree with, and refusing it would break the legitimate "I want no
    /// records" call.
    fn check_directory_describes_this_file<D: RecordDirectory + ?Sized>(
        &self,
        directory: &D,
    ) -> Result<()> {
        let count = directory.record_count();
        let Some(last) = count.checked_sub(1) else {
            return Ok(());
        };
        let limit = self.snapshot.len();
        for position in if last == 0 { vec![0] } else { vec![0, last] } {
            let stated = directory.record_at(position)?;
            let mismatch = || Error::DirectoryDoesNotDescribeThisFile {
                position,
                offset: stated.record_offset,
            };
            // Outside the snapshot is the same disagreement seen from the other
            // end, and it has to be answered before the read rather than by it:
            // a positional read past the logical length is already refused, but
            // as `UnexpectedEof`, which says nothing about the directory.
            if stated.checked_physical_end().map_err(|_| mismatch())? > limit {
                return Err(mismatch());
            }
            // The header only. Building a whole entry through
            // `fault_record_entry` would also read the footer and would charge
            // the record-entry fault counter, which several tests measure as a
            // cost model — this probe is not a fault, it is a check.
            let mut header_bytes = [0; crate::width::small(RECORD_HEADER_LEN)];
            self.snapshot
                .read_exact_at(stated.record_offset, &mut header_bytes)?;
            let actual =
                read_native_record_header(&mut header_bytes.as_slice(), stated.record_offset)?
                    .fields;
            // `sequence` is the discriminator that carries this: it is
            // file-global and strictly increasing, and a republish preserves it
            // per *record*, so a record that moved leaves a different one at
            // the offset it vacated.
            if !record_header_describes(&actual, &stated) {
                return Err(mismatch());
            }
        }
        Ok(())
    }

    /// A [`RecordMap`] over the caller's buffer: an index built one record at a
    /// time, only as far as the caller asks.
    ///
    /// **Reads nothing.** The walk starts on the first
    /// [`advance`](RecordMap::advance), [`find`](RecordMap::find) or
    /// [`fill_to`](RecordMap::fill_to), so a map that is never asked a question
    /// costs one `Vec::clear`.
    ///
    /// This is the third answer to "who holds the index", next to the handle's
    /// own 16-byte directory and the caller's full
    /// [`index_entries_into`](Self::index_entries_into) buffer: **nobody holds
    /// all of it, because nobody read all of it.** The map borrows the buffer
    /// rather than the handle, so reads through the handle
    /// (`read_payload_into`, `decode_block_into`) stay available while the map
    /// is alive.
    ///
    /// Available on a handle opened without a directory
    /// ([`open_readonly_without_directory`](Self::open_readonly_without_directory)),
    /// which is the pairing it exists for: the handle keeps nothing, and the
    /// caller builds exactly the part of the index its question needed.
    pub fn record_map<'a>(&self, buffer: &'a mut Vec<RecordIndexEntry>) -> Result<RecordMap<'a>> {
        RecordMap::new(self, buffer)
    }

    /// A [`record_map`](Self::record_map) whose walk starts at `offset`
    /// instead of the start of the append log.
    ///
    /// This is how a forward reader continues after
    /// [`follow`](Self::follow): keep the previous map's
    /// [`resume_offset`](RecordMap::resume_offset), follow, and open a map
    /// from it. Only the records appended since are framed, the buffer holds
    /// only what this walk adds, and nothing before `offset` is read — so a
    /// reader that keeps up costs the new records, and one that starts from
    /// the beginning costs `fill_to`/`release` batches, whatever the file
    /// length.
    ///
    /// `offset` must be a record boundary of this file: the start of the
    /// append log, or a `resume_offset` taken from a map of the same file. A
    /// value outside `[start, end]` of this handle's snapshot is refused; one
    /// inside that is not a boundary fails when the walk frames it (its header
    /// does not frame as a record), the same refusal a damaged record gets.
    pub fn record_map_from<'a>(
        &self,
        buffer: &'a mut Vec<RecordIndexEntry>,
        offset: u64,
    ) -> Result<RecordMap<'a>> {
        RecordMap::new_from(self, buffer, offset)
    }

    /// Where this file's anchors are, if it has any. See
    /// [`crate::AnchorPolicy`].
    pub fn anchor_layout(&self) -> Option<crate::AnchorLayout> {
        self.file.anchor_layout()
    }

    /// Anchor `k` (`k >= 1`), when this handle's snapshot reaches it and it is
    /// intact: one read at an offset computed from `k`, no index.
    ///
    /// Its [`record_start`](crate::Anchor::record_start) is a record boundary
    /// a [`record_map_from`](Self::record_map_from) walk can start at.
    ///
    /// `None` in a file with a log region: its anchors mark storage records,
    /// and no walk of the region's records starts at one.
    pub fn anchor(&self, k: u64) -> Result<Option<crate::Anchor>> {
        if self.has_log_region() {
            return Ok(None);
        }
        let Some(layout) = self.file.anchor_layout() else {
            return Ok(None);
        };
        match layout.anchor_logical(k) {
            Some(at) if at < self.snapshot.len() => self.snapshot.anchor(k),
            _ => Ok(None),
        }
    }

    /// A record boundary from which a forward walk reaches the first record
    /// whose sequence is at least `sequence`, found by binary search over the
    /// anchors: `O(log(file / spacing))` reads, no index and no scan. Without
    /// anchors, or before the first one, it is the start of the append log.
    ///
    /// Sequences rise along the log, so the record an anchor names bounds
    /// every record before it.
    pub fn seek_sequence(&self, sequence: u64) -> Result<u64> {
        // Anchors describe the file's records; a log region has no sequence
        // marks to search.
        self.refuse_with_log_region("seek_sequence is not supported on a file with a log region")?;
        let start = append_log_start_for_file(self)?;
        let Some(layout) = self.file.anchor_layout() else {
            return Ok(start);
        };
        // The last anchor whose spanning record does not follow `sequence`.
        let (mut low, mut high) = (0u64, layout.anchors_before(self.snapshot.len()));
        let mut best = start;
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            let anchor = self
                .snapshot
                .anchor(mid)?
                .ok_or(Error::InvalidCanonicalEncoding(
                    "an anchor inside the snapshot is damaged",
                ))?;
            if anchor.sequence <= sequence {
                best = anchor.record_start;
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        Ok(best)
    }
}

include!("directory/blocks.rs");
include!("directory/scan.rs");
