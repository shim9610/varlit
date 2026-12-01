//! The matrix writer's cache of tile units: each tile's header and commit
//! bitmap as the writer last read or staged them, so a cell write finds its
//! tile's unit without reading the file.
//!
//! Fixed when the writer opens: at most [`UNIT_CACHE_SLOTS`] units and
//! [`UNIT_CACHE_BYTES`] bytes, fewer for a matrix with fewer tiles, each
//! slot chosen by the tile's offset (a newer unit replaces the one there).
//! Every unit the writer stages passes through [`UnitCache::put`], so a
//! cached unit is the one a read through the writer's view would return.

use super::geometry::Geometry;
use crate::{Error, Result};

/// The most units the cache holds.
pub(crate) const UNIT_CACHE_SLOTS: u64 = 4096;
/// The most bytes the cached units take.
pub(crate) const UNIT_CACHE_BYTES: u64 = 256 * 1024;

pub(crate) struct UnitCache {
    /// Per slot, the tile offset its unit belongs to plus one; 0 when empty.
    tags: Box<[u64]>,
    units: Box<[u8]>,
    unit_len: usize,
}

impl UnitCache {
    /// A cache for `geom`'s tiles: room for one unit per tile of each
    /// block's first chunk, within the fixed bounds. Empty (caching
    /// nothing) when one unit is larger than the byte bound.
    pub(crate) fn new(geom: &Geometry) -> Result<Self> {
        let mut unit_len = 0u64;
        let mut tiles = 0u64;
        for (block, b) in geom.blocks.iter().enumerate() {
            unit_len = unit_len.max(b.bitmap_at() + b.bitmap_unit_len());
            tiles = tiles.saturating_add(geom.chunk_tiles(block, 0)?);
        }
        let slots = UNIT_CACHE_BYTES
            .checked_div(unit_len)
            .map_or(0, |fit| fit.min(tiles).min(UNIT_CACHE_SLOTS));
        let slots = crate::width::index(slots)?;
        let unit_len = crate::width::index(unit_len)?;
        Ok(Self {
            tags: zeroed(slots, "matrix tile unit tags")?,
            units: zeroed(slots * unit_len, "matrix tile unit cache")?,
            unit_len,
        })
    }

    fn slot(&self, tile: u64) -> Option<usize> {
        if self.tags.is_empty() {
            return None;
        }
        // Tiles sit a stride apart: mix the offset so strides that share a
        // factor with the slot count still spread.
        let mixed = (tile.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize;
        Some(mixed % self.tags.len())
    }

    /// `tile`'s unit (`len` bytes), when cached.
    pub(crate) fn get(&self, tile: u64, len: usize) -> Option<&[u8]> {
        let slot = self.slot(tile)?;
        if self.tags[slot] != tile.wrapping_add(1) || len > self.unit_len {
            return None;
        }
        let at = slot * self.unit_len;
        Some(&self.units[at..at + len])
    }

    /// Remembers `unit` as `tile`'s, replacing what its slot held.
    pub(crate) fn put(&mut self, tile: u64, unit: &[u8]) {
        let Some(slot) = self.slot(tile) else {
            return;
        };
        if unit.len() > self.unit_len {
            self.tags[slot] = 0;
            return;
        }
        let at = slot * self.unit_len;
        self.units[at..at + unit.len()].copy_from_slice(unit);
        self.tags[slot] = tile.wrapping_add(1);
    }

    /// Forgets `tile`'s unit, if cached.
    pub(crate) fn forget(&mut self, tile: u64) {
        if let Some(slot) = self.slot(tile)
            && self.tags[slot] == tile.wrapping_add(1)
        {
            self.tags[slot] = 0;
        }
    }

    /// Forgets every unit.
    pub(crate) fn clear(&mut self) {
        self.tags.fill(0);
    }
}

fn zeroed<T: Copy + Default>(len: usize, resource: &'static str) -> Result<Box<[T]>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| Error::AllocationFailed {
            resource,
            requested: (len * std::mem::size_of::<T>()) as u64,
        })?;
    v.resize(len, T::default());
    Ok(v.into_boxed_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(slots: usize, unit_len: usize) -> UnitCache {
        UnitCache {
            tags: zeroed(slots, "test").unwrap(),
            units: zeroed(slots * unit_len, "test").unwrap(),
            unit_len,
        }
    }

    #[test]
    fn a_unit_is_found_until_replaced_or_forgotten() {
        let mut units = cache(4, 8);
        assert!(units.get(4096, 8).is_none());
        units.put(4096, &[1; 8]);
        assert_eq!(units.get(4096, 8), Some(&[1u8; 8][..]));
        units.put(4096, &[2; 8]);
        assert_eq!(units.get(4096, 8), Some(&[2u8; 8][..]));
        units.forget(4096);
        assert!(units.get(4096, 8).is_none());
        units.put(4096, &[3; 8]);
        units.clear();
        assert!(units.get(4096, 8).is_none());
    }

    #[test]
    fn tiles_sharing_a_slot_never_read_each_others_unit() {
        let mut units = cache(3, 4);
        let tiles: Vec<u64> = (0..64).map(|i| 8192 + i * 4096).collect();
        for (i, &tile) in tiles.iter().enumerate() {
            units.put(tile, &[i as u8; 4]);
        }
        for (i, &tile) in tiles.iter().enumerate() {
            if let Some(unit) = units.get(tile, 4) {
                assert_eq!(unit, &[i as u8; 4]);
            }
        }
        // Forgetting a tile not cached leaves the slot's own unit.
        let kept = tiles
            .iter()
            .position(|&t| units.get(t, 4).is_some())
            .unwrap();
        for &other in &tiles {
            if other != tiles[kept] {
                units.forget(other);
            }
        }
        assert_eq!(units.get(tiles[kept], 4), Some(&[kept as u8; 4][..]));
    }

    #[test]
    fn an_empty_cache_holds_nothing() {
        let mut units = cache(0, 0);
        units.put(4096, &[1; 4]);
        assert!(units.get(4096, 4).is_none());
        let mut small = cache(2, 4);
        small.put(4096, &[1; 8]);
        assert!(small.get(4096, 8).is_none());
    }
}
