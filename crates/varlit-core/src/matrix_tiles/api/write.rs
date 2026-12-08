// Writes of a [`TiledMatrix`]: cells and runs staged through the ring, and
// their commit bits.

// Included by `api.rs`, whose module it shares.

/// Zeros a cleared tile is written from.
static ZERO_PAGE: [u8; 4096] = [0; 4096];

impl TiledMatrix {
    /// Stores `payload` as `key`'s slot and clears its commit bit: a
    /// rewritten cell is invisible until committed again.
    pub(crate) fn write_cell(
        &mut self,
        store: &mut dyn TileStore,
        block_id: u32,
        key: MatrixKey,
        payload: &[u8],
    ) -> Result<()> {
        self.geom.check_key(self.block_index(block_id)?, key)?;
        let block = self.block_index(block_id)?;
        let geom = self.geom.blocks[block];
        if payload.len() as u64 != geom.stride {
            return Err(Error::MatrixSizeMismatch {
                expected: geom.stride,
                actual: payload.len() as u64,
            });
        }
        let (coord, slot) = geom.locate(key);
        let tile = self
            .writer()?
            .tile(store, block, coord, true)?
            .ok_or(Error::InvalidMatrixLayout)?;
        self.with_scratch(|this, scratch| {
            let state = this.writable_unit(store, geom, tile, Some(coord), &mut scratch.bitmap)?;
            let bytes = sized(&mut scratch.slot, geom.slot_len())?;
            bytes[..payload.len()].copy_from_slice(payload);
            let crc = crc32fast::hash(payload);
            bytes[payload.len()..].copy_from_slice(&crc.to_le_bytes());
            this.write_slots(store, tile + geom.slot_at(slot), state, geom, bytes)?;
            this.update_bit(store, geom, (tile, state), slot, false, &mut scratch.bitmap)
        })
    }

    /// Writes `key`'s cell and commits it: [`Self::write_cell`] then
    /// [`Self::commit_cell`] in one step.
    ///
    /// The tile is found once, the slot is staged once, and nothing is read
    /// back: the value is the one just encoded, so the checksum the commit
    /// would verify is the one computed here. The commit bitmap is read once
    /// and staged only when the bit changes, so updating a committed cell
    /// stages its slot and nothing else.
    pub(crate) fn put_cell(
        &mut self,
        store: &mut dyn TileStore,
        block_id: u32,
        key: MatrixKey,
        payload: &[u8],
    ) -> Result<()> {
        self.geom.check_key(self.block_index(block_id)?, key)?;
        let block = self.block_index(block_id)?;
        let geom = self.geom.blocks[block];
        if payload.len() as u64 != geom.stride {
            return Err(Error::MatrixSizeMismatch {
                expected: geom.stride,
                actual: payload.len() as u64,
            });
        }
        let (coord, slot) = geom.locate(key);
        let tile = self
            .writer()?
            .tile(store, block, coord, true)?
            .ok_or(Error::InvalidMatrixLayout)?;
        self.with_scratch(|this, scratch| {
            let state = this.writable_unit(store, geom, tile, Some(coord), &mut scratch.bitmap)?;
            let bytes = sized(&mut scratch.slot, geom.slot_len())?;
            bytes[..payload.len()].copy_from_slice(payload);
            let crc = crc32fast::hash(payload);
            bytes[payload.len()..].copy_from_slice(&crc.to_le_bytes());
            this.write_slots(store, tile + geom.slot_at(slot), state, geom, bytes)?;
            this.update_bit(store, geom, (tile, state), slot, true, &mut scratch.bitmap)
        })
    }

