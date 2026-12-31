// Checkpoints of a [`RingStore`]: copying published frames into place and
// raising the mark, so the ring has room again.

// Included by `ring_store.rs`, whose module it shares.

impl RingStore {
    /// The fewest, oldest published generations whose checkpoint leaves
    /// room for a frame of `need` bytes and half the ring, or that took the
    /// bytes a bounded checkpoint puts in place: the newest of
    /// them and where its frames end.
    fn checkpoint_choice(&mut self, store: &mut dyn TileStore, need: u64) -> Result<(u64, u64)> {
        let header = self.header;
        // Which generations to put in place: the fewest, oldest ones that
        // leave room. Readers whose snapshots are newer keep reading them.
        let area = self.ring.area();
        let ring = self.ring;
        let cursor = self.cursor;
        let bound = self.checkpoint_bytes.unwrap_or(u64::MAX);
        let mut chosen: Option<(u64, u64)> = None;
        let mut last: Option<(u64, u64)> = None;
        wal::scan_commits(
            store,
            ring,
            header.rule,
            header.tail,
            header.checkpointed + 1,
            header.published,
            &mut self.scratch,
            &mut |_, event| {
                if let ScanEvent::Committed(generation, end) = event {
                    last = Some((generation, end));
                    if chosen.is_none() {
                        // The largest frame that fits once frames before
                        // `end` are gone, by the rule `place` then applies.
                        // Free half the ring at least, not just this frame's
                        // room: a ring kept just full would checkpoint (two
                        // more syncs) on every publish. A declared bound
                        // asks for just that, in its own steps.
                        let (at_cursor, at_start) = ring.room(end, cursor);
                        let free_total = area - ring.used(end, cursor);
                        let enough =
                            free_total >= area / 2 || ring.used(header.tail, end) >= bound;
                        if (at_cursor.max(at_start) >= need && enough)
                            || end == cursor
                        {
                            chosen = Some((generation, end));
                        }
                    }
                }
                Ok(())
            },
        )?;
        let Some(last) = last else {
            return Err(Error::InvalidMatrixLayout);
        };
        if last.0 != header.published {
            return Err(Error::InvalidMatrixLayout);
        }
        Ok(chosen.unwrap_or(last))
    }

    /// Puts the oldest published generations in place until at least `need`
    /// contiguous ring bytes are free, and half the ring or what
    /// [`Self::set_checkpoint_bytes`] set; or all of them when
    /// `need` is `u64::MAX`. Ranges stream from the ring and from indexes
    /// through the copy buffer; a range a newer generation of the same
    /// checkpoint rewrites whole is skipped.
    pub(crate) fn checkpoint(&mut self, store: &mut dyn TileStore, need: u64) -> Result<()> {
        // A checkpoint still settling finishes first: this one starts from
        // its header.
        self.settle(store)?;
        // The copy buffer is about to coalesce the checkpoint's writes.
        self.write_held(store)?;
        let header = self.header;
        if header.published == header.checkpointed {
            return Ok(());
        }
        // Everything published: the header says where it ends, so the ring
        // is read once, to copy it.
        let (target, new_tail) = if need == u64::MAX {
            (header.published, header.head)
        } else {
            self.checkpoint_choice(store, need)?
        };
        self.copy_in_place(store, target, new_tail)?;
        self.barrier(store)?;

        let mut done = self.header;
        done.checkpointed = target;
        done.reclaimed = target;
        done.tail = new_tail;
        done.tail_gen = target + 1;
        // In both slots, and durable, before the old space is reused, or a
        // crash could leave a header pointing at overwritten frames.
        self.write_header(store, done)?;
        self.write_header(store, self.header)?;
        self.barrier(store)?;
        self.stats.checkpoints += 1;
        self.drop_in_place(target)
    }

