// Changing keyed storage: puts, batches, range replacement and removal.

// Included by `keyed_access.rs`, whose module it shares.

impl VarlitFile {
    /// Stores `block` as the one record of its key, replacing the one there
    /// is. Space the old value used is reused; the file does not grow with
    /// the number of updates. Visible to this handle at once and to readers
    /// after [`Self::sync`], or after the round it ends is published (see the
    /// module documentation).
    pub fn put_keyed<T>(&mut self, block: &T) -> Result<()>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let result = (|| {
            encode_keyed_storage_key_into::<T>(self.spec, &block.key(), &mut buffer)?;
            let key_end = buffer.len();
            encode_keyed_value_after(self.spec, block, endian, &mut buffer)?;
            let (key, payload) = buffer.split_at(key_end);
            let key = &key[KEY_ENVELOPE..];
            self.with_keyed_writer(|heap, ring, store| heap.put(store, ring, T::ID, key, payload))
        })();
        self.record_buffer = buffer;
        result
    }

    /// Stores every block of `blocks` as the one record of its key: the
    /// same result as [`Self::put_keyed`] on each block in turn, so a key
    /// given twice keeps its later block. Visible to readers after the same
    /// [`Self::sync`].
    ///
    /// Every block is encoded and checked against the format's limits
    /// before any is stored, so a block that cannot be stored leaves the
    /// file as it was. The batch's size then sets the next heap block the
    /// file appends: a batch takes one block where puts made one by one
    /// would append several smaller ones.
    ///
    /// Blocks are stored in key order a chunk at a time: each chunk of
    /// [`KeyedStorage::batch_order`](crate::KeyedStorage::batch_order)
    /// blocks (16 384 by default) is sorted by its keys' first 12 bytes, so
    /// keys that share pages are stored one after another and those pages
    /// are found once for them rather than once per block. Chunks are stored
    /// in the batch's order; a batch the caller sorted by key gains the same
    /// at any size. The order is sorted in the buffer the writer reserved
    /// when it opened, and blocks pass through the one the handle reserved;
    /// nothing is allocated for the batch.
    ///
    /// A failure while storing (an I/O error) may leave some blocks of the
    /// batch stored and others not, in no particular order: each key holds
    /// its old record or its new one.
    pub fn put_keyed_many<T>(&mut self, blocks: &[T]) -> Result<()>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        let spec = self.spec;
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let mut order = Box::default();
        let result = (|| {
            let mut bytes = 0u64;
            for block in blocks {
                encode_keyed_storage_key_into::<T>(spec, &block.key(), &mut buffer)?;
                encode_keyed_value_after(spec, block, endian, &mut buffer)?;
                bytes = bytes.saturating_add((buffer.len() - KEY_ENVELOPE) as u64);
            }
            let puts = blocks.len() as u64;
            self.with_keyed_writer(|heap, _, _| {
                heap.reserve_for(puts, bytes);
                Ok(())
            })?;
            order = self.take_keyed_order();
            apply_in_order(blocks.len(), &mut order, &mut |step| match step {
                BatchStep::Key(index) => {
                    encode_keyed_storage_key_into::<T>(spec, &blocks[index].key(), &mut buffer)?;
                    Ok(key_prefix(&buffer[KEY_ENVELOPE..]))
                }
                BatchStep::Apply(index) => {
                    let block = &blocks[index];
                    encode_keyed_storage_key_into::<T>(spec, &block.key(), &mut buffer)?;
                    let key_end = buffer.len();
                    encode_keyed_value_after(spec, block, endian, &mut buffer)?;
                    let (key, payload) = buffer.split_at(key_end);
                    let key = &key[KEY_ENVELOPE..];
                    self.with_keyed_writer(|heap, ring, store| {
                        heap.put(store, ring, T::ID, key, payload)
                    })?;
                    Ok(0)
                }
            })
        })();
        self.restore_keyed_order(order);
        self.record_buffer = buffer;
        result
    }

    /// Stores and removes what `batch` holds: the same result as
    /// [`Self::put_keyed`] and [`Self::remove_keyed`] on each operation in
    /// the order it was added, so the last operation on a key is the one
    /// that counts. Visible to readers after the same [`Self::sync`].
    ///
    /// The batch is sorted by key, in its own buffer, unless it is sorted
    /// already, and applied in key order: the tree is searched from its
    /// root once for a leaf, and every key of the batch that falls in that
    /// leaf is stored there without another search, until a key lies past
    /// the leaf or the tree changes shape (a leaf splits, merges or moves
    /// cells to a neighbour). A batch larger than
    /// [`KeyedStorage::batch_order`](crate::KeyedStorage::batch_order) thus
    /// reads and writes each leaf it touches once, where
    /// [`Self::put_keyed_many`] sorts a chunk at a time.
    ///
    /// The operations were encoded and checked against the format's limits
    /// when they were added; the batch is checked against this file's
    /// format before anything is stored, and its size sets the next heap
    /// block the file appends, as for [`Self::put_keyed_many`]. Storing
    /// allocates nothing: the keys and values are read from the batch's
    /// buffers. The batch is left sorted; [`KeyedBatch::clear`] it to reuse
    /// it.
    ///
    /// A failure while storing (an I/O error) may leave some operations of
    /// the batch applied and others not: each key holds its old record or
    /// its new one.
    pub fn put_keyed_batch<T>(&mut self, batch: &mut KeyedBatch<T>) -> Result<()>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        batch.check_spec(self.spec)?;
        batch.sort();
        let (puts, bytes) = batch.put_totals();
        let batch = &*batch;
        self.with_keyed_writer(|heap, ring, store| {
            heap.reserve_for(puts, bytes);
            let mut cursor = crate::keyed_heap::heap::LeafCursor::new();
            batch.apply(&mut |key, value| match value {
                Some(value) => heap.put_near(store, ring, Some(&mut cursor), T::ID, key, value),
                None => heap
                    .delete_near(store, ring, Some(&mut cursor), T::ID, key)
                    .map(drop),
            })
        })
    }

    /// Makes the records of `T` with keys in `range` exactly the puts of
    /// `batch`: a key of the range the batch puts holds the batch's value,
    /// every other record of the range is removed, and records outside the
    /// range are untouched. Returns what was stored, replaced and removed.
    ///
    /// Every operation of the batch must lie in `range`; otherwise the call
    /// fails with [`Error::KeyedBatchOutsideRange`] before anything changes.
    /// A remove in the batch only repeats what the replace does to a key it
    /// does not put. As for [`Self::put_keyed_batch`], the last operation on
    /// a key counts, the batch is sorted in its own buffer and left sorted,
    /// and storing allocates nothing.
    ///
    /// The replace is published whole: it joins the next publication (the
    /// next [`Self::sync`], or a publication the change budget ends after
    /// the call), and no publication shows part of it. A crash leaves the
    /// range's old records or its new ones, never a mix. A replace larger
    /// than the ring streams past it into the file, as a shared ring's
    /// publication does, and the pages it frees are reused only after it is
    /// published. A failure while replacing (an I/O error) poisons the
    /// writer, so the part done is never published; reopening the file
    /// shows the last publication.
    ///
    /// Each record of the range is read once, in key order; a removed one
    /// costs a search of the tree from its root, and the puts are stored as
    /// [`Self::put_keyed_batch`] stores them.
    pub fn replace_keyed_range<T, R>(
        &mut self,
        range: R,
        batch: &mut KeyedBatch<T>,
    ) -> Result<ReplaceReport>
    where
        T: VarlitKeyedBlock,
        R: core::ops::RangeBounds<T::Key>,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        batch.check_spec(self.spec)?;
        let mut scratch = std::mem::take(
            &mut *self
                .keyed_scratch
                .try_borrow_mut()
                .map_err(|_| Error::KeyedStorageBusy)?,
        );
        let mut from_key = std::mem::take(&mut self.record_buffer);
        let result = self.replace_keyed_range_in(range, batch, &mut from_key, &mut scratch);
        self.record_buffer = from_key;
        if let Ok(mut held) = self.keyed_scratch.try_borrow_mut() {
            *held = scratch;
        }
        result
    }

    fn replace_keyed_range_in<T, R>(
        &mut self,
        range: R,
        batch: &mut KeyedBatch<T>,
        from_key: &mut Vec<u8>,
        scratch: &mut Vec<u8>,
    ) -> Result<ReplaceReport>
    where
        T: VarlitKeyedBlock,
        R: core::ops::RangeBounds<T::Key>,
    {
        use core::ops::Bound;
        /// The length before each key the walk gathers.
        const LEN_BYTES: usize = 8;
        let spec = self.spec;
        // The bounds, encoded: the lower one in `from_key`, the upper one at
        // the start of `scratch`, and each record's key read after it.
        let lower = match range.start_bound() {
            Bound::Included(key) | Bound::Excluded(key) => {
                encode_keyed_storage_key_into::<T>(spec, key, from_key)?;
                matches!(range.start_bound(), Bound::Included(_))
            }
            Bound::Unbounded => {
                from_key.clear();
                false
            }
        };
        let upper = match range.end_bound() {
            Bound::Included(key) | Bound::Excluded(key) => {
                encode_keyed_storage_key_into::<T>(spec, key, scratch)?;
                matches!(range.end_bound(), Bound::Included(_))
            }
            Bound::Unbounded => {
                scratch.clear();
                false
            }
        };
        let bounded_below = !matches!(range.start_bound(), Bound::Unbounded);
        let bounded_above = !matches!(range.end_bound(), Bound::Unbounded);
        let to_end = scratch.len();
        fn bound(bytes: &[u8], bounded: bool, inclusive: bool) -> Bound<&[u8]> {
            match (bounded, inclusive) {
                (false, _) => Bound::Unbounded,
                (true, true) => Bound::Included(&bytes[KEY_ENVELOPE..]),
                (true, false) => Bound::Excluded(&bytes[KEY_ENVELOPE..]),
            }
        }
        batch.sort();
        if !batch.keys_within(
            bound(from_key, bounded_below, lower),
            bound(&scratch[..to_end], bounded_above, upper),
        ) {
            return Err(Error::KeyedBatchOutsideRange { block_id: T::ID });
        }
        let (puts, bytes) = batch.put_totals();
        let batch = &*batch;
        let result = self.with_keyed_writer(|heap, ring, store| {
            heap.reserve_for(puts, bytes);
            heap.hold_rounds();
            let mut report = ReplaceReport {
                stored: puts,
                ..ReplaceReport::default()
            };
            // Where the next search starts: the lower bound, then past the
            // last key removed. `from_key` holds that key with its envelope
            // before it, as the bound was encoded.
            let mut start = bounded_below.then_some(lower);
            let mut cursor = crate::keyed_heap::heap::LeafCursor::new();
            loop {
                let from = start.map(|inclusive| (&from_key[KEY_ENVELOPE..], inclusive));
                let Some(at) = heap.seek(&*store, ring, T::ID, from)? else {
                    break;
                };
                // The keys at or past the start that the batch does not put,
                // gathered after the upper bound in `scratch` (each after
                // its length) while they fit in the room it has; keys the
                // batch puts are passed over and counted once a later key is
                // gathered or the walk ends, so a walk stopped for room
                // counts them on its next pass.
                scratch.truncate(to_end);
                let (mut kept, mut gathered, mut stopped) = (0u64, 0usize, false);
                heap.scan(&*store, ring, at, &mut |ctx, page, at, body| {
                    crate::keyed_heap::tree::check_record_len(ctx.source, body.key.len)?;
                    let key_len = crate::width::index(body.key.len)?;
                    let held = scratch.len();
                    let need = LEN_BYTES + key_len;
                    if scratch.capacity() - held < need {
                        if gathered > 0 {
                            stopped = true;
                            return Ok(false);
                        }
                        scratch
                            .try_reserve(need)
                            .map_err(|_| Error::AllocationFailed {
                                resource: "keyed record key",
                                requested: need as u64,
                            })?;
                    }
                    scratch.extend_from_slice(&(key_len as u64).to_le_bytes());
                    scratch.resize(held + need, 0);
                    crate::keyed_heap::tree::read_held(
                        ctx,
                        page,
                        at,
                        body,
                        0,
                        &mut scratch[held + LEN_BYTES..],
                    )?;
                    let (bound, key) = scratch.split_at(held + LEN_BYTES);
                    if bounded_above {
                        let order = key.cmp(&bound[KEY_ENVELOPE..to_end]);
                        if order.is_gt() || (order.is_eq() && !upper) {
                            scratch.truncate(held);
                            return Ok(false);
                        }
                    }
                    if batch.puts_key(key) {
                        kept += 1;
                        scratch.truncate(held);
                    } else {
                        report.replaced += kept;
                        kept = 0;
                        gathered += 1;
                    }
                    Ok(true)
                })?;
                if !stopped {
                    report.replaced += kept;
                }
                // Removed in key order, through one leaf cursor.
                let mut next = to_end;
                let mut last = next..next;
                for _ in 0..gathered {
                    let mut len = [0u8; LEN_BYTES];
                    len.copy_from_slice(&scratch[next..next + LEN_BYTES]);
                    let key_len = crate::width::index(u64::from_le_bytes(len))?;
                    last = next + LEN_BYTES..next + LEN_BYTES + key_len;
                    heap.delete_near(
                        store,
                        ring,
                        Some(&mut cursor),
                        T::ID,
                        &scratch[last.clone()],
                    )?;
                    report.removed += 1;
                    next = last.end;
                }
                if !stopped {
                    break;
                }
                // The next pass starts past the last key removed.
                let key = &scratch[last];
                from_key.clear();
                from_key.resize(KEY_ENVELOPE, 0);
                from_key
                    .try_reserve(key.len())
                    .map_err(|_| Error::AllocationFailed {
                        resource: "keyed record key",
                        requested: key.len() as u64,
                    })?;
                from_key.extend_from_slice(key);
                start = Some(false);
            }
            let mut cursor = crate::keyed_heap::heap::LeafCursor::new();
            batch.apply(&mut |key, value| match value {
                Some(value) => heap.put_near(store, ring, Some(&mut cursor), T::ID, key, value),
                None => Ok(()),
            })?;
            heap.release_rounds(store, ring)?;
            Ok(report)
        });
        if result.is_err() {
            // Part of the replace may be staged: nothing of it is published.
            self.poison.poison();
        }
        result
    }

    /// Removes the record of every key of `keys`, with the same result as
    /// [`Self::remove_keyed`] on each key in turn, and returns how many
    /// there were. Every key is encoded and checked before any record is
    /// removed. Keys are removed in key order a chunk at a time, as
    /// [`Self::put_keyed_many`] stores blocks, through the same buffers;
    /// nothing is allocated for the batch. A failure while removing (an I/O
    /// error) may leave some records of the batch removed and others not.
    pub fn remove_keyed_many<T>(&mut self, keys: &[T::Key]) -> Result<u64>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        let spec = self.spec;
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let mut order = Box::default();
        let result = (|| {
            for key in keys {
                encode_keyed_storage_key_into::<T>(spec, key, &mut buffer)?;
            }
            // Opens the writer, whose order the batch sorts through.
            self.with_keyed_writer(|_, _, _| Ok(()))?;
            order = self.take_keyed_order();
            let mut removed = 0u64;
            apply_in_order(keys.len(), &mut order, &mut |step| match step {
                BatchStep::Key(index) => {
                    encode_keyed_storage_key_into::<T>(spec, &keys[index], &mut buffer)?;
                    Ok(key_prefix(&buffer[KEY_ENVELOPE..]))
                }
                BatchStep::Apply(index) => {
                    encode_keyed_storage_key_into::<T>(spec, &keys[index], &mut buffer)?;
                    let key = &buffer[KEY_ENVELOPE..];
                    if self.with_keyed_writer(|heap, ring, store| {
                        heap.delete(store, ring, T::ID, key)
                    })? {
                        removed += 1;
                    }
                    Ok(0)
                }
            })?;
            Ok(removed)
        })();
        self.restore_keyed_order(order);
        self.record_buffer = buffer;
        result
    }

    /// Removes the record of `key`; `false` when there is none. Its space is
    /// reused, and no tombstone is written.
    pub fn remove_keyed<T>(&mut self, key: &T::Key) -> Result<bool>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let result = (|| {
            encode_keyed_storage_key_into::<T>(self.spec, key, &mut buffer)?;
            let key = &buffer[KEY_ENVELOPE..];
            self.with_keyed_writer(|heap, ring, store| heap.delete(store, ring, T::ID, key))
        })();
        self.record_buffer = buffer;
        result
    }
}