    /// The key `offset` cells after `start` in `block_id`'s storage order
    /// (row after row of the keyspace); an error when either is outside the
    /// matrix.
    pub(crate) fn run_key(
        &self,
        block_id: u32,
        start: MatrixKey,
        offset: u64,
    ) -> Result<MatrixKey> {
        let block = self.block_index(block_id)?;
        self.geom.check_key(block, start)?;
        let width = self.geom.blocks[block].extent[1];
        let at = start
            .scan
            .checked_mul(width)
            .and_then(|at| at.checked_add(start.ch))
            .and_then(|at| at.checked_add(offset))
            .ok_or(Error::InvalidMatrixLayout)?;
        let key = MatrixKey::new(at / width, at % width);
        self.geom.check_key(block, key)?;
        Ok(key)
    }

    /// Writes and commits a run of cells: `payloads` holds consecutive
    /// cells' payloads in storage order (row after row of the keyspace) from
    /// `start`. Equivalent to [`Self::write_cell`] then [`Self::commit_cell`]
    /// on each cell, but each stretch of the run that lies in one tile row is
    /// staged as one range, and each tile's commit bitmap is read and staged
    /// once for the stretches it holds. Slots stream through the handle's
    /// cell buffer in pieces of at most [`RUN_PIECE_BYTES`].
    pub(crate) fn write_run(
        &mut self,
        store: &mut dyn TileStore,
        block_id: u32,
        start: MatrixKey,
        payloads: &[u8],
    ) -> Result<()> {
        let block = self.block_index(block_id)?;
        let geom = self.geom.blocks[block];
        let stride = crate::width::index(geom.stride)?;
        if stride == 0 || !payloads.len().is_multiple_of(stride) {
            return Err(Error::MatrixSizeMismatch {
                expected: geom.stride,
                actual: payloads.len() as u64,
            });
        }
        let cells = (payloads.len() / stride) as u64;
        if cells == 0 {
            return Ok(());
        }
        let width = self.geom.blocks[block].extent[1];
        let first = start
            .scan
            .checked_mul(width)
            .and_then(|at| at.checked_add(start.ch))
            .ok_or(Error::InvalidMatrixLayout)?;
        let last = first
            .checked_add(cells - 1)
            .ok_or(Error::InvalidMatrixLayout)?;
        self.geom.check_key(self.block_index(block_id)?, start)?;
        self.geom.check_key(
            self.block_index(block_id)?,
            MatrixKey::new(last / width, last % width),
        )?;
        let slot_len = crate::width::index(geom.slot_len())?;
        let piece_cells = (RUN_PIECE_BYTES / slot_len).max(1);
        self.with_scratch(|this, scratch| {
            // The tile whose header and bitmap are held in `scratch.bitmap`,
            // changed and not staged yet, and whether it was never written
            // (its header is staged with the bitmap).
            let mut held: Option<(u64, TileState)> = None;
            let mut done = 0u64;
            while done < cells {
                let at = first + done;
                let key = MatrixKey::new(at / width, at % width);
                let (coord, slot) = geom.locate(key);
                // This stretch: the rest of the cell's tile row, of the
                // keyspace row and of the run. A tile as wide as the block
                // holds consecutive rows back to back, so the stretch then
                // runs on to the end of the tile.
                let stretch = if geom.tile[1] == width {
                    (geom.cells() - slot).min(cells - done)
                } else {
                    let in_tile_row = geom.tile[1] - key.ch % geom.tile[1];
                    let in_row = width - key.ch;
                    in_tile_row.min(in_row).min(cells - done)
                };
                let tile = this
                    .writer()?
                    .tile(store, block, coord, true)?
                    .ok_or(Error::InvalidMatrixLayout)?;
                if held.is_some_and(|(held, _)| held != tile) {
                    let (previous, previous_state) = held.take().expect("held");
                    this.stage_unit(store, geom, (previous, previous_state), &scratch.bitmap)?;
                }
                if held.is_none() {
                    let state =
                        this.writable_unit(store, geom, tile, Some(coord), &mut scratch.bitmap)?;
                    held = Some((tile, state));
                }
                let state = held.expect("held").1;
                let mut put = 0u64;
                while put < stretch {
                    let n = crate::width::index((stretch - put).min(piece_cells as u64))?;
                    let bytes = sized(&mut scratch.slot, (n * slot_len) as u64)?;
                    for (i, slot_bytes) in bytes.chunks_exact_mut(slot_len).enumerate() {
                        let cell = crate::width::index(done + put)? + i;
                        let payload = &payloads[cell * stride..(cell + 1) * stride];
                        slot_bytes[..stride].copy_from_slice(payload);
                        slot_bytes[stride..]
                            .copy_from_slice(&crc32fast::hash(payload).to_le_bytes());
                    }
                    this.write_slots(store, tile + geom.slot_at(slot + put), state, geom, bytes)?;
                    put += n as u64;
                }
                let header = crate::width::index(geom.bitmap_at())?;
                let unit = &mut scratch.bitmap
                    [header..header + crate::width::index(geom.bitmap_unit_len())?];
                for i in 0..stretch {
                    let bit_at = slot + i;
                    unit[(bit_at / 8) as usize] |= 1u8 << (bit_at % 8);
                }
                seal_bitmap(unit);
                done += stretch;
            }
            if let Some((tile, state)) = held {
                this.stage_unit(store, geom, (tile, state), &scratch.bitmap)?;
            }
            Ok(())
        })
    }