    /// Puts the oldest published generations in place, as
    /// [`Self::checkpoint`] does, until the frames of those left take at most
    /// `keep` bytes of the ring (`0`: every one), but none that a power loss
    /// could still hide (see [`Self::copy_in_place`]): the newest one or two
    /// stay in the ring for the next checkpoint. It pays no barrier of its
    /// own: it settles on the barriers of the publications that follow (see
    /// [`Settling`]). Until it settles, the ring space it frees is not
    /// reused; a frame that needs it settles it at once. Nothing to do while
    /// an earlier one settles.
    pub(crate) fn checkpoint_lazily(&mut self, store: &mut dyn TileStore, keep: u64) -> Result<()> {
        if self.settling.is_some() || self.header.published == self.header.checkpointed {
            return Ok(());
        }
        let named = self.named;
        if named.0 <= self.header.checkpointed {
            return Ok(());
        }
        self.write_held(store)?;
        let before = self.header;
        let (target, tail) = if keep == 0 {
            named
        } else {
            let oldest = self.oldest_leaving(store, keep)?;
            if oldest.0 <= named.0 { oldest } else { named }
        };
        self.copy_in_place(store, target, tail)?;
        self.settling = Some(Settling {
            stage: Settle::Copied,
            target,
            tail,
            before,
        });
        self.stats.checkpoints += 1;
        Ok(())
    }

    /// The newest published generation whose checkpoint leaves at most
    /// `keep` ring bytes of frames after it, and where its frames end: the
    /// fewest, oldest generations that do.
    fn oldest_leaving(&mut self, store: &mut dyn TileStore, keep: u64) -> Result<(u64, u64)> {
        let header = self.header;
        let ring = self.ring;
        let mut chosen: Option<(u64, u64)> = None;
        wal::scan_commits(
            store,
            ring,
            header.rule,
            header.tail,
            header.checkpointed + 1,
            header.published,
            &mut self.scratch,
            &mut |_, event| {
                if let ScanEvent::Committed(generation, end) = event
                    && chosen.is_none()
                    && ring.used(end, header.head) <= keep
                {
                    chosen = Some((generation, end));
                }
                Ok(())
            },
        )?;
        Ok(chosen.unwrap_or((header.published, header.head)))
    }

    /// Finishes a settling checkpoint now: a barrier for its pages, its
    /// header, a barrier for the header.
    pub(super) fn settle(&mut self, store: &mut dyn TileStore) -> Result<()> {
        while let Some(settling) = self.settling {
            match settling.stage {
                Settle::Copied => self.barrier(store)?,
                Settle::Durable => self.write_header(store, self.header)?,
                Settle::Written => {
                    if !self.both_slots_past(settling.target) {
                        self.write_header(store, self.header)?;
                    }
                    self.barrier(store)?;
                }
            }
        }
        Ok(())
    }

    /// What the header slots are known to hold when a writer opens: the one
    /// `header` was read from, and nothing of the other.
    fn slots_at_open(header: RingHeader) -> [RingHeader; 2] {
        let unknown = RingHeader {
            checkpointed: 0,
            published: 0,
            ..header
        };
        if header.seq.is_multiple_of(2) {
            [header, unknown]
        } else {
            [unknown, header]
        }
    }

    /// Whether both header slots record a checkpoint of `target` or a later
    /// one.
    fn both_slots_past(&self, target: u64) -> bool {
        self.slots.iter().all(|slot| slot.checkpointed >= target)
    }

    /// A barrier: everything written before it is durable. A settling
    /// checkpoint moves on with it.
    pub(super) fn barrier(&mut self, store: &mut dyn TileStore) -> Result<()> {
        let len = self.space.requires;
        store.sync()?;
        self.durable = self.durable.max(len);
        self.stats.barriers += 1;
        let [even, odd] = self.slots;
        let older = if even.published <= odd.published {
            even
        } else {
            odd
        };
        self.named = (older.published, older.head);
        let past = self
            .settling
            .is_some_and(|settling| self.both_slots_past(settling.target));
        if let Some(settling) = &mut self.settling {
            match settling.stage {
                Settle::Copied => settling.stage = Settle::Durable,
                Settle::Durable => {}
                // One slot still holds a header from before the checkpoint:
                // what it guards stays until the next header replaces it.
                Settle::Written if !past => {}
                Settle::Written => {
                    let target = settling.target;
                    self.settling = None;
                    self.drop_in_place(target)?;
                }
            }
        }
        Ok(())
    }

