// Staging into the open frame of a [`RingStore`]: tile writes, buffered
// frames, overflow regions and the coalescing of a publication's pages.

// Included by `ring_store.rs`, whose module it shares.

/// Where keyed heap pages start in the file: on a boundary of this many
/// bytes, so writing a page dirties one page of the host's cache, not two.
pub(crate) const PAGE_ALIGN: u64 = 4096;

/// The most bytes a frame of entries ends with: up to seven of padding,
/// four of a session number, four of checksum, rounded up.
const FRAME_TAIL: u64 = 16;

impl RingStore {
    /// Stages `bytes` to be written at `target` by the next publication. A
    /// later stage of the same range replaces it.
    pub(crate) fn stage(
        &mut self,
        store: &mut dyn TileStore,
        target: u64,
        bytes: &[u8],
    ) -> Result<()> {
        self.stage_src(store, target, bytes)
    }

    fn stage_src(&mut self, store: &mut dyn TileStore, target: u64, src: &[u8]) -> Result<()> {
        if self.is_fresh(target, src.len() as u64) {
            store.write_at(target, src)?;
            self.written_direct(target, src.len() as u64, crc32fast::hash(src));
            return Ok(());
        }
        self.spilled = true;
        // A range staged over bytes this generation wrote and checked would
        // be copied over them by a checkpoint before this publication is
        // confirmed: its check would then fail a recovery that needs it.
        self.uncheck(target, src.len() as u64);
        if self.building.is_none() && !self.stage_in_ring(store, target, src)? {
            self.start_index(store)?;
        }
        if self.building.is_some() {
            self.stage_in_index(store, target, src)?;
        }
        Ok(())
    }

    /// Ring bytes the open generation may still take before the rest of it
    /// streams into an index appended to the file.
    pub(crate) fn ring_room(&self) -> u64 {
        let half = if self.can_grow_now() {
            self.checkpoint_after()
        } else {
            self.ring.area() / 2
        };
        half.saturating_sub(self.open_ring_bytes)
    }

    /// Whether the ring may take a segment now: below its most, its overlay
    /// with room, and not wrapped (a segment goes after the last one, past
    /// the frames kept).
    fn can_grow_now(&self) -> bool {
        self.may_grow() && self.kept_tail() <= self.cursor
    }

    /// The bytes of the ring's frame area.
    pub(crate) const fn ring_area(&self) -> u64 {
        self.ring.area()
    }

    /// Ring bytes the published generations not yet in place take.
    pub(crate) fn published_ring_bytes(&self) -> u64 {
        self.ring.used(self.header.tail, self.header.head)
    }

    /// The ring bytes a lazy checkpoint leaves: none, or with a bound on
    /// checkpoints what is past it.
    pub(crate) fn lazily_kept(&self) -> u64 {
        self.checkpoint_bytes
            .map_or(0, |bytes| self.published_ring_bytes().saturating_sub(bytes))
    }

    /// The newest generation in place: ranges staged in it or before are no
    /// longer in any overlay.
    ///
    /// While a checkpoint settles, the one before it: what a crash may still
    /// show.
    pub(crate) fn checkpointed(&self) -> u64 {
        self.settling
            .map_or(self.header.checkpointed, |s| s.before.checkpointed)
    }

    /// The newest generation whose overflow regions may be reused: while a
    /// checkpoint settles, the one before it.
    fn reclaimed(&self) -> u64 {
        self.settling
            .map_or(self.header.reclaimed, |s| s.before.reclaimed)
    }

    /// Where the frames kept in the ring begin: while a checkpoint settles,
    /// the tail before it, whose frames a crash may still replay.
    fn kept_tail(&self) -> u64 {
        self.settling.map_or(self.header.tail, |s| s.before.tail)
    }

    /// The oldest generation a reader may still show: a reader whose
    /// snapshot is older expires. A checkpoint raises it to the generation it
    /// put in place; [`Self::raise_mark`] raises it further.
    pub(crate) const fn mark(&self) -> u64 {
        self.header.mark
    }