    /// Reads `tile`'s header and commit bitmap unit into `buf` (the header
    /// first, the unit at [`BlockGeom::bitmap_at`]) and says who first wrote
    /// the tile. A tile never written (or left by a crashed session) reads
    /// as a fresh header for `coord`, when given, and an empty unit.
    ///
    /// A tile a crashed session left is cleared in place first, slots and
    /// all, when `coord` names it for a write: none of its bytes may come
    /// back, not even through a rebuild from the slots' checksums.
    fn writable_unit(
        &mut self,
        store: &mut dyn TileStore,
        geom: BlockGeom,
        tile: u64,
        coord: Option<TileCoord>,
        buf: &mut Vec<u8>,
    ) -> Result<TileState> {
        let header = crate::width::index(geom.bitmap_at())?;
        let bytes = sized(buf, geom.bitmap_at() + geom.bitmap_unit_len())?;
        // The unit as this writer last read or staged it, or from its view.
        let cached = match self.writer()?.units.get(tile, bytes.len()) {
            Some(unit) => {
                bytes.copy_from_slice(unit);
                true
            }
            None => false,
        };
        if !cached {
            self.read(store, tile, bytes)?;
        }
        let writer = self.writer()?;
        let state = writer.state(&bytes[..header]);
        if state != TileState::New {
            checked_bitmap(&bytes[header..])?;
            if !cached {
                writer.units.put(tile, bytes);
            }
            return Ok(state);
        }
        writer.units.forget(tile);
        let left = super::fresh::created(&bytes[..header]).is_some();
        bytes.fill(0);
        if let Some(coord) = coord {
            if left {
                writer.begin_fresh(store)?;
                let tile_bytes = geom.tile_bytes();
                let mut done = 0u64;
                while done < tile_bytes {
                    let n = crate::width::bounded(tile_bytes - done, ZERO_PAGE.len());
                    writer
                        .engine
                        .write_fresh(store, tile + done, &ZERO_PAGE[..n])?;
                    done += n as u64;
                }
            }
            let open = writer.engine.published() + 1;
            bytes[..header].copy_from_slice(&geom.empty_tile_header(coord, open, writer.session));
        }
        Ok(state)
    }

    /// Writes bytes of a tile in `state` at `at`: in place at once when no
    /// publication has written the tile (a reader sees it only once its
    /// generation is published), else through the ring. `unit` says whether
    /// they are the header and bitmap, staged as one range; slots go one at a
    /// time, so every range staged at a slot is that slot.
    fn write_tile_bytes(
        &mut self,
        store: &mut dyn TileStore,
        at: u64,
        state: TileState,
        unit_of: Option<BlockGeom>,
        bytes: &[u8],
    ) -> Result<()> {
        let writer = self.writer()?;
        if state != TileState::Published {
            writer.begin_fresh(store)?;
            return writer.engine.write_fresh(store, at, bytes);
        }
        match unit_of {
            None => writer.engine.stage(store, at, bytes),
            Some(geom) => {
                let slot_len = crate::width::index(geom.slot_len())?;
                for (i, slot) in bytes.chunks_exact(slot_len).enumerate() {
                    writer
                        .engine
                        .stage(store, at + (i * slot_len) as u64, slot)?;
                }
                Ok(())
            }
        }
    }

