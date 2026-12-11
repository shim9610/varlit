// Checkpoints of a [`RingStore`]: copying published frames into place and
// raising the mark, so the ring has room again.

// Included by `ring_store.rs`, whose module it shares.

impl RingStore {
    /// The fewest, oldest published generations whose checkpoint leaves
    /// room for a frame of `need` bytes and half the ring: the newest of
    /// them and where its frames end.
    fn checkpoint_choice(&mut self, store: &mut dyn TileStore, need: u64) -> Result<(u64, u64)> {
        let header = self.header;
        // Which generations to put in place: the fewest, oldest ones that
        // leave room. Readers whose snapshots are newer keep reading them.
        let area = self.ring.area();
        let ring = self.ring;
        let cursor = self.cursor;
        let mut chosen: Option<(u64, u64)> = None;
        let mut last: Option<(u64, u64)> = None;
        wal::scan_commits(
            store,
            ring,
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
                        // more syncs) on every publish.
                        let (at_cursor, at_start) = ring.room(end, cursor);
                        let free_total = area - ring.used(end, cursor);
                        if (at_cursor.max(at_start) >= need && free_total >= area / 2)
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
    /// contiguous ring bytes and half the ring are free, or all of them when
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
        self.write_header(store, done)?;
        // The new tail must be durable before its old space is reused, or a
        // crash could leave a header pointing at overwritten frames.
        self.barrier(store)?;
        self.stats.checkpoints += 1;
        self.drop_in_place(target)
    }

    /// Puts the oldest published generations in place, as
    /// [`Self::checkpoint`] does, until the frames of those left take at most
    /// `keep` bytes of the ring (`0`: every one), but with no barrier of its
    /// own: it settles on the barriers of the publications that follow (see
    /// [`Settling`]). Until it settles, the ring space it frees is not
    /// reused; a frame that needs it settles it at once. Nothing to do while
    /// an earlier one settles.
    pub(crate) fn checkpoint_lazily(&mut self, store: &mut dyn TileStore, keep: u64) -> Result<()> {
        if self.settling.is_some() || self.header.published == self.header.checkpointed {
            return Ok(());
        }
        self.write_held(store)?;
        let before = self.header;
        let (target, tail) = if keep == 0 {
            (before.published, before.head)
        } else {
            self.oldest_leaving(store, keep)?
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
                Settle::Copied | Settle::Written => self.barrier(store)?,
                Settle::Durable => self.write_header(store, self.header)?,
            }
        }
        Ok(())
    }

