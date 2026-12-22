// Reading keyed storage: one key, a value in parts, a range, and its statistics.

// Included by `keyed_access.rs`, whose module it shares.

impl VarlitFile {
    /// Decodes the record of `key` into `out`; `false` (and `out`
    /// untouched) when there is none.
    ///
    /// The key and the payload pass through a buffer the handle reserved at
    /// open, sized by the declared record limit, so the read allocates
    /// nothing. A format without a finite `max_record_payload_len` reserves
    /// nothing there, and the buffer grows to the largest record read.
    pub fn get_keyed<T>(&self, key: &T::Key, out: &mut T) -> Result<bool>
    where
        T: VarlitKeyedBlock,
    {
        let mut scratch = self
            .keyed_scratch
            .try_borrow_mut()
            .map_err(|_| Error::KeyedStorageBusy)?;
        self.get_keyed_in(key, &mut scratch, out)
    }

    fn get_keyed_in<T>(&self, key: &T::Key, scratch: &mut Vec<u8>, out: &mut T) -> Result<bool>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        encode_keyed_storage_key_into::<T>(self.spec, key, scratch)?;
        let source = FileTilesRead(&self.file);
        match self.keyed_engine()? {
            KeyedEngine::Writer(writer) => {
                let ring = self.keyed_writer_ring(writer)?;
                let heap = &writer.heap;
                let Some(found) = heap.find(&source, ring, T::ID, &scratch[KEY_ENVELOPE..])? else {
                    return Ok(false);
                };
                crate::keyed_heap::tree::check_record_len(&source, found.payload_len())?;
                read_into(scratch, found.payload_len(), |buf| {
                    heap.read_payload(&source, ring, &found, buf)
                })?;
            }
            KeyedEngine::Reader(reader) => {
                let max_payload = keyed_value_limit(self.spec);
                let spec = self.spec;
                let found = self.with_keyed_read(reader, |keyed, ring| {
                    keyed.get(
                        &source,
                        ring,
                        crate::keyed_heap::reader::Lookup {
                            block_id: T::ID,
                            key_at: KEY_ENVELOPE,
                            max_payload,
                        },
                        scratch,
                        &mut |buf| encode_keyed_storage_key_into::<T>(spec, key, buf),
                    )
                })?;
                if !found {
                    return Ok(false);
                }
            }
        }
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        crate::collections::MaterializationBudget::new(self.spec).decode_keyed_into(
            scratch,
            endian,
            out,
            crate::codec::KeyedPart::Value(key),
        )?;
        Ok(true)
    }

    /// Reads the encoded value of `key`'s record from byte `offset` on, in
    /// parts through `buf`: each part fills `buf` (the last one may be
    /// shorter) and is passed to `visit`, which returns `false` to stop.
    /// Returns the value's length, or `None` when the key has no record.
    ///
    /// A value of any length is read through a buffer of any size: no more
    /// of it is in memory than `buf` holds, and nothing is allocated. An
    /// `offset` at or past the value's end, an empty value or an empty
    /// `buf` reads no part: `visit` is not called, and the length still
    /// comes back, so a call with an empty buffer asks for the length
    /// alone. A visit that stops after its first part makes this a read
    /// of one part at an offset, left in `buf`.
    ///
    /// The bytes are the value keyed storage keeps for the record, as
    /// [`Self::put_keyed`] encoded it: the block's fields but its key
    /// fields (the key holds those), in the block's field encoding and byte
    /// order. They are what [`Self::get_keyed`] decodes; this call does not
    /// decode them, and the read limits that bound a decoded value's
    /// collections do not apply to it. A value longer than the record
    /// payload limit is refused as [`Self::get_keyed`] refuses it.
    ///
    /// The parts of one call are one value: a reader reads them from the
    /// one generation it shows, and a writer cannot change the value while
    /// the call borrows it. A reader whose generation the writer's ring
    /// moves past during the call gets [`Error::SnapshotExpired`]; the
    /// parts it was given before were that generation's, and it must
    /// `follow` and read again from the start. Two calls on a reader show
    /// the same value unless it followed between them; to read a value in
    /// parts that belong together, take them from one call.
    ///
    /// The record is found once. The bytes a leaf does not hold are in a
    /// chain of 4 KiB pages, each found through the one before: every page
    /// from the chain's start to the last part taken is read once and
    /// checked like every keyed page, the pages before `offset` too, and
    /// pages past the part `visit` stops at are not read. Reading the end
    /// of a long value thus costs a read of each of its pages, not memory.
    /// A damaged page or chain is an error, never a part. The key passes
    /// through the buffer [`Self::get_keyed`] uses. `visit` must not read
    /// this handle's keyed storage ([`Error::KeyedStorageBusy`]).
    ///
    /// With the method `varlit_format!` generates for a keyed block `Blob`
    /// (the `varlit` crate's documentation has the example whole, compiled):
    ///
    /// ```ignore
    /// let mut buf = [0u8; 4096];
    /// let mut seen = 0u64;
    /// let len = reader.read_blob_value_parts(&7, 0, &mut buf, &mut |part| {
    ///     assert_eq!(part.offset, seen);
    ///     seen += part.bytes.len() as u64;
    ///     Ok(true)
    /// })?;
    /// assert_eq!(len, Some(seen));
    /// ```
    pub fn read_keyed_value_parts<T>(
        &self,
        key: &T::Key,
        offset: u64,
        buf: &mut [u8],
        visit: &mut dyn FnMut(KeyedValuePart<'_>) -> Result<bool>,
    ) -> Result<Option<u64>>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let mut scratch = self
            .keyed_scratch
            .try_borrow_mut()
            .map_err(|_| Error::KeyedStorageBusy)?;
        encode_keyed_storage_key_into::<T>(self.spec, key, &mut scratch)?;
        let key = &scratch[KEY_ENVELOPE..];
        let source = FileTilesRead(&self.file);
        let mut part = |value_len: u64, offset: u64, bytes: &[u8]| {
            visit(KeyedValuePart {
                value_len,
                offset,
                bytes,
            })
        };
        match self.keyed_engine()? {
            KeyedEngine::Writer(writer) => {
                let ring = self.keyed_writer_ring(writer)?;
                let of = crate::keyed_heap::tree::ValueOf {
                    block_id: T::ID,
                    key,
                    // The writer stored no value past the limit.
                    max_payload: u64::MAX,
                };
                writer
                    .heap
                    .value_parts(&source, ring, of, offset, buf, &mut part)
            }
            KeyedEngine::Reader(reader) => {
                let of = crate::keyed_heap::tree::ValueOf {
                    block_id: T::ID,
                    key,
                    max_payload: keyed_value_limit(self.spec),
                };
                self.with_keyed_read(reader, |keyed, ring| {
                    keyed.value_parts(&source, ring, of, offset, buf, &mut part)
                })
            }
        }
    }

    /// What the keyed storage holds, as this handle sees it.
    pub fn keyed_storage_stats(&self) -> Result<crate::KeyedStorageStats> {
        let (state, generation, height, (lookups, page_hits, page_loads)) =
            match self.keyed_engine()? {
                KeyedEngine::Writer(writer) => (
                    *writer.heap.state(),
                    self.keyed_writer_ring(writer)?.published(),
                    writer.heap.tallest(),
                    writer.heap.page_counters(),
                ),
                KeyedEngine::Reader(reader) => {
                    let (state, height, counters) = {
                        let read = reader.borrow();
                        (
                            *read.keyed.state(),
                            read.keyed.tallest(),
                            read.keyed.page_counters(),
                        )
                    };
                    (
                        state,
                        self.with_keyed_read(reader, |_, ring| Ok(ring.snapshot()))?,
                        height,
                        counters,
                    )
                }
            };
        Ok(crate::KeyedStorageStats {
            generation,
            keys: state.keys,
            live_bytes: state.record_bytes,
            heap_bytes: state.pages * crate::keyed_heap::PAGE_BYTES,
            free_region_bytes: state.free * crate::keyed_heap::PAGE_BYTES,
            leaf_pages: state.leaves,
            index_pages: state.interiors,
            height,
            lookups,
            page_hits,
            page_loads,
        })
    }

    /// Visits the records of `T` whose keys lie in `range`, in key order,
    /// decoding each into `out` before `visit` sees it; `visit` returns
    /// `false` to stop. Returns the records visited.
    ///
    /// Key order is the order of the stored key bytes: the declared key
    /// fields encoded big-endian, so unsigned integer fields (and tuples of
    /// them) are in numeric order; a signed field orders negative values
    /// after positive ones, and a string field by its length first.
    ///
    /// The bounds' keys and then each record pass through the buffer
    /// [`Self::get_keyed`] uses, reserved at open. A reader's range is one snapshot: a reader
    /// the writer's ring moves past during the read gets
    /// [`Error::SnapshotExpired`] and must `follow`. `visit` must not
    /// read this handle's keyed storage ([`Error::KeyedStorageBusy`]).
    pub fn range_keyed<T, R>(
        &self,
        range: R,
        out: &mut T,
        visit: &mut dyn FnMut(&T) -> Result<bool>,
    ) -> Result<u64>
    where
        T: VarlitKeyedBlock,
        R: core::ops::RangeBounds<T::Key>,
    {
        let mut scratch = self
            .keyed_scratch
            .try_borrow_mut()
            .map_err(|_| Error::KeyedStorageBusy)?;
        self.range_keyed_in(range, &mut scratch, out, visit)
    }

    fn range_keyed_in<T, R>(
        &self,
        range: R,
        scratch: &mut Vec<u8>,
        out: &mut T,
        visit: &mut dyn FnMut(&T) -> Result<bool>,
    ) -> Result<u64>
    where
        T: VarlitKeyedBlock,
        R: core::ops::RangeBounds<T::Key>,
    {
        use core::ops::Bound;
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let spec = self.spec;
        let source = FileTilesRead(&self.file);
        let engine = self.keyed_engine()?;
        let from = match range.start_bound() {
            Bound::Included(key) | Bound::Excluded(key) => {
                encode_keyed_storage_key_into::<T>(spec, key, scratch)?;
                Some((
                    &scratch[KEY_ENVELOPE..],
                    matches!(range.start_bound(), Bound::Included(_)),
                ))
            }
            Bound::Unbounded => None,
        };
        let cursor = match engine {
            KeyedEngine::Writer(writer) => {
                writer
                    .heap
                    .seek(&source, self.keyed_writer_ring(writer)?, T::ID, from)?
            }
            KeyedEngine::Reader(reader) => {
                self.with_keyed_read(reader, |keyed, ring| keyed.seek(&source, ring, T::ID, from))?
            }
        };
        let Some(cursor) = cursor else {
            return Ok(0);
        };
        let (to, to_inclusive) = match range.end_bound() {
            Bound::Included(key) => (Some(key), true),
            Bound::Excluded(key) => (Some(key), false),
            Bound::Unbounded => (None, false),
        };
        match to {
            Some(key) => encode_keyed_storage_key_into::<T>(spec, key, scratch)?,
            None => scratch.clear(),
        }
        let to_end = scratch.len();
        let max_payload = keyed_value_limit(spec);
        let endian = T::ENDIAN.unwrap_or(spec.endian);
        let mut visited = 0u64;
        let mut each = |ctx: &mut crate::keyed_heap::lookup::Ctx<'_>,
                        page: &[u8],
                        at: u64,
                        body: &crate::keyed_heap::tree::Body|
         -> Result<bool> {
            if body.value_len > max_payload {
                return Err(Error::LimitExceeded {
                    resource: "keyed record payload",
                    actual: body.value_len,
                    limit: max_payload,
                });
            }
            // No buffer is sized by a length the file could not hold.
            crate::keyed_heap::tree::check_record_len(
                ctx.source,
                body.key.len.saturating_add(body.value_len),
            )?;
            let key_len = crate::width::index(body.key.len)?;
            let total = key_len + crate::width::index(body.value_len)?;
            scratch.truncate(to_end);
            scratch
                .try_reserve(total)
                .map_err(|_| Error::AllocationFailed {
                    resource: "keyed record payload",
                    requested: total as u64,
                })?;
            scratch.resize(to_end + total, 0);
            crate::keyed_heap::tree::read_held(ctx, page, at, body, 0, &mut scratch[to_end..])?;
            let (bound, record) = scratch.split_at(to_end);
            let (key, value) = record.split_at(key_len);
            if to.is_some() {
                let order = key.cmp(&bound[KEY_ENVELOPE..]);
                if order.is_gt() || (order.is_eq() && !to_inclusive) {
                    return Ok(false);
                }
            }
            let mut budget = crate::collections::MaterializationBudget::new(spec);
            budget.decode_keyed_into(key, Endian::Big, out, crate::codec::KeyedPart::Key)?;
            budget.decode_keyed_into(value, endian, out, crate::codec::KeyedPart::ValueFields)?;
            visited += 1;
            visit(out)
        };
        match engine {
            KeyedEngine::Writer(writer) => {
                writer
                    .heap
                    .scan(&source, self.keyed_writer_ring(writer)?, cursor, &mut each)?;
            }
            KeyedEngine::Reader(reader) => self.with_keyed_read(reader, |keyed, ring| {
                keyed.scan(&source, ring, cursor, &mut each)
            })?,
        }
        Ok(visited)
    }
}