    /// Writes slot bytes at `at` in a tile in `state`.
    fn write_slots(
        &mut self,
        store: &mut dyn TileStore,
        at: u64,
        state: TileState,
        geom: BlockGeom,
        bytes: &[u8],
    ) -> Result<()> {
        self.write_tile_bytes(store, at, state, Some(geom), bytes)
    }

    /// Writes the header and commit bitmap unit held in `buf` (see
    /// [`Self::writable_unit`]) as one range: always the same range, so
    /// ranges staged at one place never partly overlap.
    fn stage_unit(
        &mut self,
        store: &mut dyn TileStore,
        geom: BlockGeom,
        (tile, state): (u64, TileState),
        buf: &[u8],
    ) -> Result<()> {
        let end = crate::width::index(geom.bitmap_at() + geom.bitmap_unit_len())?;
        let staged = self.write_tile_bytes(store, tile, state, None, &buf[..end]);
        let units = &mut self.writer()?.units;
        match staged {
            Ok(()) => units.put(tile, &buf[..end]),
            Err(_) => units.forget(tile),
        }
        staged
    }

    /// Sets or clears `slot`'s commit bit in the unit [`Self::writable_unit`]
    /// read into `buf`, and stages it when it changed or the tile is new.
    fn update_bit(
        &mut self,
        store: &mut dyn TileStore,
        geom: BlockGeom,
        (tile, state): (u64, TileState),
        slot: u64,
        value: bool,
        buf: &mut [u8],
    ) -> Result<()> {
        let header = crate::width::index(geom.bitmap_at())?;
        let unit = &mut buf[header..header + crate::width::index(geom.bitmap_unit_len())?];
        if bit(unit, slot) == value && state != TileState::New {
            return Ok(());
        }
        let byte = (slot / 8) as usize;
        let mask = 1u8 << (slot % 8);
        if value {
            unit[byte] |= mask;
        } else {
            unit[byte] &= !mask;
        }
        seal_bitmap(unit);
        self.stage_unit(store, geom, (tile, state), buf)
    }

    /// Sets or clears the commit bit of an existing cell's `slot`.
    fn set_bit(
        &mut self,
        store: &mut dyn TileStore,
        geom: BlockGeom,
        tile: u64,
        slot: u64,
        value: bool,
        buf: &mut Vec<u8>,
    ) -> Result<()> {
        match self.writable_unit(store, geom, tile, None, buf)? {
            // No cell of a tile never written has a bit to change.
            TileState::New => Ok(()),
            state => self.update_bit(store, geom, (tile, state), slot, value, buf),
        }
    }

    /// Sets `key`'s commit bit. The cell must hold a written slot.
    pub(crate) fn commit_cell(
        &mut self,
        store: &mut dyn TileStore,
        block_id: u32,
        key: MatrixKey,
    ) -> Result<()> {
        let Some((geom, tile, slot)) = self.slot_of(store, block_id, key)? else {
            return Err(Error::MatrixCellNotWritten);
        };
        self.with_scratch(|this, scratch| {
            let bytes = sized(&mut scratch.slot, geom.slot_len())?;
            this.read(store, tile + geom.slot_at(slot), bytes)?;
            let (payload, crc) = bytes.split_at(crate::width::index(geom.stride)?);
            let stored = u32::from_le_bytes(crc.try_into().expect("four"));
            if stored != crc32fast::hash(payload) {
                // All zero: never written, or cleared. Anything else: damaged.
                return Err(if bytes.iter().all(|byte| *byte == 0) {
                    Error::MatrixCellNotWritten
                } else {
                    Error::MatrixChecksumMismatch {
                        offset: tile + geom.slot_at(slot),
                        expected: stored,
                        actual: crc32fast::hash(payload),
                    }
                });
            }
            this.set_bit(store, geom, tile, slot, true, &mut scratch.bitmap)
        })
    }

