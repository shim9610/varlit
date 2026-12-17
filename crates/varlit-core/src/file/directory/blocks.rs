// Reading blocks through the directory: typed blocks, entries, migrations and
// keyed blocks.

// Included by `directory.rs`, whose module it shares.

impl VarlitFile {
    /// Decodes the first records of block `T` into `out`, in file order, and
    /// says where to continue.
    ///
    /// Both buffers are the caller's: `out`'s length is the page size and its
    /// elements are decoded into in place (keeping what they own), and
    /// `payload` is the one read buffer the whole page shares. Nothing is
    /// allocated per record beyond what decoding into an element needs, and
    /// nothing outlives the call. [`blocks_from`](Self::blocks_from) continues
    /// from [`Page::next`]. Every handle answers it, including one that keeps
    /// no directory.
    ///
    /// Each record's materialization is charged on its own, as `get` always
    /// charged it. A record of `T` written under another block version is
    /// refused rather than skipped.
    pub fn blocks<T: VarlitBlock>(&self, payload: &mut Vec<u8>, out: &mut [T]) -> Result<Page> {
        self.blocks_page(None, payload, out)
    }

    /// The page of block `T` that starts at `from`; see
    /// [`blocks`](Self::blocks).
    pub fn blocks_from<T: VarlitBlock>(
        &self,
        from: PageCursor,
        payload: &mut Vec<u8>,
        out: &mut [T],
    ) -> Result<Page> {
        self.blocks_page(Some(from), payload, out)
    }

    fn blocks_page<T: VarlitBlock>(
        &self,
        from: Option<PageCursor>,
        payload: &mut Vec<u8>,
        out: &mut [T],
    ) -> Result<Page> {
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        // A non-resident block is not framed by the walk, and an empty page
        // would say "nothing was written" rather than "not through this door".
        crate::collections::ensure_resident_block::<T>(self.spec)?;
        self.fill_page(from, Some(T::ID), out.len(), |filled, entry, whole| {
            if entry.block_id != T::ID {
                return Ok(false);
            }
            if entry.block_version != T::VERSION {
                return Err(Error::BlockVersionMismatch {
                    block_id: T::ID,
                    expected: T::VERSION,
                    actual: entry.block_version,
                });
            }
            self.decode_page_entry(entry, whole, payload, &mut out[filled])?;
            Ok(true)
        })
    }

    /// Decodes one record a page walk framed into `out`: from the walk's
    /// window when it holds the whole record (`whole`), else through
    /// `payload`.
    #[inline]
    fn decode_page_entry<T: VarlitBlock>(
        &self,
        entry: &RecordIndexEntry,
        whole: Option<&[u8]>,
        payload: &mut Vec<u8>,
        out: &mut T,
    ) -> Result<()> {
        // A budget per record, owned by this call: each block is charged
        // on its own, and the budget never leaves the call as a loan.
        let mut budget = MaterializationBudget::new(self.spec);
        // A small plain record the walk's window already holds is checked
        // and decoded from there, with the same checks and charge as the
        // read below; this was one read per record.
        if let Some(whole) = whole
            && let Some(bytes) = entry.payload_from_whole(self.spec, &self.snapshot, whole)?
        {
            // `logical_payload_len_snapshot`'s last check, for a record
            // whose logical length is its stored length.
            self.spec
                .read_limits
                .check(ReadLimitKey::LogicalPayloadLen, entry.payload_len)?;
            budget.consume(entry.payload_len)?;
            budget.decode_into(
                bytes,
                T::ENDIAN.unwrap_or(self.spec.endian),
                out,
            )?;
            return Ok(());
        }
        decode_record_into(
            self.spec,
            &self.snapshot,
            entry,
            payload,
            &mut budget,
            &self.record_cache,
            out,
        )?;
        Ok(())
    }

