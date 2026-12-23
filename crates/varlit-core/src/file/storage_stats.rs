//! Cumulative work counters of a handle's storage engines, for measurement
//! (see [`crate::StorageStats`]). Reading them allocates nothing and opens
//! no engine the handle has not opened.

use super::VarlitFile;
use crate::matrix_tiles::api::Engine;
use crate::matrix_tiles::ring_store::RingStore;
use crate::{Error, Result, StorageStats};

/// Adds the write-ahead ring writer's counters of `ring` to `stats`.
pub(super) fn add_ring_stats(stats: &mut StorageStats, ring: &RingStore) {
    let ring = ring.stats;
    stats.barriers += ring.barriers;
    stats.checkpoints += ring.checkpoints;
    stats.frames += ring.frames;
    stats.in_place_writes += ring.in_place_writes;
    stats.segments += ring.segments;
}

impl VarlitFile {
    /// What this handle's matrix and keyed storage engines have done since
    /// it opened: the write-ahead ring's barriers, checkpoints, frames,
    /// in-place writes and segments and the keyed storage writer's splits,
    /// shifts, merges, rounds and checkpoints (a writer), or the tiles a
    /// matrix reader located (a reader). All zero for a format with neither
    /// matrix, keyed storage nor a log region. Counts are cumulative; take differences
    /// across an operation to measure it.
    pub fn storage_stats(&self) -> Result<StorageStats> {
        let mut stats = StorageStats::default();
        if let Some(tiles) = self.tiles.get() {
            match &tiles.engine {
                Engine::Writer(writer) => add_ring_stats(&mut stats, &writer.engine),
                Engine::Reader(reader) => {
                    stats.tile_reads = reader
                        .lock()
                        .map_err(|_| Error::InvalidMatrixLayout)?
                        .tile_reads;
                }
            }
        }
        if let Some(keyed) = self.keyed.get() {
            keyed.add_writer_stats(&mut stats);
        }
        Ok(stats)
    }
}
