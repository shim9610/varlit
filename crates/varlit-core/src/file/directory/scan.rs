// Scanning and verifying every record, record counts, index entries and key
// tails.

// Included by `directory.rs`, whose module it shares.

impl VarlitFile {
    /// Every record's block identity and extent, in file order.
    ///
    /// **Each item is fallible, and the iterator is lazy.** Producing an event
    /// means producing the index entry behind it, which is a read on a store
    /// that does not keep them all in memory; the two ways to hide that are to
    /// materialize the whole scan into a `Vec` first — the eager load this
    /// exists not to do — or to swallow a read error as an early `None`, which
    /// would report a truncated file as a short one. So the `Result` is here,
    /// on each item, and nothing is read until the item is asked for.
    /// **One item, and it is the refusal**, when this handle keeps no directory.
    /// `scan` returns an iterator rather than a `Result`, so there is nowhere
    /// else to put it — and an empty iterator would say "no records", which is
    /// the answer a directory-less handle must never give.
    pub fn scan(&self) -> impl Iterator<Item = Result<BlockEvent>> + '_ {
        // The list is built on the first `next`, so a failure to build it is
        // the first item rather than an empty iterator.
        let mut pending = Some(());
        let mut list = None;
        let mut at = 0usize;
        std::iter::from_fn(move || {
            if pending.take().is_some() {
                match self.resident_directory("scan") {
                    Ok(built) => list = Some(built),
                    Err(error) => return Some(Err(error)),
                }
            }
            let records = list.as_ref()?;
            if at >= records.len() {
                return None;
            }
            let entry = records.record_at(at);
            at += 1;
            Some(entry.map(|entry| BlockEvent::from(&entry)))
        })
    }

    fn scan_in<D: RecordDirectory + ?Sized>(
        dir: &D,
    ) -> impl Iterator<Item = Result<BlockEvent>> + '_ {
        directory_records(dir).map(|entry| entry.map(|entry| BlockEvent::from(&entry)))
    }

    /// Verifies every record's stored checksum against its bytes.
    ///
    /// Available on demand so that choosing
    /// [`IntegrityVerification::OnDemand`] defers the announcement
    /// [`IntegrityVerification::AtOpen`] makes while opening, rather than
    /// losing it. Reads every payload, so it costs a full pass over the file;
    /// that cost is the reason it is not the default at open.
    ///
    /// **What "every record" covers.** Two passes, because two things hold the
    /// records: the resident index, and — for a block declared
    /// `resident: false` — that block's footer chain, which is the only way
    /// back to records the index deliberately does not mirror
    /// ([`Self::block_chain`]). The chain pass used to be missing, so a
    /// non-resident block's records were silently omitted; a file whose only
    /// appends were non-resident reported `Ok(0)`, indistinguishable from an
    /// empty file. Both passes call the same `read_payload_snapshot` the read
    /// path calls, so there is still exactly one verification in the crate.
    ///
    /// This is *not* bit-for-bit what `AtOpen` does. `AtOpen` verifies every
    /// physical record as scan frames it, including records after the commit
    /// boundary that this handle excludes; this pass answers for the records
    /// the handle can see.
    ///
    /// **Bounded by the snapshot.** The chain pass reads through the same
    /// snapshot as every other read on this handle, and a read-only handle
    /// sizes that snapshot from the last *resident* record. Under a commit
    /// policy that leaves no resident record after the block's newest one —
    /// [`CommitPolicy::None`], which is what a format declaring no commit
    /// policy gets — the walk therefore reports
    /// [`Error::SnapshotRangeOutOfBounds`] rather than a clean verdict over
    /// bytes it never read. That is the refusal [`Self::block_chain`] already
    /// gives on the same handle: such a block is unreachable read-only in that
    /// configuration, and only `verify_all`'s `Ok` said otherwise. A read-write
    /// handle sizes the snapshot from the file and is unaffected, as is any
    /// policy that ends the file with a resident record
    /// (`transaction_marker`). Measured, 12 non-resident records under
    /// `CommitPolicy::None`: read-write `Ok(12)`, read-only
    /// `Err(SnapshotRangeOutOfBounds { offset: 1347, len: 32, snapshot_len: 27 })`.
    ///
    /// Takes `&self` and reads positionally within the owning thread.
    /// One entry and one payload are materialised
    /// at a time; nothing enters the resident index.
    ///
    /// Returns the number of records verified. A mismatch is
    /// [`Error::ChecksumMismatch`] naming the offending record's offset.
    pub fn verify_all(&self) -> Result<usize> {
        self.verify_all_with_progress(crate::scan_control::silent_scan_options(), |_| {})
    }

    /// [`verify_all`](Self::verify_all), reporting progress to `observer`
    /// and stopping when `scan`'s cancellation token is cancelled.
    ///
    /// `observer` sees a `Started` report, `Running` reports at the cadence
    /// `scan` sets, and a `Complete` report before the count is returned.
    /// `current_offset` advances through the resident records in file order;
    /// the records of a `resident: false` block, verified afterwards through
    /// their chain, add to `records` without moving it. A cancelled pass
    /// returns [`Error::ScanCancelled`] with the progress made; it changes
    /// nothing, and a later call starts again from the first record.
    ///
    /// Allocates nothing: the progress bookkeeping is on the stack and the
    /// records are checked in the handle's own scratch.
    pub fn verify_all_with_progress<F>(
        &self,
        scan: crate::ScanOptions<'_>,
        mut observer: F,
    ) -> Result<usize>
    where
        F: FnMut(crate::ScanProgress),
    {
        let (start, end) = self.verify_span()?;
        let mut progress = crate::scan_control::ScanProgressDriver::new(scan, start, end);
        progress
            .start(&mut observer)
            .map_err(crate::scan_control::cancelled_error)?;
        let verified = if self.spec.integrity_policy == IntegrityPolicy::None {
            0
        } else if self.index.kept().is_some() {
            self.verify_all_in(
                &self.resident_directory("verify_all")?,
                &mut progress,
                &mut observer,
            )?
        } else {
            self.verify_all_paged(&mut progress, &mut observer)?
        };
        // A region's walk must find exactly the records its tail entries
        // count: the count is read in place, where no checksum covers it.
        if self.has_log_region() && self.log.is_some() && verified != self.index.len() {
            return Err(Error::InvalidCanonicalEncoding(
                "log region walk does not find the records its tail entry names",
            ));
        }
        progress
            .complete(&mut observer)
            .map_err(crate::scan_control::cancelled_error)?;
        Ok(verified)
    }

    fn verify_all_paged<F>(
        &self,
        progress: &mut crate::scan_control::ScanProgressDriver<'_>,
        observer: &mut F,
    ) -> Result<usize>
    where
        F: FnMut(crate::ScanProgress),
    {
        // No kept list: walk the file once with the read window, so a small
        // record is checked from the bytes framing it already read instead of
        // with a read of its own.
        let mut verified = 0usize;
        {
            let mut payload = ScratchLoan::new(&self.record_cache);
            let spec = self.spec.with_strict_read_validation();
            let mut from = None;
            loop {
                let page = self.fill_page(from, None, 4096, |_, entry, whole| {
                    let checked = match whole {
                        Some(whole) => entry
                            .payload_from_whole(spec, &self.snapshot, whole)?
                            .is_some(),
                        None => false,
                    };
                    if !checked {
                        self.verify_one(entry, &mut payload)?;
                    }
                    progress
                        .record_completed(self.verify_reached(progress, entry)?, observer)
                        .map_err(crate::scan_control::cancelled_error)?;
                    Ok(true)
                })?;
                verified += page.filled;
                match page.next {
                    Some(next) => from = Some(next),
                    None => break,
                }
            }
        }
        Ok(verified + self.verify_non_resident(progress, observer)?)
    }

    /// [`verify_all`](Self::verify_all) against a caller-supplied directory.
    fn verify_all_in_directory<D: RecordDirectory + ?Sized>(&self, dir: &D) -> Result<usize> {
        if self.spec.integrity_policy == IntegrityPolicy::None {
            return Ok(0);
        }
        let (start, end) = self.verify_span()?;
        let mut progress = crate::scan_control::ScanProgressDriver::new(
            crate::scan_control::silent_scan_options(),
            start,
            end,
        );
        self.verify_all_in(dir, &mut progress, &mut |_| {})
    }

    fn verify_all_in<D: RecordDirectory + ?Sized, F>(
        &self,
        dir: &D,
        progress: &mut crate::scan_control::ScanProgressDriver<'_>,
        observer: &mut F,
    ) -> Result<usize>
    where
        F: FnMut(crate::ScanProgress),
    {
        let mut verified = 0usize;
        // The bytes are read to check their checksum and then dropped, so one
        // buffer serves the whole pass. This was an allocation per record.
        let mut payload = ScratchLoan::new(&self.record_cache);
        for entry in directory_records(dir) {
            let entry = entry?;
            self.verify_one(&entry, &mut payload)?;
            verified += 1;
            progress
                .record_completed(self.verify_reached(progress, &entry)?, observer)
                .map_err(crate::scan_control::cancelled_error)?;
        }
        drop(payload);
        Ok(verified + self.verify_non_resident(progress, observer)?)
    }

    /// Where a verify pass's progress starts and ends, as offsets: the
    /// append log or shared region, or in a file whose blocks have log
    /// regions of their own, the bytes of every region together from 0.
    fn verify_span(&self) -> Result<(u64, u64)> {
        if self.snapshot.has_own_regions() {
            let total = (0..self.snapshot.regions())
                .map(|region| self.snapshot.region_end(region))
                .fold(0u64, u64::saturating_add);
            return Ok((0, total));
        }
        Ok((
            append_log_start_for_file(self)?.min(self.snapshot.len()),
            self.snapshot.len(),
        ))
    }

    /// The progress a verify pass has made once `entry` is checked: where
    /// it ends, or in a file whose blocks have log regions of their own, the
    /// bytes checked so far and its own.
    fn verify_reached(
        &self,
        progress: &crate::scan_control::ScanProgressDriver<'_>,
        entry: &RecordIndexEntry,
    ) -> Result<u64> {
        let end = entry.checked_physical_end()?;
        if self.snapshot.has_own_regions() {
            return Ok(progress
                .current_offset()
                .saturating_add(end - entry.record_offset));
        }
        Ok(end)
    }

    /// The non-resident blocks' records, which no walk of the resident
    /// records lists.
    fn verify_non_resident<F>(
        &self,
        progress: &mut crate::scan_control::ScanProgressDriver<'_>,
        observer: &mut F,
    ) -> Result<usize>
    where
        F: FnMut(crate::ScanProgress),
    {
        let mut verified = 0usize;
        let mut payload = ScratchLoan::new(&self.record_cache);
        // A non-resident block's records are never in `self.index` (a
        // descriptor may only name a declared user block, and only ids below
        // `RESERVED_BLOCK_ID_START` can be declared), so this adds to the pass
        // above and cannot double-count it.
        for descriptor in self.spec.block_residency {
            if descriptor.resident {
                continue;
            }
            // `FormatSpec::validate` refuses a non-resident block without
            // `block_offset_chain`, so this cannot be the refusal `block_chain`
            // raises for a format that has no chain; it is propagated rather
            // than asserted away.
            for entry in self.block_chain(descriptor.block_id)? {
                let entry = entry?;
                self.verify_one(&entry, &mut payload)?;
                verified += 1;
                // A chain is walked newest first, so these records do not
                // advance the offset the resident pass reached.
                progress
                    .record_completed(progress.current_offset(), observer)
                    .map_err(crate::scan_control::cancelled_error)?;
            }
        }
        Ok(verified)
    }

    /// One record of [`verify_all`](Self::verify_all).
    ///
    /// A record that fits the handle's scratch is read and checked there by
    /// `read_payload_snapshot_into`, the same check the read path performs. A
    /// longer one is checked by streaming it, so the scratch, which the handle
    /// sized when it opened, never grows to the largest record in the file.
    fn verify_one(&self, entry: &RecordIndexEntry, payload: &mut Vec<u8>) -> Result<()> {
        // The same up-front checks `read_payload_snapshot_into` makes.
        let spec = self.spec.with_strict_read_validation();
        spec.read_limits
            .check(ReadLimitKey::RecordPayloadLen, entry.payload_len)?;
        entry.validate_payload_extent(self.snapshot.end_for(entry.record_offset))?;
        // A record of at most a page is read whole onto the stack and checked
        // there, as the read path does, without copying its payload anywhere.
        const WHOLE: usize = 4096;
        if let Some(whole) = entry.whole_record_len().filter(|len| *len <= WHOLE) {
            let mut bytes = [0u8; WHOLE];
            self.snapshot
                .read_exact_at(entry.record_offset, &mut bytes[..whole])?;
            let header_len = crate::width::index(entry.payload_offset - entry.record_offset)?;
            let payload_end = header_len + crate::width::index(entry.payload_len)?;
            let footer = match entry.footer_offset {
                Some(at) => {
                    let at = crate::width::index(at - entry.record_offset)?;
                    &bytes[at..at + crate::width::small(RECORD_FOOTER_LEN)]
                }
                None => &[][..],
            };
            return entry.verify_record_bytes(
                spec,
                &bytes[..header_len],
                &bytes[header_len..payload_end],
                footer,
            );
        }
        if crate::width::index(entry.payload_len)? <= payload.capacity() {
            return entry.read_payload_snapshot_into(spec, &self.snapshot, payload);
        }
        entry.verify_snapshot_streamed(spec, &self.snapshot)
    }

    /// How many records the resident directory holds — the positions
    /// `mmap_payload_range` (with the `mmap` feature) and the
    /// index views address. Copies nothing.
    ///
    /// A lazily opened handle keeps no directory and is refused by name.
    pub fn record_count(&self) -> Result<usize> {
        match self.index.whole_file_count() {
            Some(count) => Ok(count),
            None => Ok(self.resident_directory("record_count")?.len()),
        }
    }

    /// Writes the first records' index entries into `out`, in file order, and
    /// says where to continue.
    ///
    /// The buffer is the caller's and its length is the page size: this
    /// allocates nothing and holds nothing, so neither the handle nor the call
    /// grows with the file. It walks the records from the start of the append
    /// log — a header (and footer) read per record — until `out` is full or the
    /// file ends; [`index_entries_from`](Self::index_entries_from) continues
    /// from [`Page::next`]. Every handle answers it, including one that keeps
    /// no directory.
    ///
    /// The entries are the ones an open scan indexes: non-resident blocks are
    /// framed and skipped. An empty `out` is refused, since it could never
    /// make progress.
    pub fn index_entries(&self, out: &mut [RecordIndexEntry]) -> Result<Page> {
        self.index_entries_page(None, out)
    }

    /// The page of index entries that starts at `from`; see
    /// [`index_entries`](Self::index_entries).
    pub fn index_entries_from(
        &self,
        from: PageCursor,
        out: &mut [RecordIndexEntry],
    ) -> Result<Page> {
        self.index_entries_page(Some(from), out)
    }

    fn index_entries_page(
        &self,
        from: Option<PageCursor>,
        out: &mut [RecordIndexEntry],
    ) -> Result<Page> {
        self.fill_page(from, None, out.len(), |filled, entry, _| {
            out[filled] = entry.clone();
            Ok(true)
        })
    }

    /// Walks from `from` and offers each resident record to `store` until it
    /// has accepted `capacity` of them or the file ends. `store` returns
    /// whether it kept the record in slot `filled`.
    /// `block`, when a page lists one block's records alone: a block with
    /// a log region of its own is then walked in that region alone.
    fn fill_page(
        &self,
        from: Option<PageCursor>,
        block: Option<u32>,
        capacity: usize,
        mut store: impl FnMut(usize, &RecordIndexEntry, Option<&[u8]>) -> Result<bool>,
    ) -> Result<Page> {
        if capacity == 0 {
            return Err(Error::BufferTooSmall {
                resource: "page",
                required: 1,
                provided: 0,
            });
        }
        // The walk never stores into this; it is the map's required buffer.
        let mut unused = Vec::new();
        let window = lend_window(&self.record_cache)?;
        let mut walk = RecordMap::new_page(self, &mut unused, from, window)?;
        if let Some(block) = block {
            walk.only_block(block);
        }
        let mut filled = 0;
        let mut complete = false;
        let mut stored = Ok(());
        while filled < capacity {
            match walk.frame() {
                Ok(Some(entry)) => match store(filled, &entry, walk.buffered_record(&entry)) {
                    Ok(true) => filled += 1,
                    Ok(false) => {}
                    Err(error) => {
                        stored = Err(error);
                        break;
                    }
                },
                Ok(None) => {
                    complete = true;
                    break;
                }
                Err(error) => {
                    stored = Err(error);
                    break;
                }
            }
        }
        let next = if complete { None } else { walk.page_cursor() };
        let resume = walk.resume_cursor();
        return_window(&self.record_cache, walk.into_window());
        stored?;
        Ok(Page {
            filled,
            next,
            resume,
        })
    }

    /// Fills the caller's buffer with the record index.
    ///
    /// `out` is cleared and then extended. Sufficient capacity is reused;
    /// a larger index may grow the buffer. This is not a fixed-capacity API.
    ///
    /// The copy is charged against `ReadLimitKey::IndexBytes`, like the index
    /// it copies.
    pub fn index_entries_into(&self, out: &mut Vec<RecordIndexEntry>) -> Result<()> {
        self.index_entries_into_in(&self.resident_directory("index_entries")?, out)
    }

    /// Visits the retained directory without copying it into an owned result.
    pub(crate) fn record_entries(&self) -> Result<RecordList<'_>> {
        self.resident_directory("record_entries")
    }

    fn index_entries_into_in<D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        out: &mut Vec<RecordIndexEntry>,
    ) -> Result<()> {
        out.clear();
        let count = dir.record_count();
        let requested = index_bytes_for_count(count)?;
        self.spec
            .read_limits
            .check(ReadLimitKey::IndexBytes, requested)?;
        out.try_reserve(count)
            .map_err(|_| Error::AllocationFailed {
                resource: "index entry snapshot",
                requested,
            })?;
        for entry in directory_records(dir) {
            out.push(entry?);
        }
        Ok(())
    }

    /// Builds the per-key tail offsets for `T` from the resident index.
    ///
    /// every entry this admits is charged to
    /// [`crate::ReadLimits::max_keyed_tail_bytes`] *before* the memory is taken, so
    /// the configured ceiling bounds the **peak** of the build and not merely
    /// what is retained afterwards.
    ///
    /// This is the entry point `VarlitFile::keyed_tail_map` uses to seed the
    /// resident keyed-tail cache - the cache the generic keyed API maintains
    /// and the one the generated keyed writers prime at construction through
    /// `VarlitFile::prime_keyed_tails`. Before
    /// this charge existed, both were guarded by `try_reserve` alone: a file
    /// with `N` distinct keys forced an `N`-entry resident map whatever the
    /// configured ceiling said, and `max_keyed_tail_bytes` - including
    /// `UNTRUSTED`'s 256 MiB - only refused *further* growth within the
    /// session.
    ///
    /// The charged value is the structural peak of this function, which is
    /// larger than the map it returns: the build keeps a transient
    /// `(MergeOrder, u64)` per key so it can resolve the winning record, and
    /// that map is still alive when the returned map is reserved. The charge
    /// is therefore `n * size_of::<(T::Key, (MergeOrder, u64))>()` while the
    /// transient map grows to `n`, and the sum of both maps' inline storage at
    /// the final reservation. Opening a file consequently charges more than
    /// the steady-state map costs; the charge is a conservative model of what
    /// is actually allocated, not of what survives.
    ///
    /// This build can only account for inline storage, because the map it
    /// returns holds `T::Key` rather than a canonical byte payload; heap owned
    /// by a `T::Key` is not charged here. The *retained* cache this seeds is
    /// byte-keyed, and its charge does include the key payload heap it owns
    /// (see `KeyedTailMap::charge_for`).
    /// **This allocates.**
    /// [`key_tail_offsets_into`](Self::key_tail_offsets_into) takes the
    /// caller's map instead.
    pub fn key_tail_offsets<T>(&self) -> Result<HashMap<T::Key, u64>>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        let mut offsets = HashMap::new();
        self.key_tail_offsets_into::<T>(&mut offsets)?;
        Ok(offsets)
    }

    /// Fills the caller's map with the newest record offset per key.
    ///
    /// `out` is cleared and then filled. As with
    /// [`materialized_keyed_blocks_into`](Self::materialized_keyed_blocks_into),
    /// the transient ordering map stays this crate's — it carries a
    /// `MergeOrder` the caller has no use for — so this removes the second map
    /// of `distinct keys`, not the first. The `KeyedTailBytes` charge below
    /// still accounts for both being alive at once, unchanged.
    /// # Without a resident directory
    ///
    /// A lazy handle keeps none, so this used to be one of the entry points it
    /// simply could not serve — and because a generated writer primes one keyed
    /// tail map per keyed block at construction, that refusal arrived before
    /// the caller had done anything at all.
    ///
    /// The chains hold the answer. `prev_same_block_offset` links each record
    /// to the previous record of its block, so walking one block's chain
    /// newest-first reaches every record of that block, reading nothing else in
    /// the file. `keyed_chain_directory` collects those records and the
    /// tombstones into file order and hands them to the same builder the
    /// resident path uses, so the two produce the same map by construction
    /// rather than by two implementations agreeing.
    pub fn key_tail_offsets_into<T>(&self, out: &mut HashMap<T::Key, u64>) -> Result<()>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        if let Some(dir) = self.index.kept() {
            return self.key_tail_offsets_into_in::<T, _>(&dir, out);
        }
        // The chains reach exactly the records that move a keyed tail. A
        // format without them still answers, by walking the file.
        if self.spec.index_policy.block_offset_chain {
            let chained = self.keyed_chain_directory(T::ID, "key_tail_offsets")?;
            return self.key_tail_offsets_into_in::<T, _>(&chained, out);
        }
        self.key_tail_offsets_into_in::<T, _>(&self.resident_directory("key_tail_offsets")?, out)
    }

    /// The records that can move `block_id`'s keyed tails, in file order.
    ///
    /// Two chains, because two block ids move a keyed tail: the block itself,
    /// and [`TOMBSTONE_BLOCK_ID`], whose records may name any keyed block's
    /// key. The tombstone chain is shared by every keyed block, so it is not
    /// filtered here — the builder decodes each one against `T` exactly as it
    /// does on the resident path.
    ///
    /// # Why file order matters
    ///
    /// The builder breaks sequence ties with the record's *position in the
    /// directory* (`MergeOrder::for_record`). A chain yields records
    /// newest-first with no position at all, so the sort is what makes the two
    /// paths agree: records are appended at strictly increasing offsets and
    /// directory position is append order, so sorting by offset reconstructs
    /// exactly the ordinals the resident path would have used.
    ///
    /// # What this is bounded by
    ///
    /// The records of one keyed block plus the tombstones — not the file. That
    /// is the whole point, and it is why this may be materialised at all: the
    /// keyed blocks a format declares are the small ones by design, and
    /// [`BlockChain`] already charges its walk against `ReadLimitKey::Records`.
    fn keyed_chain_directory(
        &self,
        block_id: u32,
        operation: &'static str,
    ) -> Result<Vec<RecordIndexEntry>> {
        if !self.spec.index_policy.block_offset_chain {
            // Without the block chain there is no second route to these
            // records, so the refusal the caller would have had stands.
            return Err(Error::NoResidentDirectory { operation });
        }
        let mut records = Vec::new();
        for id in [block_id, TOMBSTONE_BLOCK_ID] {
            for entry in self.block_chain(id)? {
                let entry = entry?;
                let requested = index_bytes_for_count(records.len().saturating_add(1))?;
                self.spec
                    .read_limits
                    .check(ReadLimitKey::IndexBytes, requested)?;
                records
                    .try_reserve(1)
                    .map_err(|_| Error::AllocationFailed {
                        resource: "keyed chain directory",
                        requested,
                    })?;
                records.push(entry);
            }
        }
        records.sort_unstable_by_key(|entry| entry.record_offset);
        Ok(records)
    }

    fn key_tail_offsets_into_in<T, D: RecordDirectory + ?Sized>(
        &self,
        dir: &D,
        out: &mut HashMap<T::Key, u64>,
    ) -> Result<()>
    where
        T: VarlitKeyedBlock,
        T::Key: Eq + Hash,
    {
        // compile-time keyedness contract (also covers the
        // VarlitReader/VarlitWriter key_tail_offsets wrappers); registration is
        // the runtime backstop.
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let mut tails: HashMap<T::Key, (MergeOrder, u64)> = HashMap::new();
        let mut budget = MaterializationBudget::new(self.spec);
        // One payload buffer for the whole walk, not one per record.
        let mut payload = ScratchLoan::new(&self.record_cache);
        let mut reused: Option<T> = None;
        for record_ordinal in 0..dir.record_count() {
            // Only two block ids can move `T`'s tail: `T` itself, and a
            // tombstone, which may name one of `T`'s keys. When the directory
            // can say which a record is without building the entry, every
            // other record is skipped here — before `record_at`, which for the
            // resident index is a positional read of that record's header.
            //
            // This is what makes a generated writer's construction affordable.
            // It primes one map per keyed block, so a format with four of them
            // read every record header four times to keep four small maps. The
            // walk is still O(records); what it no longer does is read them.
            //
            // `record_ordinal` stays the position in the directory rather than
            // a count of what survived the filter, because `MergeOrder` uses it
            // to break ties between records that share a sequence.
            if directory_skips(dir, record_ordinal, &[T::ID, TOMBSTONE_BLOCK_ID]) {
                continue;
            }
            let entry = dir.record_at(record_ordinal)?;
            // One record's materialization at a time (see
            // `MaterializationBudget`). Every decoded block is dropped once its
            // key is taken, so the peak here is one payload however many
            // records the block has; what the build retains is keys and
            // offsets, and those are charged to `max_keyed_tail_bytes` below.
            //
            // This is on the *write* path — `push_keyed` seeds the tail cache
            // from here — so a budget that drained across the walk could refuse
            // the first append to an undamaged file whose records for `T` total
            // more than `max_materialized_bytes` (`STANDARD`: 1 GiB).
            budget.reset();
            let order = MergeOrder::for_record(0, entry.sequence, record_ordinal);
            match entry.block_id {
                id if id == T::ID => {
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
                    if tails.get(&key).is_none_or(|(old, _)| order >= *old) {
                        let requested = allocation_bytes::<(T::Key, (MergeOrder, u64))>(
                            tails.len().saturating_add(1),
                            "key tail offsets",
                        )?;
                        // charge the growth before it is taken, so a
                        // file whose distinct key count alone exceeds the
                        // configured ceiling is refused during the build
                        // rather than after the whole map is resident.
                        self.spec
                            .read_limits
                            .check(ReadLimitKey::KeyedTailBytes, requested)?;
                        tails.try_reserve(1).map_err(|_| Error::AllocationFailed {
                            resource: "key tail offsets",
                            requested,
                        })?;
                        tails.insert(key, (order, entry.record_offset));
                    }
                }
                TOMBSTONE_BLOCK_ID => {
                    let logical_len =
                        entry.logical_payload_len_snapshot(self.spec, &self.snapshot)?;
                    budget.consume(logical_len)?;
                    entry.read_payload_snapshot_into(self.spec, &self.snapshot, &mut payload)?;
                    if let Some(key) =
                        decode_internal_key_payload::<T>(self.spec.endian, &payload, &mut budget)?
                        && tails.get(&key).is_none_or(|(old, _)| order >= *old)
                    {
                        let requested = allocation_bytes::<(T::Key, (MergeOrder, u64))>(
                            tails.len().saturating_add(1),
                            "key tail offsets",
                        )?;
                        // charge the growth before it is taken, so a
                        // file whose distinct key count alone exceeds the
                        // configured ceiling is refused during the build
                        // rather than after the whole map is resident.
                        self.spec
                            .read_limits
                            .check(ReadLimitKey::KeyedTailBytes, requested)?;
                        tails.try_reserve(1).map_err(|_| Error::AllocationFailed {
                            resource: "key tail offsets",
                            requested,
                        })?;
                        tails.insert(key, (order, entry.record_offset));
                    }
                }
                _ => {}
            }
        }
        let requested = allocation_bytes::<(T::Key, u64)>(tails.len(), "key tail offsets")?;
        // the transient ordering map is still alive while the
        // returned map is reserved, so the peak charged here is the sum of
        // both.
        let peak =
            allocation_bytes::<(T::Key, (MergeOrder, u64))>(tails.len(), "key tail offsets")?
                .checked_add(requested)
                .ok_or(Error::AllocationFailed {
                    resource: "key tail offsets",
                    requested: u64::MAX,
                })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::KeyedTailBytes, peak)?;
        out.clear();
        out.try_reserve(tails.len())
            .map_err(|_| Error::AllocationFailed {
                resource: "key tail offsets",
                requested,
            })?;
        out.extend(tails.into_iter().map(|(key, (_, offset))| (key, offset)));
        Ok(())
    }
}