    /// Forgets the ranges and indexes of generations up to `target`, all in
    /// place and durably checkpointed.
    fn drop_in_place(&mut self, target: u64) -> Result<()> {
        let cache = self
            .cache
            .get_mut()
            .map_err(|_| Error::InvalidMatrixLayout)?;
        self.layers.drop_in_place(target, cache);
        Ok(())
    }

    /// Raises the mark to `target`, then copies the published generations
    /// up to it, whose frames end at `new_tail`, to their places. The copies
    /// are not made durable.
    ///
    /// A header that names `target` is durable before the first copy, in both
    /// slots. A reader opened after a power loss shows what the header names
    /// and repairs nothing: under an older header it would read these copies
    /// as values of the generation before. A checkpoint of generations named
    /// at the last barrier pays nothing for it, another one barrier.
    fn copy_in_place(
        &mut self,
        store: &mut dyn TileStore,
        target: u64,
        new_tail: u64,
    ) -> Result<()> {
        let header = self.header;
        let ring = self.ring;
        // Readers must see the mark before anything in place changes.
        let mut marked = self.header;
        marked.mark = marked.mark.max(target);
        self.write_header(store, marked)?;
        if self.named.0 < target {
            self.barrier(store)?;
        }
        {
            let cache = self
                .cache
                .get_mut()
                .map_err(|_| Error::InvalidMatrixLayout)?;
            // Only ring ranges, newest per target in the overlay: with an
            // index layer the overlay is not the whole story, and every
            // range is copied, checked, in order.
            let dedup = self.layers.indexes().is_empty();
            let overlay = &self.layers.overlay;
            let mut out = Coalescer {
                buf: &mut self.copy,
                at: 0,
                len: 0,
                writes: 0,
            };
            let superseded = |generation: u64, at: u64, len: u32| {
                // A newer generation put in place by this same checkpoint
                // rewrites all of these bytes: copying them would be
                // overwritten in the same pass.
                overlay.get(at).is_some_and(|newest| {
                    newest.generation > generation
                        && newest.generation <= target
                        && newest.len >= len
                })
            };
            if dedup {
                // Only ring ranges, all published by this writer or checked
                // when it opened: one pass over the ring, in ring order
                // (generation after generation, so the newest bytes land
                // last), straight from the frames to their places.
                wal::copy_committed(
                    store,
                    ring,
                    header.tail,
                    new_tail,
                    &mut self.scratch,
                    &mut |generation, at, len| superseded(generation, at, len),
                    &mut |store, at, bytes| out.write(store, at, bytes),
                )?;
            } else {
                // In ring order: generation after generation, and within one its
                // ring ranges before its index, so the newest bytes land last.
                wal::scan(
                    store,
                    ring,
                    header.rule,
                    header.tail,
                    header.checkpointed + 1,
                    target,
                    &mut self.scratch,
                    &mut |store, event| match event {
                        ScanEvent::Entry(_, entry) => {
                            out.copy(store, entry.target, entry.at, u64::from(entry.len))
                        }
                        ScanEvent::Index(generation, root) => index::for_each(
                            cache,
                            Io::Write(store),
                            generation,
                            root,
                            &mut |io, target, at, len| match io {
                                Io::Write(store) => {
                                    out.copy(&mut **store, target, at, u64::from(len))
                                }
                                Io::Read(_) => Err(Error::InvalidMatrixLayout),
                            },
                        ),
                        ScanEvent::Committed(..) | ScanEvent::Check(..) => Ok(()),
                    },
                )?;
            }
            out.flush(store)?;
            self.stats.in_place_writes += out.writes;
        }
        Ok(())
    }