    /// Clears `key`'s commit bit. Its bytes stay, so committing it again
    /// without a new write publishes the value it held.
    pub(crate) fn clear_cell(
        &mut self,
        store: &mut dyn TileStore,
        block_id: u32,
        key: MatrixKey,
    ) -> Result<()> {
        let Some((geom, tile, slot)) = self.slot_of(store, block_id, key)? else {
            return Ok(());
        };
        self.with_scratch(|this, scratch| {
            this.set_bit(store, geom, tile, slot, false, &mut scratch.bitmap)
        })
    }

    pub(crate) fn clear_cell_by_category(
        &mut self,
        store: &mut dyn TileStore,
        category: &str,
        key: MatrixKey,
    ) -> Result<()> {
        let block_id = self.names.blocks[self.category_block(category)?].0;
        self.clear_cell(store, block_id, key)
    }

    /// Clears every commit bit of `category`. Returns how many were set.
    pub(crate) fn clear_category(
        &mut self,
        store: &mut dyn TileStore,
        category: &str,
    ) -> Result<u64> {
        let block = self.category_block(category)?;
        let geom = self.geom.blocks[block];
        self.with_scratch(|this, scratch| {
            let mut cleared = 0u64;
            let mut from = 0u64;
            while let Some((key, tile)) = this.next_tile(store, block, from)? {
                // Unchecked: clearing is also how a damaged bitmap is
                // recovered.
                let header = crate::width::index(geom.bitmap_at())?;
                let bytes = sized(
                    &mut scratch.bitmap,
                    geom.bitmap_at() + geom.bitmap_unit_len(),
                )?;
                this.read(store, tile, bytes)?;
                let state = this.writer_ref()?.state(&bytes[..header]);
                let unit = &mut bytes[header..];
                let bits = crate::width::index(geom.bitmap_len())?;
                let set: u64 = unit[..bits]
                    .iter()
                    .map(|byte| u64::from(byte.count_ones()))
                    .sum();
                if set > 0 {
                    cleared += set;
                    unit[..bits].fill(0);
                    seal_bitmap(unit);
                    this.stage_unit(store, geom, (tile, state), &scratch.bitmap)?;
                }
                let Some(next) = key.checked_add(1) else {
                    break;
                };
                from = next;
            }
            Ok(cleared)
        })
    }

    /// Sets the commit bit of every written cell of `block_id` whose
    /// checksum holds. Returns how many cells are committed afterwards.
    pub(crate) fn rebuild_commit_from_crc(
        &mut self,
        store: &mut dyn TileStore,
        block_id: u32,
    ) -> Result<u64> {
        let block = self.block_index(block_id)?;
        let geom = self.geom.blocks[block];
        self.with_scratch(|this, scratch| {
            let mut committed = 0u64;
            let mut from = 0u64;
            let slot_len = geom.slot_len();
            // Slots are checked a run at a time, through the slot buffer.
            let run = (scratch.slots.len() as u64 / slot_len).max(1);
            while let Some((key, tile)) = this.next_tile(store, block, from)? {
                // Unchecked: the bitmap is rebuilt whole, damaged or not.
                let header = crate::width::index(geom.bitmap_at())?;
                let bytes = sized(
                    &mut scratch.bitmap,
                    geom.bitmap_at() + geom.bitmap_unit_len(),
                )?;
                this.read(store, tile, bytes)?;
                let state = this.writer_ref()?.state(&bytes[..header]);
                let unit = &mut bytes[header..];
                let bits = crate::width::index(geom.bitmap_len())?;
                unit[..bits].fill(0);
                let mut first = 0u64;
                while first < geom.cells() {
                    let count = run.min(geom.cells() - first);
                    let slots = sized(&mut scratch.slots, count * slot_len)?;
                    this.read(store, tile + geom.slot_at(first), slots)?;
                    for (index, piece) in slots
                        .chunks_exact(crate::width::index(slot_len)?)
                        .enumerate()
                    {
                        let slot = first + index as u64;
                        let (payload, crc) = piece.split_at(crate::width::index(geom.stride)?);
                        if u32::from_le_bytes(crc.try_into().expect("four"))
                            == crc32fast::hash(payload)
                        {
                            unit[(slot / 8) as usize] |= 1 << (slot % 8);
                            committed += 1;
                        }
                    }
                    first += count;
                }
                seal_bitmap(unit);
                this.stage_unit(store, geom, (tile, state), &scratch.bitmap)?;
                let Some(next) = key.checked_add(1) else {
                    break;
                };
                from = next;
            }
            Ok(committed)
        })
    }

