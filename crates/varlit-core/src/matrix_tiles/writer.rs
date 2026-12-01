//! The matrix writer: tiles at computed positions in each block's region,
//! over the in-place storage [`RingStore`], which stages, publishes and
//! checkpoints the bytes.

use super::RecordKind;
use super::fresh::{self, FRESH_AREA_LEN, FreshArea};
use super::geometry::{
    Geometry, META_FIXED_LEN, META_FRESH_AT, META_OVERFLOW_HEAD_AT, Region, TileCoord,
};
use super::ring_store::RingStore;
use super::store::{TileSource, TileStore};
use super::unit_cache::UnitCache;
use super::view::{next_present_tile, read_regions};
use crate::{Error, Result};

pub(crate) struct TileWriter {
    pub(crate) geom: Geometry,
    pub(crate) meta: u64,
    pub(crate) engine: RingStore,
    /// This writer open, as tile headers it writes in place name it.
    pub(crate) session: u64,
    /// The metadata record's fresh-tile area, as last written.
    fresh: FreshArea,
    /// Tile headers and commit bitmaps as last read or staged.
    pub(crate) units: UnitCache,
}

/// Who first wrote a tile, as the writer sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TileState {
    /// Never written, or left by a session that crashed before publishing
    /// it: written in place, its header first.
    New,
    /// First written in place by this session's open generation.
    Created,
    /// Written by a published generation: changed through the ring.
    Published,
}

impl TileWriter {
    /// Lays out a new matrix: the metadata record, a ring of `ring_len`
    /// bytes, then each block's region (chunk 0) as holes. Returns the
    /// writer; the metadata payload offset is `meta`.
    pub(crate) fn create(
        store: &mut dyn TileStore,
        mut geom: Geometry,
        ring_len: u64,
        creation_id: [u8; 16],
    ) -> Result<Self> {
        let mut fixed = [0u8; crate::width::small(META_FIXED_LEN)];
        // The ring record follows the metadata record; its payload offset is
        // only known once appended, so the metadata is appended with a
        // placeholder and its fixed part rewritten.
        geom.encode_meta((0, ring_len), creation_id, &mut fixed);
        let meta = store.append_zeroed(RecordKind::Meta, &fixed, geom.meta_len())?;
        let mut engine = RingStore::create(store, ring_len, meta + META_OVERFLOW_HEAD_AT)?;
        geom.encode_meta((engine.ring.base, engine.ring.len), creation_id, &mut fixed);
        store.write_at(meta, &fixed)?;
        for block in 0..geom.blocks.len() {
            let per_record = geom.per_record(block, store.record_limit())?;
            let tiles = geom.chunk_tiles(block, 0)?;
            let (base, stride) =
                append_region(&mut engine, store, &geom, block, per_record, tiles, None)?;
            let region = Region {
                per_record,
                stride,
                base,
            };
            let extent = geom.blocks[block].extent;
            let mut entry = [0u8; 40];
            entry[0..8].copy_from_slice(&per_record.to_le_bytes());
            entry[8..16].copy_from_slice(&stride.to_le_bytes());
            entry[16..24].copy_from_slice(&extent[0].to_le_bytes());
            entry[24..32].copy_from_slice(&extent[1].to_le_bytes());
            entry[32..40].copy_from_slice(&base.to_le_bytes());
            store.write_at(meta + geom.region_at(block), &entry)?;
            geom.blocks[block].region = region;
        }
        // Readers reach every tile of a region by its position, published or
        // not: writes into it go through the ring from the start.
        engine.close_fresh(store)?;
        store.sync()?;
        let units = UnitCache::new(&geom)?;
        Ok(Self {
            geom,
            meta,
            engine,
            session: fresh::new_session(),
            fresh: FreshArea::default(),
            units,
        })
    }