    /// Puts every published generation in place and empties the ring
    /// ([`crate::VarlitFile::checkpoint`]).
    pub(crate) fn checkpoint_all(&mut self, store: &mut dyn TileStore) -> Result<()> {
        self.checkpoint(store, u64::MAX)
    }

    /// Finds what the ring holds: every committed publication after the
    /// last checkpoint becomes this writer's overlay, as a reader's would be.
    /// Nothing is written in place, so a reader's snapshot stays readable
    /// across a writer reopen; frames of a publication that never committed
    /// are simply overwritten by the next one. The frames of a publication
    /// rejected here are made unreadable first, with a barrier
    /// ([`Self::retire_rejected`]).
    fn recover(&mut self, store: &mut dyn TileStore) -> Result<()> {
        let header = self.header;
        let mut end = self.adopt_published(store, u64::MAX)?;
        // The newest publication the header does not confirm may have been
        // cut short by the crash: bytes it wrote straight to the file are
        // checked against the CRCs its frames recorded, and a publication
        // whose bytes did not all arrive never happened.
        let mut rejected = None;
        if end.published > header.published.max(header.checkpointed)
            && !self.checks_hold(store, end.start, end.published)?
        {
            rejected = Some((end.published, end.head));
            end = self.adopt_published(store, end.published - 1)?;
        }
        // The frames are the authority on what was published; a header
        // written after them may not have reached the disk.
        let mut found = header;
        found.published = end.published.max(header.checkpointed);
        found.head = if end.published > header.checkpointed {
            end.head
        } else {
            header.tail
        };
        self.cursor = found.head;
        if found != header {
            self.write_header(store, found)?;
        }
        if let Some((generation, until)) = rejected {
            self.retire_rejected(store, found.head, until, generation)?;
        }
        Ok(())
    }