    /// A barrier: everything written before it is durable. A settling
    /// checkpoint moves on with it.
    pub(super) fn barrier(&mut self, store: &mut dyn TileStore) -> Result<()> {
        store.sync()?;
        self.stats.barriers += 1;
        if let Some(settling) = &mut self.settling {
            match settling.stage {
                Settle::Copied => settling.stage = Settle::Durable,
                Settle::Durable => {}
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
    /// up to it, whose frames end at `new_tail`, to their places. Nothing is
    /// made durable.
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

    /// Puts every published generation in place and empties the ring.
    #[cfg(test)]
    pub(crate) fn checkpoint_all(&mut self, store: &mut dyn TileStore) -> Result<()> {
        self.checkpoint(store, u64::MAX)
    }

    /// Finds what the ring holds: every committed publication after the
    /// last checkpoint becomes this writer's overlay, as a reader's would be.
    /// Nothing is written in place, so a reader's snapshot stays readable
    /// across a writer reopen; frames of a publication that never committed
    /// are simply overwritten by the next one. The frames of a publication
    /// rejected here are made unreadable first ([`Self::retire_rejected`]).
    ///
    /// Returns whether a publication was rejected: the caller then clears
    /// the free ring space and pays the barrier
    /// ([`Self::clear_free_space`]).
    fn recover(&mut self, store: &mut dyn TileStore) -> Result<bool> {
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
        Ok(rejected.is_some())
    }

    /// Makes the frames of `generation`, a publication this recovery
    /// rejected, unreadable: the frames from ring offset `from`, where the
    /// publication before it ends, up to `until`, where its commit frame
    /// ends. The caller pays the barrier before the engine is handed out
    /// ([`Self::clear_free_space`], which also writes zeros over the rest
    /// of every one of these frames).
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
    /// How: the first four bytes of each of its frames, the frame magic,
    /// are zeroed. A scan ends at a frame without the magic as it ends at
    /// ring space never written, so no scan reaches the commit frame, and
    /// nothing of the format changes: readers of every version see the ring
    /// end after the publication before. Every frame is retired, not only
    /// the first, so that no later frame of the rejected publication can
    /// follow frames a later writer leaves where the first ones were.
    ///
    /// Crash safety. The writes here are pending together until the
    /// barrier, and a crash keeps any of them, each whole or cut short:
    /// - none: the file is as this recovery found it, but for the ring
    ///   header it may have written, which names the publication before.
    ///   No handle wrote in place since (this open has not returned, and
    ///   only an open writer writes in place), so the next recovery reads
    ///   the same bytes against the same checks and rejects the publication
    ///   again;
    /// - any one, in whole or in part: the magic has no zero byte, so a
    ///   frame whose magic was written over in any part is not a frame, the
    ///   scan ends there or before, and the publication cannot be adopted
    ///   whatever is written in place later.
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
            store.write_at(header_at, &ZEROS[..magic])?;
            at = ring
                .after_retired(at, flags & FRAME_WRAP != 0, len)
                .ok_or_else(bad)?;
            if at == until {
                break;
            }
        }
        Ok(())
    }

    /// The ring offsets no kept frame takes, as runs `[from, to)`: all of
    /// the ring but the frames from the header's tail up to its head.
    fn free_runs(&self) -> [(u64, u64); 2] {
        let (tail, head, area) = (self.header.tail, self.header.head, self.ring.area());
        if tail == head {
            [(0, area), (0, 0)]
        } else if tail < head {
            [(head, area), (0, tail)]
        } else {
            [(head, tail), (0, 0)]
        }
    }

    /// Whether the free ring space holds a frame header of a generation
    /// after the newest published one: what a writer leaves that staged
    /// frames and never published them (it crashed, or was dropped with
    /// changes staged), and what a recovery leaves that could not adopt a
    /// generation whose frames are still there.
    ///
    /// Why it matters: the next publication has that generation number. A
    /// scan accepts any frame of the expected generation at the offset it
    /// has reached, so frames this writer writes and stale ones after them
    /// would be read as one publication no writer made (a first frame from
    /// this writer, then the commit frame an earlier writer left). Frames
    /// of generations up to the published one cannot be taken so: past the
    /// newest commit a scan expects a later generation.
    ///
    /// Every byte of the free space is read, through the scan buffer, and
    /// the frame magic is looked for at every offset, not only where this
    /// recovery's scan stopped: the frame an earlier writer lost may have
    /// had any length, and its later frames lie wherever that put them.
    /// Nothing is written.
    fn finds_leftover_frames(&mut self, store: &dyn TileSource) -> Result<bool> {
        let ring = self.ring;
        let published = self.header.published;
        let magic = wal::FRAME_MAGIC.len();
        for (from, to) in self.free_runs() {
            let mut pos = from;
            while pos < to {
                // One stretch of one segment: contiguous in the file.
                let end = ring.seg_end(pos).min(to);
                let n = crate::width::bounded(end - pos, self.scratch.len());
                let chunk = &mut self.scratch[..n];
                store.read_at(ring.at(pos), chunk)?;
                let mut searched = 0usize;
                while let Some(found) = chunk[searched..]
                    .windows(magic)
                    .position(|window| window == wal::FRAME_MAGIC)
                {
                    let index = searched + found;
                    searched = index + 1;
                    let at = pos + index as u64;
                    // Too close to the end of its segment for a frame: a
                    // scan goes on to the next segment from there.
                    if ring.seg_end(at) - at < FRAME_MIN {
                        continue;
                    }
                    let mut generation = [0u8; 8];
                    if index + 16 <= n {
                        generation.copy_from_slice(&chunk[index + 8..index + 16]);
                    } else {
                        store.read_at(ring.at(at) + 8, &mut generation)?;
                    }
                    if u64::from_le_bytes(generation) > published {
                        return Ok(true);
                    }
                }
                // A magic cut by the end of the chunk is whole in the next.
                pos += if (n as u64) < end - pos && n >= magic {
                    (n - (magic - 1)) as u64
                } else {
                    n as u64
                };
            }
        }
        Ok(false)
    }

    /// Checks again what this recovery adopted, with every read counted: a
    /// scan ends at a read that fails as at the end of the frames, so a
    /// read that failed once would have this recovery take publications the
    /// ring holds whole for stale frames. Before any of them is written
    /// over, the scan must end where it did, with no read failed.
    fn confirm_recovery(&mut self, store: &dyn TileSource) -> Result<()> {
        let header = self.header;
        let mut watched = Watched {
            file: store,
            failed: std::cell::Cell::new(false),
        };
        let end = wal::scan_commits(
            &mut watched,
            self.ring,
            header.tail,
            header.checkpointed + 1,
            u64::MAX,
            &mut self.scratch,
            &mut |_, _| Ok(()),
        )?;
        let head = if end.published > header.checkpointed {
            end.head
        } else {
            header.tail
        };
        if watched.failed.get() {
            return Err(Error::Io(std::io::ErrorKind::Other.into()));
        }
        if end.published.max(header.checkpointed) != header.published || head != header.head {
            return Err(Error::InvalidMatrixLayout);
        }
        Ok(())
    }

    /// Writes zeros over all of the free ring space that is not zero and
    /// pays one barrier, so that no frame, and no part of one, that an
    /// earlier writer left can be read together with what this writer
    /// writes. Called before the engine is handed out, when the recovery
    /// rejected a publication or [`Self::finds_leftover_frames`] found a
    /// frame of a generation never published.
    ///
    /// Why all of it, and not the magic of each stale frame: the ranges
    /// frames carry often end in their own CRC32 (cells, pages), and two
    /// frames with entries of the same lengths at the same places then
    /// have the same frame CRC32 whatever those ranges hold. A stale
    /// frame whose magic alone is gone comes back whole when a later
    /// writer's frame of the same shape is written over it and cut short
    /// after its header, and a stale body lies where a later frame's
    /// missing part would be. Over zeros a frame cut short is torn.
    ///
    /// Crash safety. The writes here are pending together until the
    /// barrier, with the ring header the recovery may have written and the
    /// magics [`Self::retire_rejected`] zeroed. A crash keeps any of them,
    /// each whole or cut short. Each only replaces bytes of the free space
    /// with zeros: no frame is made by it, the frames kept from the
    /// header's tail to its head are not touched, and a stale frame is
    /// whole as before or no longer checks out. Nothing else was written
    /// (this open has not returned, and only an open writer stages or
    /// writes in place), so the next recovery finds a subset of the stale
    /// frames this one found, adopts what this one adopted, rejects what it
    /// rejected, and clears the rest before its writer writes anything.
    ///
    /// A reader never comes here and writes nothing.
    fn clear_free_space(&mut self, store: &mut dyn TileStore) -> Result<()> {
        self.confirm_recovery(&*store)?;
        let ring = self.ring;
        for (from, to) in self.free_runs() {
            let mut pos = from;
            while pos < to {
                let end = ring.seg_end(pos).min(to);
                let n = crate::width::bounded(end - pos, self.scratch.len().min(ZEROS.len()));
                let chunk = &mut self.scratch[..n];
                store.read_at(ring.at(pos), chunk)?;
                if *chunk != ZEROS[..n] {
                    store.write_at(ring.at(pos), &ZEROS[..n])?;
                }
                pos += n as u64;
            }
        }
        self.barrier(store)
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

    /// Writes `header` as the next one. The first header written after a
    /// settling checkpoint's pages are durable also records that checkpoint.
    fn write_header(&mut self, store: &mut dyn TileStore, mut header: RingHeader) -> Result<()> {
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
        store.write_at(self.ring.slot_for(header.seq), &header.encode())?;
        self.header = header;
        Ok(())
    }
}