    /// Opens an existing matrix for writing; see [`RingStore::open`].
    pub(crate) fn open(store: &mut dyn TileStore, mut geom: Geometry, meta: u64) -> Result<Self> {
        let mut fixed = [0u8; crate::width::small(META_FIXED_LEN)];
        store.read_at(meta, &mut fixed)?;
        let ring = geom.decode_meta(&fixed)?;
        // Region entries are written once, at create, before the first sync.
        read_regions(&mut geom, meta, &mut |at, buf| store.read_at(at, buf))?;
        let engine = RingStore::open(store, ring, meta + META_OVERFLOW_HEAD_AT)?;
        let mut area = [0u8; crate::width::small(FRESH_AREA_LEN)];
        store.read_at(meta + META_FRESH_AT, &mut area)?;
        let units = UnitCache::new(&geom)?;
        let mut writer = Self {
            geom,
            meta,
            engine,
            session: fresh::new_session(),
            fresh: FreshArea::decode(&area)?,
            units,
        };
        // A session crashed while writing tiles in place for a generation it
        // never published: this session publishes that generation now, so
        // only its own tiles of it are there.
        let (started, _) = writer.fresh.started;
        if started > writer.engine.published() {
            if !writer.fresh.regenerate(started, writer.session) {
                writer.clear_regenerated(store)?;
                writer.fresh.regenerate(started, writer.session);
            }
            writer.write_fresh_area(store)?;
        }
        Ok(writer)
    }

    /// Writes the fresh-tile area in place and syncs.
    fn write_fresh_area(&mut self, store: &mut dyn TileStore) -> Result<()> {
        let mut area = [0u8; crate::width::small(FRESH_AREA_LEN)];
        self.fresh.encode(&mut area);
        store.write_at(self.meta + META_FRESH_AT, &area)?;
        store.sync()
    }

    /// Records, durably, that this session writes tiles in place for its
    /// open generation: once per generation, before the first such write.
    pub(crate) fn begin_fresh(&mut self, store: &mut dyn TileStore) -> Result<()> {
        let open = (self.engine.published() + 1, self.session);
        if self.fresh.started != open {
            self.fresh.started = open;
            self.write_fresh_area(store)?;
        }
        Ok(())
    }

    /// Who first wrote the tile whose header is `header`.
    pub(crate) fn state(&self, header: &[u8]) -> TileState {
        let open = self.engine.published() + 1;
        match fresh::created(header) {
            Some((generation, session)) if generation == open && session == self.session => {
                TileState::Created
            }
            Some((generation, session))
                if generation < open && self.fresh.admits(generation, session) =>
            {
                TileState::Published
            }
            _ => TileState::New,
        }
    }

    /// Clears every tile a crashed session left (one the area's entries rule
    /// out), so the entries can go: run when the list is full.
    fn clear_regenerated(&mut self, store: &mut dyn TileStore) -> Result<()> {
        self.units.clear();
        let zeros = [0u8; 4096];
        for block in 0..self.geom.blocks.len() {
            let mut from = 0;
            loop {
                let fresh = self.fresh;
                let found = next_present_tile(
                    &self.geom,
                    self.meta,
                    block,
                    from,
                    &mut |at, buf| self.engine.read(store, at, buf),
                    &mut |header| {
                        fresh::created(header)
                            .is_some_and(|(generation, session)| !fresh.admits(generation, session))
                    },
                )?;
                let Some((at, tile)) = found else {
                    break;
                };
                // Never published, so in place only: the whole tile goes,
                // so no slot can come back through a rebuild.
                let tile_bytes = self.geom.blocks[block].tile_bytes();
                let mut done = 0u64;
                while done < tile_bytes {
                    let n = crate::width::bounded(tile_bytes - done, zeros.len());
                    store.write_at(tile + done, &zeros[..n])?;
                    done += n as u64;
                }
                from = at + 1;
            }
        }
        store.sync()?;
        self.fresh.clear_entries();
        Ok(())
    }

    /// Forgets everything staged since the last publication.
    #[cfg(test)]
    pub(crate) fn discard(&mut self) {
        self.engine.discard();
        self.units.clear();
    }