    /// Makes the frames of `generation`, a publication this recovery
    /// rejected, unreadable: the frames from ring offset `from`, where the
    /// publication before it ends, up to `until`, where its commit frame
    /// ends. Pays one barrier, and returns only once it is passed.
    ///
    /// Why: the publication was rejected because bytes it wrote in place do
    /// not match the checks its frames record. Its frames are whole, and
    /// stay in the ring until the next publication writes over them. A
    /// writer that wrote the same bytes at the same places (a log replayed
    /// from the same end, a page written again) and stopped before its own
    /// publication would leave the checks matching, and the recovery after
    /// it would adopt the rejected publication, the ranges it staged
    /// through the ring included, though no writer published it.
    ///
    /// How: the check each of its frames stores in its last four bytes is
    /// written over with its bitwise complement. A frame keeps its magic and
    /// header, and a scan that reaches it reads it whole and finds that its
    /// bytes no longer match its check, as for a torn frame, so it ends
    /// there; nothing of the format changes, and readers of every version see
    /// the ring end after the publication before. The complement is fixed by
    /// what the frame holds: its own bytes never match it again, whatever a
    /// later writer writes around them. Zeroing the magic, as earlier builds
    /// did, is not enough: a later writer that writes a frame of the same
    /// shape at the same place, and whose write a crash cuts after its
    /// header, restores the magic over the rejected frame's bytes, and
    /// brings the publication back. Every frame is retired, not only the
    /// first, so that no later frame of the rejected publication can follow
    /// frames a later writer leaves where the first ones were.
    ///
    /// Crash safety. The writes here are pending together until the
    /// barrier, and a crash keeps any of them, each whole or cut short:
    /// - none: the file is as this recovery found it, but for the ring
    ///   header it may have written, which names the publication before.
    ///   No handle wrote in place since (this open has not returned, and
    ///   only an open writer writes in place), so the next recovery reads
    ///   the same bytes against the same checks and rejects the publication
    ///   again;
    /// - any one, in whole or in part: every byte of the complement differs
    ///   from the byte it replaces, so a frame whose check was written over
    ///   in any part never matches its check again, whatever is written in
    ///   place later. Under a chained rule no frame of the publication can
    ///   be read past that frame: a frame of the generation follows only the
    ///   stored check of the frame before it, which only that frame's
    ///   writer computed over what it held. Under the rule of header
    ///   versions 1 and 2, whose frames are not chained, later frames of the
    ///   publication can still follow a frame another writer leaves in its
    ///   place (issue #111, `docs/known-limitations.md`).
    ///
    /// Order. The engine is handed to its owner only after the barrier, and
    /// in-place writes are made through it, so none can reach the disk
    /// before the rejection is durable. If the barrier fails the open
    /// fails, and nothing was written in place.
    ///
    /// A reader never comes here and writes nothing: it shows no generation
    /// past the one the ring header names, and a header names a generation
    /// only after the barrier of its publication, or after a writer's
    /// recovery adopted it. So a reader cannot show a rejected publication
    /// unless a writer's recovery adopts it, which this prevents.
    fn retire_rejected(
        &mut self,
        store: &mut dyn TileStore,
        from: u64,
        until: u64,
        generation: u64,
    ) -> Result<()> {
        let ring = self.ring;
        let bad = || Error::InvalidMatrixLayout;
        let magic = wal::FRAME_MAGIC.len();
        let mut at = from;
        // The frames were checked by the scan that found them: this walk
        // reads only their headers. Each takes at least `FRAME_MIN` bytes,
        // and the walk passes the end of each segment at most once, which
        // bounds the steps.
        let mut steps = ring.area() / FRAME_MIN + wal::MAX_SEGMENTS as u64 + 2;
        loop {
            steps -= 1;
            if steps == 0 {
                return Err(bad());
            }
            let Some(header_at) = ring.frame_at(at) else {
                // Too little room for a frame: the ring went on after it.
                at = ring.next_start(at);
                continue;
            };
            let mut header = [0u8; crate::width::small(FRAME_HEADER)];
            store.read_at(header_at, &mut header)?;
            let flags = u32::from_le_bytes(header[4..8].try_into().expect("four"));
            let found = u64::from_le_bytes(header[8..16].try_into().expect("eight"));
            let len = u64::from(u32::from_le_bytes(header[16..20].try_into().expect("four")));
            if &header[..magic] != wal::FRAME_MAGIC || found != generation {
                return Err(bad());
            }
            let wrap = flags & FRAME_WRAP != 0;
            let check_at = ring.check_at(at, wrap, len).ok_or_else(bad)?;
            let mut check = [0u8; 4];
            store.read_at(check_at, &mut check)?;
            store.write_at(check_at, &check.map(|byte| !byte))?;
            at = ring.after_retired(at, wrap, len).ok_or_else(bad)?;
            if at == until {
                break;
            }
        }
        self.barrier(store)
    }