    fn blocks_in<T: VarlitBlock, D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
    ) -> Result<BlockVec<T>> {
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        // A non-resident block has no entries here, and an empty collection
        // would say "nothing was written" rather than "not through this door".
        crate::collections::ensure_resident_block::<T>(self.spec)?;
        // **One traversal, charged per entry.** This used to walk the index
        // once to count and once to copy, so that `IndexBytes` could be charged
        // for the exact total before the first copy. That was nearly free when
        // the index was a `Vec` in memory. It is not free now: each traversal
        // faults every entry off disk, so the second pass was `N` extra
        // positional reads to learn a number the first pass already knew.
        //
        // The charge still precedes the memory — it is now per entry, the same
        // shape `key_tail_offsets` uses for `KeyedTailBytes` — so a file that
        // exceeds the ceiling is still refused during the build rather than
        // after the whole array is resident.
        let mut entries: Vec<RecordIndexEntry> = Vec::new();
        for position in 0..dir.record_count() {
            if directory_skips(dir, position, &[T::ID]) {
                continue;
            }
            let entry = dir.record_at(position)?;
            if entry.block_id != T::ID {
                continue;
            }
            let requested = index_bytes_for_count(entries.len().saturating_add(1))?;
            self.spec
                .read_limits
                .check(ReadLimitKey::IndexBytes, requested)?;
            entries
                .try_reserve(1)
                .map_err(|_| Error::AllocationFailed {
                    resource: "block index",
                    requested,
                })?;
            entries.push(entry);
        }
        Ok(BlockVec::new(self.spec, self.snapshot.clone(), entries))
    }

    /// Fills the caller's buffer with the index entry of every record of type
    /// `T` — the entries [`blocks`](Self::blocks) would have allocated.
    ///
    /// `out` is cleared and then extended. This is the caller-supplied-buffer
    /// form of `blocks()`: same entries, same per-entry `IndexBytes` charge,
    /// same laziness — no payload is read and nothing is decoded.
    pub fn block_entries_into<T: VarlitBlock>(
        &self,
        out: &mut Vec<RecordIndexEntry>,
    ) -> Result<()> {
        self.block_entries_into_in::<T, _>(&self.block_directory(T::ID, "block_entries_into")?, out)
    }

    fn block_entries_into_in<T: VarlitBlock, D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        out: &mut Vec<RecordIndexEntry>,
    ) -> Result<()> {
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        crate::collections::ensure_resident_block::<T>(self.spec)?;
        out.clear();
        for position in 0..dir.record_count() {
            if directory_skips(dir, position, &[T::ID]) {
                continue;
            }
            let entry = dir.record_at(position)?;
            if entry.block_id != T::ID {
                continue;
            }
            let requested = index_bytes_for_count(out.len().saturating_add(1))?;
            self.spec
                .read_limits
                .check(ReadLimitKey::IndexBytes, requested)?;
            out.try_reserve(1).map_err(|_| Error::AllocationFailed {
                resource: "block index",
                requested,
            })?;
            out.push(entry);
        }
        Ok(())
    }

    /// Decodes **every** record of type `T` into the caller's buffer.
    ///
    /// `out` ends holding exactly the decoded records. Elements it already
    /// held are decoded into, so their vectors and strings are reused; it
    /// only grows past its old length. On error it holds the records decoded
    /// before the failing one.
    ///
    /// **Not the `_into` twin of [`blocks`](Self::blocks), and named so it
    /// cannot be mistaken for one.** `blocks()` returns a lazy collection whose
    /// peak is one payload however many records it covers; this materializes
    /// all of them, so what it costs is bounded by the caller's buffer and not
    /// by the file. For a block carrying a `String` or a `Vec` that is
    /// unbounded in the heap as well as in the buffer.
    ///
    /// It shipped for one round as `blocks_into`, with `blocks()`'s
    /// documentation recommending it as the memory-friendly form. That was
    /// backwards and is corrected here: reach for it when you want all of them
    /// anyway, and for [`block_entries_into`](Self::block_entries_into) when
    /// you want what `blocks()` holds.
    ///
    /// The per-record charge is unchanged from `BlockVec::get`: the
    /// materialization ceiling bounds one payload, not the sum over the walk.
    pub fn decode_blocks_into<T: VarlitBlock>(&self, out: &mut Vec<T>) -> Result<()> {
        self.decode_blocks_into_in::<T, _>(&self.block_directory(T::ID, "decode_blocks_into")?, out)
    }

    fn decode_blocks_into_in<T: VarlitBlock, D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        out: &mut Vec<T>,
    ) -> Result<()> {
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        crate::collections::ensure_resident_block::<T>(self.spec)?;
        // Elements already in `out` are decoded into (keeping what they own);
        // only records beyond its length are pushed. Truncated to the filled
        // prefix on every exit.
        let mut filled = 0usize;
        let result = self.decode_blocks_fill(dir, out, &mut filled);
        out.truncate(filled);
        result
    }

    fn decode_blocks_fill<T: VarlitBlock, D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        out: &mut Vec<T>,
        filled: &mut usize,
    ) -> Result<()> {
        let mut budget = MaterializationBudget::new(self.spec);
        let mut payload = ScratchLoan::new(&self.record_cache);
        for position in 0..dir.record_count() {
            if directory_skips(dir, position, &[T::ID]) {
                continue;
            }
            let entry = dir.record_at(position)?;
            if entry.block_id != T::ID {
                continue;
            }
            if entry.block_version != T::VERSION {
                return Err(Error::BlockVersionMismatch {
                    block_id: T::ID,
                    expected: T::VERSION,
                    actual: entry.block_version,
                });
            }
            // One record's materialization at a time, exactly as `BlockVec::get`
            // and `BlockCursor::next_into` charge it: the ceiling bounds one
            // payload, not the sum over the walk.
            budget.reset();
            let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
            budget.consume(logical_len)?;
            entry.read_logical_payload_snapshot_into(self.spec, &self.snapshot, &mut payload)?;
            let endian = T::ENDIAN.unwrap_or(self.spec.endian);
            if let Some(slot) = out.get_mut(*filled) {
                budget.decode_into(&payload, endian, slot)?;
            } else {
                out.try_reserve(1).map_err(|_| Error::AllocationFailed {
                    resource: "decoded blocks",
                    requested: logical_len,
                })?;
                out.push(budget.decode(&payload, endian)?);
            }
            *filled += 1;
        }
        Ok(())
    }

    /// **This allocates.** [`blocks_migrated_into`](Self::blocks_migrated_into)
    /// takes the caller's buffer instead.
    pub fn blocks_migrated<From, To, M>(&self) -> Result<Vec<To>>
    where
        From: VarlitBlock,
        To: VarlitBlock,
        M: VarlitMigration<From, To>,
    {
        let mut migrated = Vec::new();
        self.blocks_migrated_into::<From, To, M>(&mut migrated)?;
        Ok(migrated)
    }

    /// Fills the caller's buffer with every migrated block.
    ///
    /// `out` is cleared and then extended. The peak is still one payload at a
    /// time — the decode is per record and the decoded value is moved straight
    /// into `out` — so what the caller now owns is the only thing that grows.
    pub fn blocks_migrated_into<From, To, M>(&self, out: &mut Vec<To>) -> Result<()>
    where
        From: VarlitBlock,
        To: VarlitBlock,
        M: VarlitMigration<From, To>,
    {
        self.blocks_migrated_into_in::<From, To, M, _>(
            &self.block_directory(From::ID, "blocks_migrated")?,
            out,
        )
    }

    fn blocks_migrated_into_in<From, To, M, D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        out: &mut Vec<To>,
    ) -> Result<()>
    where
        From: VarlitBlock,
        To: VarlitBlock,
        M: VarlitMigration<From, To>,
    {
        if From::ID != To::ID {
            return Err(Error::MigrationBlockIdMismatch {
                from: From::ID,
                to: To::ID,
            });
        }
        out.clear();
        let mut budget = MaterializationBudget::new(self.spec);
        let mut payload = ScratchLoan::new(&self.record_cache);
        for position in 0..dir.record_count() {
            if directory_skips(dir, position, &[From::ID]) {
                continue;
            }
            let entry = dir.record_at(position)?;
            if entry.block_id != From::ID || entry.block_version != From::VERSION {
                continue;
            }
            let logical_len = entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
            budget.consume(logical_len)?;
            entry.read_logical_payload_snapshot_into(self.spec, &self.snapshot, &mut payload)?;
            let from: From = budget.decode(&payload, From::ENDIAN.unwrap_or(self.spec.endian))?;
            out.try_reserve(1).map_err(|_| Error::AllocationFailed {
                resource: "migrated blocks",
                requested: logical_len,
            })?;
            out.push(M::migrate(from)?);
        }
        Ok(())
    }

    /// **This allocates** two collections that scale with the file: an index
    /// entry per matching record, and a map entry per distinct key.
    /// [`keyed_blocks_into`](Self::keyed_blocks_into) fills the caller's.
    pub fn keyed_blocks<T>(&self) -> Result<KeyedBlockVec<T::Key, T>>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash + Clone,
    {
        // evaluated here as well as in `keyed_blocks_into`. It is not
        // redundant: this is a `const` assertion, and the compile error names
        // the function whose instantiation first forced it. Leaving it only in
        // the callee moved `fail_keyed_contradiction`'s diagnostic off the
        // user's own call and into this file, which is a worse error for a
        // mistake the user made.
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        let mut entries = Vec::new();
        let mut by_key = HashMap::new();
        self.keyed_blocks_into::<T>(&mut entries, &mut by_key)?;
        let blocks = BlockVec::new(self.spec, self.snapshot.clone(), entries);
        Ok(KeyedBlockVec::from_parts(blocks, by_key))
    }

    /// Fills the caller's two collections: the block's index entries in file
    /// order, and the newest entry per key.
    ///
    /// Both are cleared and then filled. They are exactly what
    /// [`keyed_blocks`](Self::keyed_blocks) would have allocated, and
    /// `KeyedBlockVec::from_parts` reassembles a collection from them if that
    /// is what the caller wants.
    ///
    /// **Two of three, and here is the third.** The walk also builds a
    /// transient `HashMap<T::Key, (MergeOrder, Option<RecordIndexEntry>)>`,
    /// which is what decides "newest" when a key repeats. It cannot be the
    /// caller's without putting `MergeOrder` — a private ordering type — into a
    /// public signature. So this removes one map of `distinct keys` and the
    /// entry vector, and leaves that one. Stated rather than implied, because
    /// the saving is two thirds and not all of it.
    pub fn keyed_blocks_into<T>(
        &self,
        entries: &mut Vec<RecordIndexEntry>,
        by_key: &mut HashMap<T::Key, RecordIndexEntry>,
    ) -> Result<()>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash + Clone,
    {
        self.keyed_blocks_into_in::<T, _>(
            &self.resident_directory("keyed_blocks")?,
            entries,
            by_key,
        )
    }

    fn keyed_blocks_into_in<T, D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        entries: &mut Vec<RecordIndexEntry>,
        by_key: &mut HashMap<T::Key, RecordIndexEntry>,
    ) -> Result<()>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash + Clone,
    {
        // compile-time keyedness contract (also covers the
        // VarlitReader::keyed_blocks wrapper); registration is the runtime
        // backstop.
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        entries.clear();
        by_key.clear();
        let mut state: HashMap<T::Key, (MergeOrder, Option<RecordIndexEntry>)> = HashMap::new();
        let mut budget = MaterializationBudget::new(self.spec);
        // One payload buffer for the whole walk, not one per record.
        let mut payload = ScratchLoan::new(&self.record_cache);
        let mut reused: Option<T> = None;
        for record_ordinal in 0..dir.record_count() {
            if directory_skips(dir, record_ordinal, &[T::ID, TOMBSTONE_BLOCK_ID]) {
                continue;
            }
            let entry = dir.record_at(record_ordinal)?;
            // One record's materialization at a time. Every decoded block is
            // dropped once its key is taken; what survives the loop is index
            // entries and keys, each charged as it is taken through
            // `index_bytes_for_count`. See `MaterializationBudget`.
            budget.reset();
            let order = MergeOrder::for_record(0, entry.sequence, record_ordinal);
            match entry.block_id {
                id if id == T::ID => {
                    if entry.block_version != T::VERSION {
                        return Err(Error::BlockVersionMismatch {
                            block_id: T::ID,
                            expected: T::VERSION,
                            actual: entry.block_version,
                        });
                    }
                    let logical_len =
                        entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
                    budget.consume(logical_len)?;
                    entry.read_logical_payload_snapshot_into(
                        self.spec,
                        &self.snapshot,
                        &mut payload,
                    )?;
                    // One value serves every record of the pass: only its key is kept.
                    let endian = T::ENDIAN.unwrap_or(self.spec.endian);
                    match reused.as_mut() {
                        Some(block) => budget.decode_into(&payload, endian, block)?,
                        None => reused = Some(budget.decode::<T>(&payload, endian)?),
                    }
                    let key = reused.as_ref().expect("decoded above").key();
                    if should_apply(state.get(&key), order) {
                        let requested = index_bytes_for_count(state.len().saturating_add(1))?;
                        self.spec
                            .read_limits
                            .check(ReadLimitKey::IndexBytes, requested)?;
                        state.try_reserve(1).map_err(|_| Error::AllocationFailed {
                            resource: "keyed index",
                            requested,
                        })?;
                        state.insert(key, (order, Some(entry.clone())));
                    }
                    let requested = index_bytes_for_count(entries.len().saturating_add(1))?;
                    self.spec
                        .read_limits
                        .check(ReadLimitKey::IndexBytes, requested)?;
                    entries
                        .try_reserve(1)
                        .map_err(|_| Error::AllocationFailed {
                            resource: "block index",
                            requested,
                        })?;
                    entries.push(entry.clone());
                }
                TOMBSTONE_BLOCK_ID => {
                    let logical_len =
                        entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
                    budget.consume(logical_len)?;
                    entry.read_payload_snapshot_into(self.spec, &self.snapshot, &mut payload)?;
                    if let Some(key) =
                        decode_internal_key_payload::<T>(self.spec.endian, &payload, &mut budget)?
                        && should_apply(state.get(&key), order)
                    {
                        let requested = index_bytes_for_count(state.len().saturating_add(1))?;
                        self.spec
                            .read_limits
                            .check(ReadLimitKey::IndexBytes, requested)?;
                        state.try_reserve(1).map_err(|_| Error::AllocationFailed {
                            resource: "keyed index",
                            requested,
                        })?;
                        state.insert(key, (order, None));
                    }
                }
                _ => {}
            }
        }
        let requested = index_bytes_for_count(state.len())?;
        self.spec
            .read_limits
            .check(ReadLimitKey::IndexBytes, requested)?;
        by_key
            .try_reserve(state.len())
            .map_err(|_| Error::AllocationFailed {
                resource: "keyed index",
                requested,
            })?;
        for (key, (_, entry)) in state {
            if let Some(entry) = entry {
                by_key.insert(key, entry);
            }
        }
        Ok(())
    }

    /// **This allocates.**
    /// [`materialized_keyed_blocks_into`](Self::materialized_keyed_blocks_into)
    /// takes the caller's map instead.
    pub fn materialized_keyed_blocks<T>(&self) -> Result<HashMap<T::Key, T>>
    where
        T: VarlitMerge,
        T::Key: Eq + Hash,
    {
        let mut values = HashMap::new();
        self.materialized_keyed_blocks_into::<T>(&mut values)?;
        Ok(values)
    }

    /// Fills the caller's map with the merged live value per key.
    ///
    /// `out` is cleared and then filled. The transient merge state is still
    /// this crate's — it holds a `MergeOrder` beside each value and cannot be
    /// the caller's map without leaking that ordering into the signature — so
    /// what this saves is the second map, not the first. Said plainly rather
    /// than implied: reusing `out` across calls removes one allocation of
    /// `distinct keys`, not both.
    pub fn materialized_keyed_blocks_into<T>(&self, out: &mut HashMap<T::Key, T>) -> Result<()>
    where
        T: VarlitMerge,
        T::Key: Eq + Hash,
    {
        self.materialized_keyed_blocks_into_in::<T, _>(
            &self.resident_directory("materialized_keyed_blocks")?,
            out,
        )
    }

    fn materialized_keyed_blocks_into_in<T, D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        out: &mut HashMap<T::Key, T>,
    ) -> Result<()>
    where
        T: VarlitMerge,
        T::Key: Eq + Hash,
    {
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let mut state: HashMap<T::Key, (MergeOrder, Option<T>)> = HashMap::new();
        let mut budget = MaterializationBudget::new(self.spec);
        apply_merge_entries::<T, _>(
            self.spec,
            &self.snapshot,
            dir,
            MergeShard::single_file(),
            &mut state,
            &mut budget,
            u64::MAX,
        )?;
        out.clear();
        let requested = allocation_bytes::<(T::Key, T)>(state.len(), "materialized keyed map")?;
        out.try_reserve(state.len())
            .map_err(|_| Error::AllocationFailed {
                resource: "materialized keyed map",
                requested,
            })?;
        for (key, (_, value)) in state {
            if let Some(value) = value {
                out.insert(key, value);
            }
        }
        Ok(())
    }
}