    /// The payload offset of `block`'s tile `coord`. In a growing matrix, a
    /// chunk not allocated yet is appended when `create` (its offset staged
    /// with the publication), and is `None` otherwise.
    pub(crate) fn tile(
        &mut self,
        store: &mut dyn TileStore,
        block: usize,
        coord: TileCoord,
        create: bool,
    ) -> Result<Option<u64>> {
        let (chunk, index) = self.geom.locate_tile(block, coord)?;
        let base = if chunk == 0 {
            self.geom.blocks[block].region.base
        } else {
            let at = self.meta + self.geom.chunk_at(block, chunk);
            let mut entry = [0u8; 8];
            self.engine.read(store, at, &mut entry)?;
            match u64::from_le_bytes(entry) {
                0 if !create => return Ok(None),
                0 => {
                    let region = self.geom.blocks[block].region;
                    let tiles = self.geom.chunk_tiles(block, chunk)?;
                    let (base, _) = append_region(
                        &mut self.engine,
                        store,
                        &self.geom,
                        block,
                        region.per_record,
                        tiles,
                        Some(region.stride),
                    )?;
                    self.engine.stage(store, at, &base.to_le_bytes())?;
                    base
                }
                base => base,
            }
        };
        self.geom.tile_at(block, base, index).map(Some)
    }

    /// The payload offset of `block`'s tile `coord` if its chunk exists
    /// (for `&self` reads).
    pub(crate) fn find(
        &self,
        store: &dyn TileSource,
        block: usize,
        coord: TileCoord,
    ) -> Result<Option<u64>> {
        let (chunk, index) = self.geom.locate_tile(block, coord)?;
        let base = if chunk == 0 {
            self.geom.blocks[block].region.base
        } else {
            let mut entry = [0u8; 8];
            self.engine.read(
                store,
                self.meta + self.geom.chunk_at(block, chunk),
                &mut entry,
            )?;
            match u64::from_le_bytes(entry) {
                0 => return Ok(None),
                base => base,
            }
        };
        self.geom.tile_at(block, base, index).map(Some)
    }

    /// The first present tile of `block` at global position `from` or later
    /// (`tile row * tile columns + tile column`): `(position, payload offset)`.
    pub(crate) fn next_tile(
        &self,
        store: &dyn TileSource,
        block: usize,
        from: u64,
    ) -> Result<Option<(u64, u64)>> {
        next_present_tile(
            &self.geom,
            self.meta,
            block,
            from,
            &mut |at, buf| self.engine.read(store, at, buf),
            &mut |header| self.state(header) != TileState::New,
        )
    }

    /// Calls `visit` with every present tile of `block`.
    pub(crate) fn for_each_tile_ref(
        &self,
        store: &dyn TileSource,
        block: usize,
        visit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        let mut from = 0;
        while let Some((at, tile)) = self.next_tile(store, block, from)? {
            visit(tile)?;
            from = at + 1;
        }
        Ok(())
    }
}

/// Appends `tiles` tiles of `block` as hole records of `per_record` tiles
/// each, one after another, and returns the first record's payload offset
/// and the stride: the bytes from one record's payload to the next, which is
/// a full record (`per_record` tiles and the record's header and footer)
/// whatever the number of records, so every chunk of a growing matrix has the
/// same stride as chunk 0. `expected` is the block's stride when it is
/// already known; a chunk laid out otherwise is refused.
fn append_region(
    engine: &mut RingStore,
    store: &mut dyn TileStore,
    geom: &Geometry,
    block: usize,
    per_record: u64,
    tiles: u64,
    expected: Option<u64>,
) -> Result<(u64, u64)> {
    let tile = geom.blocks[block].tile_bytes();
    let full = per_record
        .checked_mul(tile)
        .ok_or(Error::InvalidMatrixLayout)?;
    let records = tiles.div_ceil(per_record);
    let mut base = 0;
    let mut stride = expected;
    for j in 0..records {
        let count = per_record.min(tiles - j * per_record);
        let len = count.checked_mul(tile).ok_or(Error::InvalidMatrixLayout)?;
        let (at, framing) = engine.append_hole_record(store, RecordKind::Tile, len)?;
        let this = full
            .checked_add(framing)
            .ok_or(Error::InvalidMatrixLayout)?;
        if *stride.get_or_insert(this) != this {
            return Err(Error::InvalidMatrixLayout);
        }
        if j == 0 {
            base = at;
        } else if Some(at) != j.checked_mul(this).and_then(|off| off.checked_add(base)) {
            return Err(Error::InvalidMatrixLayout);
        }
    }
    Ok((base, stride.ok_or(Error::InvalidMatrixLayout)?))
}