    /// Writes zeros over the ring's free space, from where the newest
    /// publication ends to the oldest frame kept, between two barriers, once
    /// per open: later calls do nothing. The owner calls it at the end of a
    /// writer's open; the first frame placed calls it otherwise, so it is
    /// done before this writer writes anything into the ring (issue #121).
    ///
    /// Why: a publication a crash cut short leaves frames, or pieces of
    /// them, past the newest publication. The recovery shows the
    /// publication before and leaves them there. Without this, a later
    /// writer that stages ranges of the same lengths at the same places
    /// writes a frame header byte for byte the one the crash lost (or a
    /// body piece the same as the lost one, when it writes the same bytes
    /// again), and if its own crash keeps that piece and loses the rest,
    /// the earlier frame is whole again: the next recovery adopts a
    /// publication no `sync` published. A frame's check binds its pieces to
    /// each other, not to who wrote them, so no check can tell these apart;
    /// only bytes that are no longer there can.
    ///
    /// Safe: nothing past the newest publication and before the tail is
    /// read again. The frames there are of generations the header records
    /// as reclaimed, which a writer writes over anyway, or of the torn or
    /// rejected publication, which never happened.
    ///
    /// Crash safety: until the barrier, a crash keeps any of these writes,
    /// whole or in part. This writer has published nothing and written no
    /// frame yet, so the next open recovers the same publication (anything
    /// this writer wrote in place belongs to none) and clears again. After the
    /// barrier the space holds zeros and nothing a later writer writes
    /// completes a frame from before this open.
    ///
    /// Cost: one write of the free space (at most the ring) and two
    /// barriers per writer open; nothing per publication, and readers do
    /// not do it.
    pub(crate) fn clear_free_space(&mut self, store: &mut dyn TileStore) -> Result<()> {
        if !self.unclean {
            return Ok(());
        }
        // The header this writer opened may be one an earlier process wrote
        // and never made durable, while the one on the disk still needs
        // frames this clears. Once it is durable the other slot's is never
        // read again: the next header is written over that one.
        self.barrier(store)?;
        let ring = self.ring;
        let mut left = ring.area() - ring.used(self.header.tail, self.cursor);
        let mut at = self.cursor;
        // Each pass ends at the end of a segment or of the free space, so
        // the walk passes each segment at most twice.
        let mut steps = 2 * wal::MAX_SEGMENTS + 2;
        while left > 0 {
            steps -= 1;
            if steps == 0 {
                return Err(Error::InvalidMatrixLayout);
            }
            let in_segment = (ring.seg_end(at) - at).min(left);
            let mut done = 0;
            while done < in_segment {
                let n = crate::width::bounded(in_segment - done, ZEROS.len());
                store.write_at(ring.at(at + done), &ZEROS[..n])?;
                done += n as u64;
            }
            left -= in_segment;
            at = if at + in_segment == ring.seg_end(at) {
                ring.next_start(at)
            } else {
                at + in_segment
            };
        }
        self.barrier(store)?;
        self.unclean = false;
        Ok(())
    }

    /// Scans the ring from the header's tail into this writer's overlay,
    /// up to generation `max_gen`.
    fn adopt_published(&mut self, store: &mut dyn TileStore, max_gen: u64) -> Result<wal::ScanEnd> {
        let header = self.header;
        self.layers.clear();
        let layers = &mut self.layers;
        wal::scan(
            store,
            self.ring,
            header.rule,
            header.tail,
            header.checkpointed + 1,
            max_gen,
            &mut self.scratch,
            &mut |_, event| match event {
                ScanEvent::Entry(generation, entry) => {
                    let kept = layers.insert(
                        entry.target,
                        OverlayEntry {
                            generation,
                            at: entry.at,
                            len: entry.len,
                        },
                        header.checkpointed,
                    );
                    if kept {
                        Ok(())
                    } else {
                        Err(Error::InvalidMatrixLayout)
                    }
                }
                ScanEvent::Index(generation, root) => layers.push_index(generation, root),
                ScanEvent::Committed(..) | ScanEvent::Check(..) => Ok(()),
            },
        )
    }

    /// Whether every check of `generation`, whose frames start at ring
    /// offset `start`, matches the bytes in the file now.
    fn checks_hold(
        &mut self,
        store: &mut dyn TileStore,
        start: u64,
        generation: u64,
    ) -> Result<bool> {
        let mut hold = true;
        // A generation records at most `MAX_CHECKS` checks: more than that
        // was not written by a writer, and is not read.
        let mut seen = 0usize;
        let file_len = store.len()?;
        wal::scan(
            store,
            self.ring,
            self.header.rule,
            start,
            generation,
            generation,
            &mut self.scratch,
            &mut |source, event| {
                if let ScanEvent::Check(_, target, len, crc) = event
                    && hold
                {
                    seen += 1;
                    if seen > MAX_CHECKS {
                        hold = false;
                        return Ok(());
                    }
                    // Bytes past the end of the file never arrived: the
                    // publication is rejected. A read inside the file that
                    // fails says nothing about the bytes, and a rejection is
                    // made durable, so such an error fails the open instead
                    // of dropping a publication that may be whole.
                    if target
                        .checked_add(u64::from(len))
                        .is_none_or(|end| end > file_len)
                    {
                        hold = false;
                        return Ok(());
                    }
                    let mut hasher = crc32fast::Hasher::new();
                    let mut buf = [0u8; 4096];
                    let mut done = 0u64;
                    while done < u64::from(len) {
                        let n = crate::width::bounded(u64::from(len) - done, buf.len());
                        source.read_at(target + done, &mut buf[..n])?;
                        hasher.update(&buf[..n]);
                        done += n as u64;
                    }
                    hold = hasher.finalize() == crc;
                }
                Ok(())
            },
        )?;
        Ok(hold)
    }