    /// Committed and total of any commit category, for resume signals: the
    /// cells of a cell category, the channels of a per-channel one, the one
    /// flag of a single one.
    pub(crate) fn progress(&self, source: &dyn TileSource, category: &str) -> Result<(u64, u64)> {
        if self.names.singles.iter().any(|(name, _)| *name == category) {
            return Ok((u64::from(self.is_single_committed(source, category)?), 1));
        }
        if let Some((_, at, channels)) = self
            .names
            .per_channel
            .iter()
            .find(|(name, ..)| *name == category)
        {
            // Counted a page of bits at a time.
            let len = channels.div_ceil(8);
            let mut page = [0u8; 256];
            let mut committed = 0u64;
            let mut done = 0u64;
            while done < len {
                let n = crate::width::bounded(len - done, page.len());
                self.read(source, self.meta + at + done, &mut page[..n])?;
                committed += page[..n]
                    .iter()
                    .map(|byte| u64::from(byte.count_ones()))
                    .sum::<u64>();
                done += n as u64;
                // Bits past the last channel are never set, but a damaged
                // byte must not count them.
                if done == len && channels % 8 != 0 {
                    let last = page[n - 1] >> (channels % 8);
                    committed -= u64::from(last.count_ones());
                }
            }
            return Ok((committed, *channels));
        }
        self.cell_progress(source, category)
    }

    fn cell_progress(&self, source: &dyn TileSource, category: &str) -> Result<(u64, u64)> {
        let block = self.category_block(category)?;
        let geom = self.geom.blocks[block];
        let mut committed = 0u64;
        let mut rows = geom.extent[0];
        let mut scratch = self.scratch()?;
        let mut from = 0u64;
        while let Some((key, tile)) = self.next_tile(source, block, from)? {
            let unit = self.bitmap_unit(source, geom, tile, &mut scratch.bitmap)?;
            committed += unit[..crate::width::index(geom.bitmap_len())?]
                .iter()
                .map(|byte| u64::from(byte.count_ones()))
                .sum::<u64>();
            if geom.growing {
                let mut header = [0u8; 32];
                self.read(source, tile, &mut header)?;
                let row = u64::from_le_bytes(header[16..24].try_into().expect("eight"));
                // The header is read here without its checksum: a row it
                // names is only ever a larger extent, never an overflow.
                rows = rows.max(row.saturating_add(1).saturating_mul(geom.tile[0]));
            }
            let Some(next) = key.checked_add(1) else {
                break;
            };
            from = next;
        }
        let total = rows
            .checked_mul(geom.extent[1])
            .ok_or(Error::InvalidMatrixLayout)?;
        Ok((committed, total))
    }

    pub(crate) fn resume_signal(
        &self,
        source: &dyn TileSource,
        category: &str,
    ) -> Result<MatrixResumeSignal> {
        let (committed, total) = self.progress(source, category)?;
        Ok(if committed == 0 || committed == total {
            MatrixResumeSignal::Clean
        } else {
            MatrixResumeSignal::Partial { committed, total }
        })
    }
}