    /// Expires every reader older than the last publication. Afterwards no
    /// reader and no recovery shows a generation older than it, so space
    /// that generation no longer points at may be written in place.
    pub(crate) fn raise_mark(&mut self, store: &mut dyn TileStore) -> Result<()> {
        if self.header.mark < self.header.published {
            let mut marked = self.header;
            marked.mark = marked.published;
            self.write_header(store, marked)?;
        }
        Ok(())
    }

    /// Writes `bytes` at `target` straight to the file instead of through
    /// the ring, when nothing the ring holds covers any of them: no range
    /// staged since the last checkpoint (published or not) and no index.
    /// Returns `false`, writing nothing, otherwise.
    ///
    /// Only for space the caller knows no generation from the mark on points
    /// at, such as space freed by a generation the mark has reached. A
    /// reader whose snapshot is older than the mark expires, and newer
    /// snapshots do not point at the space, so no reader can see these bytes
    /// before the publication that points at them; that publication makes
    /// them durable before its commit frame, as it does appended records. A
    /// recovery shows the last publication, which does not point at them
    /// either.
    pub(crate) fn write_unreferenced(
        &mut self,
        store: &mut dyn TileStore,
        target: u64,
        bytes: &[u8],
    ) -> Result<bool> {
        let len = bytes.len() as u64;
        if !self.is_fresh(target, len) && self.covers(&*store, target, len)? {
            return Ok(false);
        }
        store.write_at(target, bytes)?;
        self.written_direct(target, len, crc32fast::hash(bytes));
        Ok(true)
    }

    /// Notes `len` bytes whose CRC32 is `crc`, written straight to the file
    /// at `target` by the open generation. In space the file held at the
    /// last publication they become a check, which spares the publication
    /// its barrier before the commit frame; a record appended since, or more
    /// checks than fit, or a write over part of an earlier one, needs that
    /// barrier. A second write of the same range replaces its check.
    fn written_direct(&mut self, target: u64, len: u64, crc: u32) {
        if self.appended {
            return;
        }
        let Ok(len) = u32::try_from(len) else {
            self.appended = true;
            return;
        };
        if target.saturating_add(u64::from(len)) > self.fresh_floor {
            self.appended = true;
            return;
        }
        let end = target + u64::from(len);
        for index in 0..self.checked {
            let check = self.checks[index];
            if check.0 == target && check.1 == len {
                // One write of all the bytes of a run so far replaces the
                // run: the check is of this write, and grows no more.
                self.forget_run(index);
                self.checks[index].2 = crc;
                return;
            }
            if check.0 < end && target < check.0 + u64::from(check.1) {
                self.appended = true;
                return;
            }
        }
        if self.checked == MAX_CHECKS {
            self.appended = true;
            return;
        }
        self.checks[self.checked] = (target, len, crc);
        self.checked += 1;
    }