    /// Finds the overflow regions a reopened matrix already has, walking the
    /// list from the head the metadata record points at. Their data may
    /// belong to a publication not yet in place, so each is in use until
    /// everything published now is reclaimed. A header that does not check
    /// out ends the walk: the regions past it are left alone, never reused.
    fn adopt_overflow(&mut self, store: &mut dyn TileStore) -> Result<()> {
        let mut head = [0u8; 8];
        self.read(store, self.head_at, &mut head)?;
        self.space.head = u64::from_le_bytes(head);
        let end = store.len()?;
        let mut at = self.space.head;
        // Each region points at an older, earlier one, so the walk ends.
        let mut before = u64::MAX;
        while at != 0 && at < before && at.checked_add(OVERFLOW_HEADER).is_some_and(|e| e <= end) {
            let mut bytes = [0u8; crate::width::small(OVERFLOW_HEADER)];
            self.read(store, at, &mut bytes)?;
            let Some((next, len, carved)) = decode_overflow_header(&bytes) else {
                break;
            };
            if at.checked_add(len).is_none_or(|e| e > end) {
                break;
            }
            let tracked = self.space.track_oldest(OverflowRegion {
                at,
                len,
                generation: self.header.published,
                carved,
                carved_published: carved,
                next,
            });
            if !tracked {
                break;
            }
            before = at;
            at = next;
        }
        Ok(())
    }

    /// The logical file length the newest header says is durable.
    pub(crate) const fn recorded_len(&self) -> u64 {
        self.recorded
    }

    /// Makes everything in the file durable and records its length in the
    /// ring header, which the caller's next barrier makes durable: records
    /// appended to the log beside the ring are acknowledged with it, and
    /// recovery keeps to what the header says.
    pub(crate) fn record_len(&mut self, store: &mut dyn TileStore) -> Result<()> {
        self.space.requires = self.space.requires.max(store.len()?);
        self.barrier(store)?;
        self.write_header(store, self.header)
    }

    /// Writes the newest header again in its own slot, for a writer whose
    /// barrier failed after it: the file may read as before that write.
    pub(crate) fn write_header_again(&mut self, store: &mut dyn TileStore) -> Result<()> {
        store.write_at(
            self.ring.slot_for(self.header.seq),
            &self.header.encode_with_len(self.durable),
        )?;
        self.recorded = self.durable;
        Ok(())
    }

    /// Writes `header` as the next one. The first header written after a
    /// settling checkpoint's pages are durable also records that checkpoint.
    pub(super) fn write_header(
        &mut self,
        store: &mut dyn TileStore,
        mut header: RingHeader,
    ) -> Result<()> {
        if let Some(settling) = &mut self.settling
            && settling.stage == Settle::Durable
        {
            header.checkpointed = settling.target;
            header.reclaimed = settling.target;
            header.tail = settling.tail;
            header.tail_gen = settling.target + 1;
            settling.stage = Settle::Written;
        }
        header.seq = self.header.seq + 1;
        // A ring keeps the rule it was created with.
        debug_assert_eq!(header.rule, self.header.rule);
        store.write_at(
            self.ring.slot_for(header.seq),
            &header.encode_with_len(self.durable),
        )?;
        self.recorded = self.durable;
        self.slots[usize::from(!header.seq.is_multiple_of(2))] = header;
        self.header = header;
        Ok(())
    }
}
