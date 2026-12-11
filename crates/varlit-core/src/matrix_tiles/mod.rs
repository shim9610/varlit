//! Tiled matrix storage.
//!
//! A matrix block's cells live in **tiles** of the shape its spec declares
//! (`tile = [rows, cols]`). Each block's tiles lie back to back, row-major,
//! in its **region**: internal records appended as holes when the matrix is
//! created, so a tile's place is computed from its coordinates and a tile
//! never written takes no disk space. A growing dimension 0 adds the region
//! in chunks as it grows. Cells are overwritten **in place**.
//!
//! In-place writing alone would let a crash leave half a publication behind
//! and would take the old value from a reader that has not followed. Both are
//! handled by a write-ahead ring inside the same file ([`wal`]):
//!
//! - a publication appends its byte ranges to the ring as one or more frames,
//!   syncs the file once, and only then is visible;
//! - the ranges reach their place in the file at a **checkpoint**, which runs
//!   only when the ring needs room and only as far as it needs to;
//! - a reader keeps, for its snapshot, an *overlay* of the ranges published
//!   after the last checkpoint it saw, read from the ring. The main file never
//!   holds anything newer than the oldest generation the ring still keeps, so
//!   a reader whose snapshot is still in the ring reads exactly its snapshot.
//!   One that fell further behind than the ring holds gets
//!   [`Error::SnapshotExpired`](crate::Error::SnapshotExpired)
//!   instead of a mixed answer. Nothing is locked.
//!
//! A publication too large for the ring streams its bytes to overflow space
//! and an on-disk index of them ([`index`]); its commit frame names the
//! index root. Every buffer the engine uses is allocated when a matrix is
//! opened ([`arena`] holds the overlay): staging, publishing, following,
//! reading and checkpointing allocate nothing.
//!
//! Tile headers, commit bitmaps, chunk offsets and the matrix metadata are
//! byte ranges like any other, so they take the same path.
//!
//! This module is the storage engine over a [`TileStore`]; the matrix API in
//! `file/` maps keys, commit bits and checksums onto it.

pub(crate) mod api;
pub(crate) mod arena;
pub(crate) mod fresh;
pub(crate) mod geometry;
pub(crate) mod host;
pub(crate) mod index;
// Format and read side of a shared log region; nothing outside its tests
// calls it until a writer and a reader exist.
#[allow(dead_code)]
pub(crate) mod log_region;
mod reader_lock;
pub(crate) mod ring_store;
pub(crate) mod store;
pub(crate) mod unit_cache;
pub(crate) mod view;
pub(crate) mod wal;
pub(crate) mod writer;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use geometry::{BlockGeom, Geometry, TileCoord};
#[allow(unused_imports)]
pub(crate) use store::TileStore;
#[allow(unused_imports)]
pub(crate) use view::TileReader;
#[allow(unused_imports)]
pub(crate) use writer::TileWriter;

/// Kinds of internal record the engine appends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordKind {
    Meta,
    Ring,
    /// Directory pages of layout version 2; never appended by version 3.
    #[allow(dead_code)]
    Directory,
    /// Tiles: one record of a block's region.
    Tile,
    /// The bytes and table of an external ring frame: ranges of a
    /// publication larger than the ring.
    Overflow,
    /// Keyed storage: its metadata and a 64 KiB page.
    KeyedMeta,
    Heap,
    /// One record of a chunk of a shared log region: a hole that log records
    /// are written into ([`log_region`]). Never appended yet: no build
    /// writes a log region, and record framing still refuses this version.
    #[allow(dead_code)]
    LogRegion,
}

impl RecordKind {
    /// The block version a storage record of this kind carries.
    pub(crate) const fn version(self) -> u16 {
        match self {
            Self::Meta => 1,
            Self::Ring => 2,
            Self::Directory => 3,
            Self::Tile => 4,
            Self::Overflow => 5,
            Self::KeyedMeta => 6,
            Self::Heap => 7,
            Self::LogRegion => 8,
        }
    }
}