    /// Writes `bytes` at `target` in place now, outside the ring, as the next
    /// piece of a run: writes made one after another, each beginning where
    /// the one before ended, as appends to a log region are. The store keeps
    /// the run's start, its length and the CRC32 of its bytes so far, and
    /// the publication records the whole run as one check, the check a
    /// single direct write of all its bytes would have left. So a
    /// publication whose direct writes are runs into space the file held at
    /// the last publication pays one barrier, whatever the number and size
    /// of the writes.
    ///
    /// Only for bytes no generation a reader may hold can read and no
    /// generation stages through the ring: a region's bytes past its
    /// published end. The range the caller stages in the same publication
    /// (the region's new end) is what makes them visible.
    ///
    /// Nothing is refused and nothing held: the bytes go from the caller's
    /// buffer to the file. What cannot be one check costs what it costs
    /// without runs. A write that follows no open run starts one, a new
    /// check; past [`MAX_OPEN_RUNS`] open runs it takes the place of the
    /// run extended least recently, which keeps its check and grows no
    /// more. The publication pays the barrier before its commit frame
    /// instead when a write shares bytes with a run or another check, when
    /// a run would pass the 4 GiB a check names, when there are more than
    /// [`MAX_CHECKS`] checks, when a write reaches into a record appended
    /// since the last publication, and when a range staged since the last
    /// checkpoint covers any of the bytes (a checkpoint would copy it over
    /// them, and the check would fail a recovery that needs it). It pays it
    /// too once the generation's runs hold more than
    /// [`RUN_READ_BACK_LIMIT`] bytes, which bounds what a recovery reads
    /// back.
    pub(crate) fn append_run(
        &mut self,
        store: &mut dyn TileStore,
        target: u64,
        bytes: &[u8],
    ) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let len = bytes.len() as u64;
        if !self.appended && !self.is_fresh(target, len) && self.covers(&*store, target, len)? {
            self.appended = true;
        }
        store.write_at(target, bytes)?;
        self.run_written(target, bytes);
        Ok(())
    }

    /// Notes `bytes`, written straight to the file at `target`, as the next
    /// piece of a run: the run that ends at `target` grows by them, else
    /// they start one.
    fn run_written(&mut self, target: u64, bytes: &[u8]) {
        if self.appended {
            return;
        }
        let add = bytes.len() as u64;
        if target
            .checked_add(add)
            .is_none_or(|end| end > self.fresh_floor)
        {
            self.appended = true;
            return;
        }
        // What a recovery of this publication, unconfirmed, would read back.
        self.run_bytes = self.run_bytes.saturating_add(add);
        if self.run_bytes > self.run_read_back_limit() {
            self.appended = true;
            return;
        }
        // The open run that ends at `target`. A check that is not an open
        // run is a write of its own: bytes after it start a run.
        let mut grown = None;
        for index in 0..self.checked {
            let check = self.checks[index];
            match wal::run_step(check.0, check.1, target, add) {
                RunStep::Apart => {}
                RunStep::Overlaps => {
                    self.appended = true;
                    return;
                }
                step @ (RunStep::Extends(_) | RunStep::Full) => {
                    if let Some(slot) = self.run_slot(index) {
                        grown = Some((slot, index, step));
                    }
                }
            }
        }
        match grown {
            Some((slot, index, RunStep::Extends(len))) => {
                // The run extended last is first.
                self.runs[..=slot].rotate_right(1);
                if let Some(run) = &mut self.runs[0] {
                    run.hasher.update(bytes);
                }
                self.checks[index].1 = len;
            }
            Some(_) => self.appended = true,
            None => {
                let Ok(len) = u32::try_from(add) else {
                    self.appended = true;
                    return;
                };
                if self.checked == MAX_CHECKS {
                    self.appended = true;
                    return;
                }
                // The run extended least recently, when every place is
                // taken, is complete as far as this generation goes.
                self.seal_run(MAX_OPEN_RUNS - 1);
                self.runs.rotate_right(1);
                let mut hasher = crc32fast::Hasher::new();
                hasher.update(bytes);
                self.runs[0] = Some(OpenRun {
                    check: self.checked,
                    hasher,
                });
                self.checks[self.checked] = (target, len, 0);
                self.checked += 1;
            }
        }
    }

    /// Which open run check `index` is, if any.
    fn run_slot(&self, index: usize) -> Option<usize> {
        self.runs
            .iter()
            .position(|run| run.as_ref().is_some_and(|run| run.check == index))
    }

    /// Ends the run in place `slot`, if there is one: its check now carries
    /// the CRC32 of its bytes and no longer grows.
    fn seal_run(&mut self, slot: usize) {
        if let Some(run) = self.runs[slot].take() {
            self.checks[run.check].2 = run.hasher.finalize();
        }
    }

    /// Ends every open run: each is one check of all its bytes.
    pub(super) fn seal_runs(&mut self) {
        for slot in 0..MAX_OPEN_RUNS {
            self.seal_run(slot);
        }
    }

    /// Stops check `index` from growing as a run, leaving its CRC alone.
    fn forget_run(&mut self, index: usize) {
        if let Some(slot) = self.run_slot(index) {
            self.runs[slot] = None;
            self.runs[slot..].rotate_left(1);
        }
    }

    /// Gives up the open generation's checks (it pays the barrier instead)
    /// when `[target, target + len)` overlaps one.
    fn uncheck(&mut self, target: u64, len: u64) {
        if self.appended || self.checked == 0 {
            return;
        }
        let end = target.saturating_add(len);
        if self.checks[..self.checked]
            .iter()
            .any(|check| check.0 < end && target < check.0 + u64::from(check.1))
        {
            self.appended = true;
        }
    }

    /// Writes the open generation's checks as a frame before its commit
    /// frame. `false`, writing nothing, when they do not fit a frame: the
    /// publication pays the barrier instead.
    pub(super) fn write_checks(&mut self, store: &mut dyn TileStore) -> Result<bool> {
        let count = self.checked as u64;
        let len = (FRAME_HEADER + wal::CHECK_ENTRY * count + 4).next_multiple_of(8);
        if len > self.frame_limit() || crate::width::index(len)? > self.copy.len() {
            return Ok(false);
        }
        self.close_frame(store, false)?;
        self.write_held(store)?;
        let at = self.place(store, len)?;
        let bound = self.bound();
        let header = frame_header(
            wal::FRAME_CHECKS,
            self.header.published + 1,
            len,
            u32::try_from(count).map_err(|_| Error::InvalidMatrixLayout)?,
            self.space.requires,
        );
        let bytes = &mut self.copy[..crate::width::index(len)?];
        bytes.fill(0);
        bytes[..header.len()].copy_from_slice(&header);
        let mut pos = header.len();
        for &(target, n, crc) in &self.checks[..self.checked] {
            bytes[pos..pos + 8].copy_from_slice(&target.to_le_bytes());
            bytes[pos + 8..pos + 12].copy_from_slice(&n.to_le_bytes());
            bytes[pos + 12..pos + 16].copy_from_slice(&crc.to_le_bytes());
            pos += crate::width::small(wal::CHECK_ENTRY);
        }
        // The length above leaves four bytes of padding before the CRC.
        let crc = bound.seal(bytes);
        store.write_at(self.ring.at(at), bytes)?;
        self.link = self.header.rule.link(crc);
        self.stats.frames += 1;
        self.stats.checked_publications += 1;
        self.open_ring_bytes += len;
        self.cursor = at + len;
        if self.cursor == self.ring.area() {
            self.cursor = 0;
        }
        Ok(true)
    }

    /// Whether anything staged since the last checkpoint, in the ring or in
    /// an index, published or not, covers any of `[target, target + len)`.
    fn covers(&self, store: &dyn TileSource, target: u64, len: u64) -> Result<bool> {
        let mut covered = false;
        self.layers
            .overlay
            .for_each_overlapping(target, len, &mut |_, _| {
                covered = true;
                Ok(())
            })?;
        if covered {
            return Ok(true);
        }
        let checkpointed = self.checkpointed();
        let open = self.building.map(|b| (b.generation, b.root));
        let indexes = self.layers.indexes().iter().copied();
        let mut cache = self.cache()?;
        for (generation, root) in indexes.filter(|(g, _)| *g > checkpointed).chain(open) {
            index::for_each_overlapping(
                &mut cache,
                Io::Read(store),
                generation,
                root,
                target,
                len,
                &mut |_, _, _| {
                    covered = true;
                    Ok(())
                },
            )?;
            if covered {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether `[target, target + len)` lies inside a record appended, or
    /// space carved, since the last publication.
    fn is_fresh(&self, target: u64, len: u64) -> bool {
        target >= self.fresh_floor || self.space.is_carved_fresh(target, len)
    }

    /// The largest frame: a quarter of the ring, so a checkpoint can always
    /// make room for the next one.
    fn frame_limit(&self) -> u64 {
        (self.ring.seg_area() / 4).max(FRAME_MIN * 2)
    }

    /// Writes the range into the open ring frame. `false` when it belongs in
    /// an index instead: it does not fit a frame, the open generation would
    /// take more than half the ring, or the overlay has no room for it.
    fn stage_in_ring(
        &mut self,
        store: &mut dyn TileStore,
        target: u64,
        src: &[u8],
    ) -> Result<bool> {
        let len = src.len() as u64;
        let need = ENTRY_HEADER + len;
        // Room for the entry, a header, padding, a session number and the
        // checksum.
        let whole = FRAME_HEADER + need + FRAME_TAIL;
        if whole > self.frame_limit() {
            return Ok(false);
        }
        // The open generation takes at most half the ring, so a checkpoint
        // of everything published always makes room for it; a ring that may
        // grow grows first.
        while self.open_ring_bytes + whole > self.ring.area() / 2 {
            if !self.can_grow_now() || !Self::grow_fits(&self.ring, &*store) {
                return Ok(false);
            }
            self.grow(store)?;
        }
        self.make_overlay_room(store, target, whole)?;
        let in_place = self.checkpointed();
        let overlay = &mut self.layers.overlay;
        if overlay.len() == overlay.capacity() && overlay.get(target).is_none() {
            overlay.retain(|_, entry| entry.generation > in_place);
            if overlay.len() == overlay.capacity() {
                return Ok(false);
            }
        }
        if let Some(frame) = &self.frame
            && frame.len + need + FRAME_TAIL > frame.reserved
        {
            self.close_frame(store, false)?;
        }
        if self.frame.is_none() {
            self.open_frame(store, whole)?;
        }
        let frame = self.frame.as_mut().expect("opened above");
        let at = self.ring.at(frame.at + frame.len);
        let mut entry = [0u8; crate::width::small(ENTRY_HEADER)];
        entry[..8].copy_from_slice(&target.to_le_bytes());
        let len32 = crate::width::field32(crate::width::index(len)?)?;
        entry[8..].copy_from_slice(&len32.to_le_bytes());
        let header_len = entry.len();
        frame.sum.update(&entry);
        frame.len += need;
        frame.count += 1;
        debug_assert_eq!(header_len as u64, ENTRY_HEADER);
        let bytes = src;
        frame.sum.update(bytes);
        self.hold(store, at, &entry)?;
        self.hold(store, at + ENTRY_HEADER, bytes)?;
        self.open_ring_bytes += need;
        let inserted = self.layers.overlay.insert(
            target,
            OverlayEntry {
                generation: self.header.published + 1,
                at: at + ENTRY_HEADER,
                len: len32,
            },
        );
        debug_assert!(inserted, "room was made above");
        Ok(true)
    }

    /// With a bound on checkpoints, makes room in a full overlay for a range
    /// at `target` by bounded checkpoints: without it, the range starts an
    /// index, which puts everything published in place at once. Does nothing
    /// without a bound, or when only the open generation fills the overlay.
    fn make_overlay_room(
        &mut self,
        store: &mut dyn TileStore,
        target: u64,
        need: u64,
    ) -> Result<()> {
        if self.checkpoint_bytes.is_none() {
            return Ok(());
        }
        while self.layers.overlay.len() == self.layers.overlay.capacity()
            && self.layers.overlay.get(target).is_none()
            && self.header.published > self.header.checkpointed
        {
            // The open frame ends here, as before an index: a checkpoint
            // runs between frames.
            self.close_frame(store, false)?;
            self.checkpoint(store, need)?;
        }
        Ok(())
    }

    /// Buffers `bytes` for `at`, after what is held when it follows on;
    /// writes what is held first when it does not, and whenever the buffer
    /// fills.
    fn hold(&mut self, store: &mut dyn TileStore, at: u64, bytes: &[u8]) -> Result<()> {
        let mut done = 0usize;
        while done < bytes.len() {
            let to = at + done as u64;
            if self.held > 0 && self.held_at + self.held as u64 != to {
                self.write_held(store)?;
            }
            if self.held == 0 {
                self.held_at = to;
            }
            let n = (bytes.len() - done).min(self.copy.len() - self.held);
            self.copy[self.held..self.held + n].copy_from_slice(&bytes[done..done + n]);
            self.held += n;
            done += n;
            if self.held == self.copy.len() {
                self.write_held(store)?;
            }
        }
        Ok(())
    }

    /// Writes what the open frame holds in the buffer.
    fn write_held(&mut self, store: &mut dyn TileStore) -> Result<()> {
        if self.held > 0 {
            store.write_at(self.held_at, &self.copy[..self.held])?;
            self.held_at += self.held as u64;
            self.held = 0;
        }
        Ok(())
    }

    /// Opens a frame of at least `least` bytes at the next ring room.
    fn open_frame(&mut self, store: &mut dyn TileStore, least: u64) -> Result<()> {
        let at = self.place(store, least)?;
        let (room, _) = self.ring.room(self.kept_tail(), at);
        let reserved = room.min(self.frame_limit()).max(least);
        self.frame = Some(OpenFrame {
            at,
            len: FRAME_HEADER,
            reserved,
            count: 0,
            sum: wal::BodySum::new(self.header.rule),
        });
        self.open_ring_bytes += FRAME_HEADER;
        Ok(())
    }

    /// Seals the open frame: padding, header and checksum. The commit frame
    /// when `commit`.
    fn close_frame(&mut self, store: &mut dyn TileStore, commit: bool) -> Result<()> {
        let Some(mut frame) = self.frame.take() else {
            return Ok(());
        };
        // Padding, the session number when this frame is the first of a
        // generation of chained frames, and the checksum.
        let bound = self.bound();
        let session = bound.session();
        let kept = if session.is_some() {
            wal::SESSION_BYTES
        } else {
            0
        };
        let len = (frame.len + kept + 4).next_multiple_of(8);
        let pad = crate::width::small(len - 4 - kept - frame.len);
        let mut tail = [0u8; 16];
        let mut end = pad;
        if let Some(session) = session {
            tail[end..end + 4].copy_from_slice(&session.to_le_bytes());
            end += 4;
        }
        frame.sum.update(&tail[..end]);
        let header = frame_header(
            if commit { FRAME_COMMIT } else { 0 },
            self.header.published + 1,
            len,
            frame.count,
            self.space.requires,
        );
        let mut head = bound.hasher();
        head.update(&header);
        let crc = frame.sum.check(head);
        tail[end..end + 4].copy_from_slice(&crc.to_le_bytes());
        self.hold(store, self.ring.at(frame.at + frame.len), &tail[..end + 4])?;
        // The header goes in front of what is held when the whole frame is
        // still in the buffer, so a small frame is one write.
        let header_at = self.ring.at(frame.at);
        if self.held > 0
            && self.held_at == header_at + FRAME_HEADER
            && self.held + header.len() <= self.copy.len()
        {
            self.held_at = header_at;
            let hl = header.len();
            self.copy.copy_within(..self.held, hl);
            self.copy[..hl].copy_from_slice(&header);
            self.held += hl;
            self.write_held(store)?;
        } else {
            self.write_held(store)?;
            store.write_at(header_at, &header)?;
        }
        self.link = self.header.rule.link(crc);
        self.stats.frames += 1;
        self.open_ring_bytes += len - frame.len;
        self.cursor = frame.at + len;
        if self.cursor == self.ring.area() {
            self.cursor = 0;
        }
        Ok(())
    }

    /// Streams the rest of the open generation into an index. Everything
    /// published is put in place first: the open generation's index is then
    /// the only one a writer adds, and the regions earlier ones used are free.
    fn start_index(&mut self, store: &mut dyn TileStore) -> Result<()> {
        self.close_frame(store, false)?;
        self.settle(store)?;
        if self.header.published > self.header.checkpointed {
            self.checkpoint(store, u64::MAX)?;
        }
        debug_assert!(self.layers.indexes().len() < MAX_INDEXES);
        let generation = self.header.published + 1;
        let reclaimed = self.reclaimed();
        let space = &mut self.space;
        let cache = self
            .cache
            .get_mut()
            .map_err(|_| Error::InvalidMatrixLayout)?;
        let building = Building::new(cache, store, generation, &mut |store, len| {
            space.reserve(store, len, generation, reclaimed)
        })?;
        self.building = Some(building);
        self.stats.indexed += 1;
        self.note_space();
        Ok(())
    }

    /// Writes the range to overflow space and records it in the open index.
    fn stage_in_index(&mut self, store: &mut dyn TileStore, target: u64, src: &[u8]) -> Result<()> {
        let generation = self.header.published + 1;
        let reclaimed = self.reclaimed();
        let mut pending = Some((target, src));
        let mut head: [u8; 8];
        while let Some((target, src)) = pending.take() {
            let len = src.len() as u64;
            let at = self.space.reserve(store, len, generation, reclaimed)?;
            store.write_at(at, src)?;
            self.appended = true;
            let space = &mut self.space;
            let cache = self
                .cache
                .get_mut()
                .map_err(|_| Error::InvalidMatrixLayout)?;
            let building = self.building.as_mut().ok_or(Error::InvalidMatrixLayout)?;
            building.insert(
                cache,
                store,
                &mut |store, len| space.reserve(store, len, generation, reclaimed),
                target,
                at,
                crate::width::field32(crate::width::index(len)?)?,
            )?;
            // Pages written back now keep room for clean pages a read can
            // evict.
            if cache.dirty() > cache.pages() / 2 {
                cache.flush(store)?;
            }
            // A new region becomes the head of the list in the same
            // publication.
            if self.space.head_moved {
                self.space.head_moved = false;
                head = self.space.head.to_le_bytes();
                pending = Some((self.head_at, &head[..]));
            }
        }
        self.note_space();
        Ok(())
    }

    fn note_space(&mut self) {
        self.stats.overflow_appended = self.space.appended;
        self.stats.overflow_reused = self.space.reused;
    }
    /// Gives `len` bytes reading as zeros for new keyed heap pages, starting
    /// on a [`PAGE_ALIGN`] boundary of the file: free overflow space when a
    /// region has room, zeroed now, else a new record left as a hole, which
    /// takes disk space only as its pages are written. Either way nothing published
    /// points at it yet, so it is fresh until the next publication.
    pub(crate) fn place_record(
        &mut self,
        store: &mut dyn TileStore,
        kind: RecordKind,
        len: u64,
    ) -> Result<u64> {
        let at = match self.carve(store, len)? {
            Some(at) => {
                // The space held older data: zero all of it first.
                let mut done = 0u64;
                while done < len {
                    let n = crate::width::bounded(len - done, ZEROS.len());
                    store.write_at(at + done, &ZEROS[..n])?;
                    done += n as u64;
                }
                self.stats.carved += 1;
                let mut crc = crc32fast::Hasher::new();
                let mut done = 0u64;
                while done < len {
                    let n = crate::width::bounded(len - done, ZEROS.len());
                    crc.update(&ZEROS[..n]);
                    done += n as u64;
                }
                self.written_direct(at, len, crc.finalize());
                at
            }
            None => {
                // Room for the pages from the first boundary in the payload,
                // wherever the record's header puts it.
                let room = len + (PAGE_ALIGN - 1);
                let (payload, _) = self.append_hole_record(store, kind, room)?;
                payload.next_multiple_of(PAGE_ALIGN)
            }
        };
        Ok(at)
    }
    /// Writes `bytes` at `target` in place now, outside the ring: for bytes
    /// no generation a reader may hold can read (the slots of a tile no
    /// publication has written; its commit bitmap, staged through the ring,
    /// is what makes them visible). Durable with the next publication's
    /// barrier, before its commit frame.
    pub(crate) fn write_fresh(
        &mut self,
        store: &mut dyn TileStore,
        target: u64,
        bytes: &[u8],
    ) -> Result<()> {
        store.write_at(target, bytes)?;
        self.appended = true;
        // Nothing in the ring may change, but the generation that shows
        // these bytes must still be published.
        self.spilled = true;
        Ok(())
    }

    /// Ends the fresh space at the file's current end: what was appended so
    /// far is reached without any publication pointing at it (a matrix
    /// region, whose tiles are at computed positions), so it takes the ring
    /// like any published space.
    pub(crate) fn close_fresh(&mut self, store: &dyn TileSource) -> Result<()> {
        self.fresh_floor = store.len()?;
        Ok(())
    }

    /// Appends a record of `kind` whose `len` payload bytes are a hole (a
    /// matrix region's tiles), for the next publication to require. Returns
    /// its payload offset and the bytes its header and footer take.
    pub(crate) fn append_hole_record(
        &mut self,
        store: &mut dyn TileStore,
        kind: RecordKind,
        len: u64,
    ) -> Result<(u64, u64)> {
        let (at, framing) = store.append_hole(kind, len)?;
        self.space.requires = self.space.requires.max(
            at.checked_add(len)
                .ok_or(crate::Error::InvalidMatrixLayout)?,
        );
        self.appended = true;
        Ok((at, framing))
    }
    /// Calls `visit` with every published range not yet in place, in the
    /// order they are laid.
    #[cfg(feature = "mmap")]
    pub(crate) fn for_each_overlay(
        &self,
        store: &dyn TileSource,
        visit: &mut dyn FnMut(u64, OverlayEntry) -> Result<()>,
    ) -> Result<()> {
        let mut cache = self.cache()?;
        super::view::for_each_layered(
            &self.layers,
            &mut cache,
            store,
            self.checkpointed(),
            self.header.published,
            None,
            visit,
        )
    }

    /// Takes `len` bytes starting on a [`PAGE_ALIGN`] boundary from the end
    /// of the free space of the reclaimed overflow region with the least room
    /// that holds them, and stages the region's new carved count, which
    /// counts the bytes between their end and the space carved before. `None`
    /// when no region can.
    fn carve(&mut self, store: &mut dyn TileStore, len: u64) -> Result<Option<u64>> {
        let reclaimed = self.reclaimed();
        // The bytes a region gives up for `len` aligned ones at the end of
        // its free space.
        let taken = |region: &OverflowRegion| {
            let end = region.at + region.len - region.carved;
            let start = end.checked_sub(len)? / PAGE_ALIGN * PAGE_ALIGN;
            let taken = end - start;
            (taken <= region.free_room()).then_some(taken)
        };
        let Some((index, taken)) = self
            .space
            .regions()
            .iter()
            .enumerate()
            .filter(|(_, region)| region.generation <= reclaimed)
            .filter_map(|(index, region)| taken(region).map(|taken| (index, taken)))
            .min_by_key(|(index, _)| self.space.regions[*index].free_room())
        else {
            return Ok(None);
        };
        let region = &mut self.space.regions[index];
        region.carved += taken;
        let (region_at, next, region_len, carved) =
            (region.at, region.next, region.len, region.carved);
        self.stage(
            store,
            region_at,
            &encode_overflow_header(next, region_len, carved),
        )?;
        Ok(Some(region_at + region_len - carved))
    }

    /// Forgets everything staged since the last publication.
    #[cfg(test)]
    pub(crate) fn discard(&mut self) {
        let open = self.header.published + 1;
        self.layers
            .overlay
            .retain(|_, entry| entry.generation != open);
        if let Ok(cache) = self.cache.get_mut() {
            cache.forget(open);
        }
        self.frame = None;
        self.held = 0;
        self.building = None;
        self.spilled = false;
        self.checked = 0;
        self.runs = [const { None }; MAX_OPEN_RUNS];
        self.run_bytes = 0;
        self.link = None;
        // What is staged next is another attempt at the generation: its
        // frames must not follow on from frames of the one given up.
        self.session = Self::new_session();
        self.cursor = self.header.head;
        self.open_ring_bytes = 0;
        self.space.filling = None;
        self.space.streamed = 0;
    }
}
