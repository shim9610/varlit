//! Where every byte of a tiled matrix lives: tile shape and layout, where
//! each tile is in its block's region, and the metadata record. Pure
//! arithmetic over a validated spec.

use crate::{Error, MatrixKey, Result};
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

pub(crate) const TILE_MAGIC: &[u8; 4] = b"VTIL";
pub(crate) const META_MAGIC: &[u8; 4] = b"VMTA";
pub(crate) const LAYOUT_VERSION: u16 = 3;
/// The layout version of a metadata record that holds a log region area
/// ([`super::log_region`]). The record is laid out as version
/// [`LAYOUT_VERSION`] is, with the area in its extra area; the version is
/// what makes a build that reads only the append log refuse the file.
pub(crate) const LOG_LAYOUT_VERSION: u16 = 4;

/// A tile: fixed header, then the commit bitmap and its checksum (one unit,
/// rewritten whole with the header), then the slots (each the cell bytes and
/// their CRC32). The header's last 16 bytes, outside its CRC32, say who
/// first wrote the tile: the generation and the writer session.
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(crate) const TILE_HEADER_LEN: u64 = 56;
/// Where in a tile header the generation that first wrote the tile is.
pub(crate) const TILE_CREATED_AT: usize = 40;
/// Where in a tile header the session that first wrote the tile is.
pub(crate) const TILE_SESSION_AT: usize = 48;
/// Bytes of the metadata record before the per-block region entries:
/// fields (48), the creation nonce (16), their CRC32 (4), padding, and the
/// head of the overflow region list.
pub(crate) const META_FIXED_LEN: u64 = 80;
/// Where in the metadata record the creation nonce is.
pub(crate) const META_CREATION_AT: usize = 48;
/// Where in the metadata record the newest overflow region's payload offset
/// is (`0`: none). Outside the CRC: it changes through the ring like a chunk
/// offset.
pub(crate) const META_OVERFLOW_HEAD_AT: u64 = 72;
/// Where in the metadata record the fresh-tile area is (see
/// [`super::fresh`]): right after the fixed part.
pub(crate) const META_FRESH_AT: u64 = META_FIXED_LEN;
/// Chunk offsets in a growing matrix's region entry: chunk `k >= 1` holds
/// tile rows `[T0 * 2^(k-1), T0 * 2^k)`, so 64 cover every `u64` row.
pub(crate) const GROWING_CHUNKS: u64 = 64;
/// The largest region record payload: a region of more tiles is split into
/// records of at most this many bytes (or the format's record limit).
pub(crate) const REGION_RECORD_BYTES: u64 = 1 << 30;

/// Tile coordinates: the cell row and column divided by the tile shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(crate) struct TileCoord {
    pub row: u64,
    pub col: u64,
}

/// The offset after a region of `bytes` starting at `at`, rounded up to
/// whole pages of `page` bytes, or `None` when it is not an offset.
pub(crate) const fn after_pages(at: u64, bytes: u64, page: u64) -> Option<u64> {
    match bytes.checked_next_multiple_of(page) {
        Some(len) => at.checked_add(len),
        None => None,
    }
}

/// The payload offset of tile `within` of record `record` of a region whose
/// first record's payload is at `base`, `stride` bytes from one record's
/// payload to the next and `tile_bytes` to a tile; `None` when the tile would
/// end past `i64::MAX` (no file offset does). The caller splits a tile index
/// into its record and its place in the record.
#[cfg_attr(verus_keep_ghost, verus_verify)]
#[cfg_attr(verus_keep_ghost, verus_spec(r =>
    ensures
        r == (if spec_tile_offset(base, stride, tile_bytes, record, within) + tile_bytes
            <= i64::MAX as int {
            Some(spec_tile_offset(base, stride, tile_bytes, record, within) as u64)
        } else {
            None
        }),
))]
pub(crate) const fn tile_offset(
    base: u64,
    stride: u64,
    tile_bytes: u64,
    record: u64,
    within: u64,
) -> Option<u64> {
    let Some(record) = record.checked_mul(stride) else {
        return None;
    };
    let Some(inside) = within.checked_mul(tile_bytes) else {
        return None;
    };
    let Some(at) = record.checked_add(inside) else {
        return None;
    };
    let Some(at) = at.checked_add(base) else {
        return None;
    };
    match at.checked_add(tile_bytes) {
        Some(end) if end <= i64::MAX as u64 => Some(at),
        _ => None,
    }
}

/// One matrix block's storage shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(crate) struct BlockGeom {
    pub block_id: u32,
    pub stride: u64,
    pub tile: [u64; 2],
    /// The block's own extents, `[rows, cols]`: its two declared dimensions
    /// at create. Each block of a format may have its own.
    pub extent: [u64; 2],
    /// Whether dimension 0 grows past `extent[0]` (the format's growing
    /// dimension is this block's dimension 0).
    pub growing: bool,
    /// Where this block's tiles are in the open file; [`Region::NONE`]
    /// until the matrix is created or opened.
    pub region: Region,
}

/// Where a block's tiles are: chunk 0 of its region, laid out in records of
/// `per_record` tiles each, `stride` bytes from one record's payload to the
/// next. A growing matrix's later chunks have the same record shape; their
/// offsets are in the metadata record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(crate) struct Region {
    pub per_record: u64,
    pub stride: u64,
    pub base: u64,
}

impl Region {
    pub(crate) const NONE: Self = Self {
        per_record: 0,
        stride: 0,
        base: 0,
    };
}

// The functions below carry Verus specifications behind `verus_keep_ghost`,
// a cfg only the Verus driver in `tools/verus` sets: ordinary builds see
// plain functions. Verus checks each body against its `ensures`, checks that
// no arithmetic in it overflows under its `requires`, and checks every call
// between them against the callee's `requires`.
#[cfg_attr(verus_keep_ghost, verus_verify)]
impl BlockGeom {
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires self.admitted(),
        ensures r == self.spec_cells(),
    ))]
    pub(crate) const fn cells(&self) -> u64 {
        self.tile[0] * self.tile[1]
    }
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires self.admitted(),
        ensures r == self.spec_slot_len(),
    ))]
    pub(crate) const fn slot_len(&self) -> u64 {
        #[cfg(verus_keep_ghost)]
        proof! {
            self.lemma_bounds();
        }
        self.stride + 4
    }
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires self.admitted(),
        ensures r == spec_div_ceil(self.spec_cells(), 8),
    ))]
    pub(crate) const fn bitmap_len(&self) -> u64 {
        self.cells().div_ceil(8)
    }
    /// Offset of the bitmap unit (bitmap then its CRC32) in a tile.
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        ensures r == TILE_HEADER_LEN,
    ))]
    pub(crate) const fn bitmap_at(&self) -> u64 {
        TILE_HEADER_LEN
    }
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires self.admitted(),
        ensures r == spec_div_ceil(self.spec_cells(), 8) + 4,
    ))]
    pub(crate) const fn bitmap_unit_len(&self) -> u64 {
        #[cfg(verus_keep_ghost)]
        proof! {
            self.lemma_bounds();
        }
        self.bitmap_len() + 4
    }
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires self.admitted(),
        ensures
            r == self.spec_slots_at(),
            r >= TILE_HEADER_LEN + spec_div_ceil(self.spec_cells(), 8) + 4,
            r % 8 == 0,
    ))]
    pub(crate) const fn slots_at(&self) -> u64 {
        #[cfg(verus_keep_ghost)]
        proof! {
            self.lemma_bounds();
        }
        (TILE_HEADER_LEN + self.bitmap_unit_len()).next_multiple_of(8)
    }
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires self.admitted(),
        ensures r == self.spec_tile_bytes(),
    ))]
    pub(crate) const fn tile_bytes(&self) -> u64 {
        #[cfg(verus_keep_ghost)]
        proof! {
            self.lemma_bounds();
        }
        self.slots_at() + self.cells() * self.slot_len()
    }
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires
            self.admitted(),
            slot < self.spec_cells(),
        ensures
            r == self.spec_slot_at(slot as int),
            r >= self.spec_slots_at(),
            r + self.spec_slot_len() <= self.spec_tile_bytes(),
            self.spec_tile_bytes() <= u64::MAX,
    ))]
    pub(crate) const fn slot_at(&self, slot: u64) -> u64 {
        #[cfg(verus_keep_ghost)]
        proof! {
            self.lemma_bounds();
            self.lemma_slot_within_tile(slot as int);
        }
        self.slots_at() + slot * self.slot_len()
    }
    /// The tile holding `key` and the cell's slot index inside it.
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires self.admitted(),
        ensures
            r.1 < self.spec_cells(),
            r.1 / 8 < spec_div_ceil(self.spec_cells(), 8),
            r.1 == (key.scan % self.tile[0]) * self.tile[1] + key.ch % self.tile[1],
            r.0.row == key.scan / self.tile[0],
            r.0.col == key.ch / self.tile[1],
    ))]
    pub(crate) const fn locate(&self, key: MatrixKey) -> (TileCoord, u64) {
        let [rows, cols] = self.tile;
        #[cfg(verus_keep_ghost)]
        proof! {
            lemma_slot_index_in_range(
                (key.scan % rows) as int,
                (key.ch % cols) as int,
                rows as int,
                cols as int,
            );
        }
        (
            TileCoord {
                row: key.scan / rows,
                col: key.ch / cols,
            },
            Self::slot_index(key.scan % rows, key.ch % cols, cols),
        )
    }

    /// How many cells, starting with `key`'s, lie in its row of its tile: a
    /// run of that many slots starting at `key`'s slot stays inside the tile.
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires self.admitted(),
        ensures
            1 <= r <= self.tile[1],
            r == self.tile[1] - key.ch % self.tile[1],
            (key.scan % self.tile[0]) * self.tile[1] + key.ch % self.tile[1] + r
                <= self.spec_cells(),
    ))]
    pub(crate) const fn row_run(&self, key: MatrixKey) -> u64 {
        #[cfg(verus_keep_ghost)]
        proof! {
            lemma_row_ends_inside_tile(
                (key.scan % self.tile[0]) as int,
                self.tile[0] as int,
                self.tile[1] as int,
            );
        }
        self.tile[1] - key.ch % self.tile[1]
    }

    /// The slot of the cell at `row`, `col` inside a tile `cols` wide: cells
    /// are laid out row by row.
    #[cfg_attr(verus_keep_ghost, verus_verify)]
    #[cfg_attr(verus_keep_ghost, verus_spec(r =>
        requires row * cols + col <= u64::MAX,
        ensures r == row * cols + col,
    ))]
    pub(crate) const fn slot_index(row: u64, col: u64, cols: u64) -> u64 {
        row * cols + col
    }

    /// The header of tile `at` first written by `generation` of writer
    /// session `session`.
    #[cfg_attr(verus_keep_ghost, verifier::external)]
    pub(crate) fn empty_tile_header(
        &self,
        at: TileCoord,
        generation: u64,
        session: u64,
    ) -> [u8; 56] {
        let mut header = [0u8; 56];
        header[0..4].copy_from_slice(TILE_MAGIC);
        header[4..6].copy_from_slice(&LAYOUT_VERSION.to_le_bytes());
        header[8..12].copy_from_slice(&self.block_id.to_le_bytes());
        header[16..24].copy_from_slice(&at.row.to_le_bytes());
        header[24..32].copy_from_slice(&at.col.to_le_bytes());
        let crc = crc32fast::hash(&header[..32]);
        header[32..36].copy_from_slice(&crc.to_le_bytes());
        header[TILE_CREATED_AT..TILE_SESSION_AT].copy_from_slice(&generation.to_le_bytes());
        header[TILE_SESSION_AT..].copy_from_slice(&session.to_le_bytes());
        header
    }

    /// Checks a tile header read back from `offset` is this block's tile `at`.
    #[cfg_attr(verus_keep_ghost, verifier::external)]
    pub(crate) fn check_tile_header(&self, at: TileCoord, header: &[u8]) -> Result<()> {
        let stored = u32::from_le_bytes(header[32..36].try_into().expect("four"));
        if &header[0..4] != TILE_MAGIC
            || u16::from_le_bytes([header[4], header[5]]) != LAYOUT_VERSION
            || u32::from_le_bytes(header[8..12].try_into().expect("four")) != self.block_id
            || u64::from_le_bytes(header[16..24].try_into().expect("eight")) != at.row
            || u64::from_le_bytes(header[24..32].try_into().expect("eight")) != at.col
            || crc32fast::hash(&header[..32]) != stored
        {
            return Err(Error::InvalidMatrixLayout);
        }
        Ok(())
    }
}

/// A bitmap unit's bitmap, checked against its trailing CRC32. An all-zero
/// unit is a tile never written (a hole in its region): no bit is set.
pub(crate) fn checked_bitmap(unit: &[u8]) -> Result<&[u8]> {
    let (bits, crc) = unit.split_at(unit.len() - 4);
    if crc == [0; 4] && bits.iter().all(|byte| *byte == 0) {
        return Ok(bits);
    }
    if crc32fast::hash(bits) != u32::from_le_bytes(crc.try_into().expect("four")) {
        return Err(Error::InvalidMatrixLayout);
    }
    Ok(bits)
}

/// Reseals a bitmap unit after its bits changed.
pub(crate) fn seal_bitmap(unit: &mut [u8]) {
    let at = unit.len() - 4;
    let crc = crc32fast::hash(&unit[..at]);
    unit[at..].copy_from_slice(&crc.to_le_bytes());
}

/// The whole matrix: dimensions, blocks, and the extra metadata area the
/// matrix API lays out (commit flags, aux regions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Geometry {
    /// Extents at create. Dimension 0 is unbounded when `growing`.
    pub dims: [u64; 2],
    pub growing: bool,
    pub blocks: Vec<BlockGeom>,
    /// Bytes of the metadata area after the roots.
    pub extra_len: u64,
    /// Whether the metadata record holds a log region area: such a record
    /// carries [`LOG_LAYOUT_VERSION`].
    pub log: bool,
}

/// The ring (payload offset, length) an intact metadata record names, from
/// its first bytes, for a caller without the geometry. Its bounds are the
/// ring's to check.
pub(crate) fn ring_of_metadata(bytes: &[u8]) -> Option<(u64, u64)> {
    let bytes = bytes.get(..crate::width::small(META_FIXED_LEN))?;
    if &bytes[0..4] != META_MAGIC
        || crc32fast::hash(&bytes[..64])
            != u32::from_le_bytes(bytes[64..68].try_into().expect("four"))
    {
        return None;
    }
    let field = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight"));
    Some((field(32), field(40)))
}

impl Geometry {
    /// A copy, refused rather than aborting when memory is short.
    pub(crate) fn try_clone(&self) -> Result<Self> {
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(self.blocks.len())
            .map_err(|_| Error::AllocationFailed {
                resource: "matrix geometry",
                requested: (self.blocks.len() * std::mem::size_of::<BlockGeom>()) as u64,
            })?;
        blocks.extend_from_slice(&self.blocks);
        Ok(Self {
            dims: self.dims,
            growing: self.growing,
            blocks,
            extra_len: self.extra_len,
            log: self.log,
        })
    }

    /// The layout version this matrix's metadata record carries.
    pub(crate) const fn layout_version(&self) -> u16 {
        if self.log {
            LOG_LAYOUT_VERSION
        } else {
            LAYOUT_VERSION
        }
    }

    /// Refuses a key outside `block`'s extents (dimension 0 is unbounded
    /// when it grows).
    pub(crate) fn check_key(&self, block: usize, key: MatrixKey) -> Result<()> {
        let geom = &self.blocks[block];
        if key.ch >= geom.extent[1] || (!geom.growing && key.scan >= geom.extent[0]) {
            return Err(Error::MatrixKeyOutOfBounds {
                scan: key.scan,
                ch: key.ch,
            });
        }
        Ok(())
    }

    /// Chunk offsets in each block's region entry: one for a fixed extent.
    pub(crate) const fn chunks(&self) -> u64 {
        if self.growing { GROWING_CHUNKS } else { 1 }
    }
    /// One block's region entry: `per_record`, `stride`, the block's
    /// extents, then the chunk offsets.
    pub(crate) const fn region_entry_len(&self) -> u64 {
        32 + 8 * self.chunks()
    }
    /// Where in the metadata record `block`'s region entry is: after the
    /// fixed part and the fresh-tile area ([`super::fresh`]).
    pub(crate) fn region_at(&self, block: usize) -> u64 {
        META_FRESH_AT + super::fresh::FRESH_AREA_LEN + block as u64 * self.region_entry_len()
    }
    /// Where in the metadata record `block`'s chunk `k` offset is.
    pub(crate) fn chunk_at(&self, block: usize, k: u64) -> u64 {
        self.region_at(block) + 32 + 8 * k
    }
    pub(crate) fn extra_at(&self) -> u64 {
        self.region_at(0) + self.blocks.len() as u64 * self.region_entry_len()
    }

    /// Tile columns of `block`: the extent of dimension 1 in tiles.
    pub(crate) fn tile_cols(&self, block: usize) -> u64 {
        let geom = &self.blocks[block];
        geom.extent[1].div_ceil(geom.tile[1]).max(1)
    }

    /// Tile rows of chunk 0 (`T0`): the extent of dimension 0 at create in
    /// tiles, at least one.
    pub(crate) fn rows0(&self, block: usize) -> u64 {
        let geom = &self.blocks[block];
        geom.extent[0].div_ceil(geom.tile[0]).max(1)
    }

    /// The chunk holding tile `coord` of `block` and the tile's index in it
    /// (row-major in the chunk). A fixed extent has only chunk 0.
    pub(crate) fn locate_tile(&self, block: usize, coord: TileCoord) -> Result<(u64, u64)> {
        let cols = self.tile_cols(block);
        let rows0 = self.rows0(block);
        if coord.col >= cols || (!self.blocks[block].growing && coord.row >= rows0) {
            return Err(Error::InvalidMatrixLayout);
        }
        let (chunk, first_row) = if coord.row < rows0 {
            (0, 0)
        } else {
            // Chunk k >= 1 starts at rows0 * 2^(k-1).
            let k = u64::from((coord.row / rows0).ilog2()) + 1;
            if k >= GROWING_CHUNKS {
                return Err(Error::InvalidMatrixLayout);
            }
            (k, self.chunk_first_row(block, k)?)
        };
        let index = (coord.row - first_row)
            .checked_mul(cols)
            .and_then(|at| at.checked_add(coord.col))
            .ok_or(Error::InvalidMatrixLayout)?;
        Ok((chunk, index))
    }

    /// The tile rows chunk `k` of `block` holds.
    pub(crate) fn chunk_rows(&self, block: usize, k: u64) -> Result<u64> {
        let rows0 = self.rows0(block);
        if k == 0 {
            return Ok(rows0);
        }
        let shift = u32::try_from(k - 1).map_err(|_| Error::InvalidMatrixLayout)?;
        rows0
            .checked_mul(1u64.checked_shl(shift).ok_or(Error::InvalidMatrixLayout)?)
            .ok_or(Error::InvalidMatrixLayout)
    }

    /// The first tile row of chunk `k` of `block`.
    pub(crate) fn chunk_first_row(&self, block: usize, k: u64) -> Result<u64> {
        if k == 0 {
            Ok(0)
        } else {
            self.chunk_rows(block, k)
        }
    }

    /// The tiles chunk `k` of `block` holds.
    pub(crate) fn chunk_tiles(&self, block: usize, k: u64) -> Result<u64> {
        self.chunk_rows(block, k)?
            .checked_mul(self.tile_cols(block))
            .ok_or(Error::InvalidMatrixLayout)
    }

    /// Tiles per region record of `block` under a record payload limit.
    pub(crate) fn per_record(&self, block: usize, record_limit: u64) -> Result<u64> {
        let tile = self.blocks[block].tile_bytes();
        let per = record_limit.min(REGION_RECORD_BYTES) / tile;
        if per == 0 {
            return Err(Error::InvalidFormatSpec(
                "a matrix tile is larger than the record payload limit",
            ));
        }
        Ok(per)
    }

    /// The payload offset of tile `index` of a chunk of `block` whose first
    /// record's payload is at `base`.
    pub(crate) fn tile_at(&self, block: usize, base: u64, index: u64) -> Result<u64> {
        let geom = &self.blocks[block];
        let region = geom.region;
        if region.per_record == 0 || base == 0 {
            return Err(Error::InvalidMatrixLayout);
        }
        tile_offset(
            base,
            region.stride,
            geom.tile_bytes(),
            index / region.per_record,
            index % region.per_record,
        )
        .ok_or(Error::InvalidMatrixLayout)
    }

    /// Reads `block`'s region entry from the metadata bytes at
    /// [`Self::region_at`]: `per_record`, `stride`, the block's extents and
    /// chunk 0's offset, into `blocks[block]`.
    pub(crate) fn decode_region(&mut self, block: usize, entry: &[u8; 40]) -> Result<()> {
        let read = |at: usize| u64::from_le_bytes(entry[at..at + 8].try_into().expect("eight"));
        let region = Region {
            per_record: read(0),
            stride: read(8),
            base: read(32),
        };
        self.blocks[block].extent = [read(16), read(24)];
        let tile = self.blocks[block].tile_bytes();
        // Records hold whole tiles and lie one after another, a full record
        // apart, in every chunk.
        if region.per_record == 0
            || region.base == 0
            || region
                .per_record
                .checked_mul(tile)
                .is_none_or(|bytes| region.stride < bytes)
        {
            return Err(Error::InvalidMatrixLayout);
        }
        self.blocks[block].region = region;
        Ok(())
    }
    pub(crate) fn meta_len(&self) -> u64 {
        self.extra_at() + self.extra_len
    }

    /// The metadata record's initial payload. `ring` is the ring record's
    /// payload offset and length.
    pub(crate) fn encode_meta(&self, ring: (u64, u64), creation_id: [u8; 16], out: &mut [u8]) {
        out.fill(0);
        out[0..4].copy_from_slice(META_MAGIC);
        out[4..6].copy_from_slice(&self.layout_version().to_le_bytes());
        out[6..8].copy_from_slice(&u16::from(self.growing).to_le_bytes());
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a format's matrix blocks, a static list far below 2^32"
        )]
        let count = self.blocks.len() as u32;
        out[8..12].copy_from_slice(&count.to_le_bytes());
        out[16..24].copy_from_slice(&self.dims[0].to_le_bytes());
        out[24..32].copy_from_slice(&self.dims[1].to_le_bytes());
        out[32..40].copy_from_slice(&ring.0.to_le_bytes());
        out[40..48].copy_from_slice(&ring.1.to_le_bytes());
        out[48..64].copy_from_slice(&creation_id);
        let crc = crc32fast::hash(&out[..64]);
        out[64..68].copy_from_slice(&crc.to_le_bytes());
    }

    /// Reads the fixed part of a metadata record: the extents and the ring.
    /// The blocks and the extra area come from the spec, which must agree.
    pub(crate) fn decode_meta(&self, bytes: &[u8]) -> Result<(u64, u64)> {
        if bytes.len() < crate::width::small(META_FIXED_LEN)
            || &bytes[0..4] != META_MAGIC
            || crc32fast::hash(&bytes[..64])
                != u32::from_le_bytes(bytes[64..68].try_into().expect("four"))
        {
            return Err(Error::InvalidMatrixLayout);
        }
        // An intact record of another layout version is not damage.
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != self.layout_version() {
            return Err(Error::StorageVersionMismatch {
                storage: "matrix",
                expected: self.layout_version(),
                actual: version,
            });
        }
        if u32::from_le_bytes(bytes[8..12].try_into().expect("four")) as usize != self.blocks.len()
            || (u16::from_le_bytes([bytes[6], bytes[7]]) != 0) != self.growing
        {
            return Err(Error::InvalidMatrixLayout);
        }
        let ring_base = u64::from_le_bytes(bytes[32..40].try_into().expect("eight"));
        let ring_len = u64::from_le_bytes(bytes[40..48].try_into().expect("eight"));
        // The ring's length comes from the file: bounded by the format, not
        // by whatever limits the reader declared.
        if !(super::wal::MIN_RING..=super::wal::MAX_RING_BYTES).contains(&ring_len) {
            return Err(Error::InvalidMatrixLayout);
        }
        Ok((ring_base, ring_len))
    }

    /// The extents stored in a metadata record.
    pub(crate) fn decode_dims(bytes: &[u8]) -> [u64; 2] {
        [
            u64::from_le_bytes(bytes[16..24].try_into().expect("eight")),
            u64::from_le_bytes(bytes[24..32].try_into().expect("eight")),
        ]
    }
}

// The mathematical model the specifications above refer to, and the lemmas
// their proofs use. Compiled only by Verus.
#[cfg(verus_keep_ghost)]
verus! {

/// `u64::div_ceil` as its documentation defines it.
pub open spec fn spec_div_ceil(a: int, b: int) -> int {
    if a % b == 0 {
        a / b
    } else {
        a / b + 1
    }
}

/// `u64::next_multiple_of` as its documentation defines it.
pub open spec fn spec_next_multiple_of(a: int, b: int) -> int {
    if a % b == 0 {
        a
    } else {
        a + (b - a % b)
    }
}

impl BlockGeom {
    pub(crate) open spec fn spec_cells(&self) -> int {
        self.tile[0] * self.tile[1]
    }

    pub(crate) open spec fn spec_slot_len(&self) -> int {
        self.stride + 4
    }

    pub(crate) open spec fn spec_slots_at(&self) -> int {
        spec_next_multiple_of(TILE_HEADER_LEN + spec_div_ceil(self.spec_cells(), 8) + 4, 8)
    }

    pub(crate) open spec fn spec_slot_at(&self, slot: int) -> int {
        self.spec_slots_at() + slot * self.spec_slot_len()
    }

    pub(crate) open spec fn spec_tile_bytes(&self) -> int {
        self.spec_slots_at() + self.spec_cells() * self.spec_slot_len()
    }

    /// What `FormatSpec::validate` admits for a matrix block: a non-empty
    /// tile of at most 2^20 cells and 64 MiB of slots.
    pub(crate) open spec fn admitted(&self) -> bool {
        &&& self.stride >= 1
        &&& self.tile[0] >= 1
        &&& self.tile[1] >= 1
        &&& self.tile[0] * self.tile[1] <= 0x10_0000
        &&& self.tile[0] * self.tile[1] * (self.stride + 4) <= 0x400_0000
    }

    pub(crate) proof fn lemma_bounds(&self)
        requires
            self.admitted(),
        ensures
            1 <= self.spec_cells() <= 0x10_0000,
            self.spec_cells() * self.spec_slot_len() <= 0x400_0000,
            self.spec_slot_len() <= 0x400_0000,
            64 <= self.spec_slots_at() <= 56 + 131072 + 4 + 8,
            self.spec_tile_bytes() <= 56 + 131072 + 4 + 8 + 0x400_0000,
    {
        let cells = self.spec_cells();
        let len = self.spec_slot_len();
        assert(cells >= 1) by (nonlinear_arith)
            requires
                cells == self.tile[0] * self.tile[1],
                self.tile[0] >= 1,
                self.tile[1] >= 1,
        ;
        assert(len <= cells * len) by (nonlinear_arith)
            requires
                cells >= 1,
                len >= 0,
        ;
    }

    /// A slot below the cell count ends inside the tile record.
    pub(crate) proof fn lemma_slot_within_tile(&self, slot: int)
        requires
            self.admitted(),
            0 <= slot < self.spec_cells(),
        ensures
            self.spec_slot_at(slot) + self.spec_slot_len() <= self.spec_tile_bytes(),
            self.spec_slot_at(slot) >= self.spec_slots_at(),
    {
        let cells = self.spec_cells();
        let len = self.spec_slot_len();
        assert(slot * len + len <= cells * len && slot * len >= 0) by (nonlinear_arith)
            requires
                0 <= slot < cells,
                len >= 0,
        ;
    }
}

/// Where `tile_offset` puts tile `within` of record `record`, unbounded.
pub open spec fn spec_tile_offset(base: u64, stride: u64, tile_bytes: u64, record: u64, within: u64) -> int {
    base + record * stride + within * tile_bytes
}

/// Two tiles of a region never share a byte: in a region whose records are
/// `stride` bytes apart and hold `per_record` tiles of `tile_bytes` each, with
/// the stride at least as long as a record's tiles, a tile ends at or before
/// any later tile (later in its record, or in any later record) starts. For
/// every base, record and place, not only small ones.
pub proof fn lemma_tiles_never_overlap(
    base: u64,
    stride: u64,
    tile_bytes: u64,
    per_record: u64,
    record: u64,
    within: u64,
    later_record: u64,
    later_within: u64,
)
    requires
        per_record * tile_bytes <= stride,
        within < per_record,
        later_within < per_record,
        record < later_record || (record == later_record && within < later_within),
    ensures
        spec_tile_offset(base, stride, tile_bytes, record, within) + tile_bytes
            <= spec_tile_offset(base, stride, tile_bytes, later_record, later_within),
{
    let (r, w, r2, w2, s, t, p) = (
        record as int,
        within as int,
        later_record as int,
        later_within as int,
        stride as int,
        tile_bytes as int,
        per_record as int,
    );
    if r == r2 {
        assert(w * t + t <= w2 * t) by (nonlinear_arith)
            requires
                0 <= w < w2,
                t >= 0,
        ;
    } else {
        assert(r * s + w * t + t <= r2 * s + w2 * t) by (nonlinear_arith)
            requires
                0 <= r < r2,
                0 <= w < p,
                0 <= w2,
                t >= 0,
                p * t <= s,
        ;
    }
}

/// A cell inside a tile gets a slot below the tile's cell count.
pub(crate) proof fn lemma_slot_index_in_range(row: int, col: int, rows: int, cols: int)
    requires
        0 <= row < rows,
        0 <= col < cols,
    ensures
        0 <= row * cols + col < rows * cols,
        rows * cols >= 1,
{
    assert(row * cols + col < rows * cols && row * cols >= 0) by (nonlinear_arith)
        requires
            0 <= row < rows,
            0 <= col < cols,
    ;
}

/// The last cell of a tile row is still inside the tile.
pub(crate) proof fn lemma_row_ends_inside_tile(row: int, rows: int, cols: int)
    requires
        0 <= row < rows,
        0 <= cols,
    ensures
        row * cols + cols <= rows * cols,
{
    assert(row * cols + cols <= rows * cols) by (nonlinear_arith)
        requires
            0 <= row < rows,
            0 <= cols,
    ;
}

/// A run of slots that ends inside the tile ends inside the tile record.
pub(crate) proof fn lemma_run_within_tile(geom: BlockGeom, slot: int, run: int)
    requires
        geom.admitted(),
        0 <= slot,
        0 <= run,
        slot + run <= geom.spec_cells(),
    ensures
        geom.spec_slot_at(slot) + run * geom.spec_slot_len() <= geom.spec_tile_bytes(),
{
    let cells = geom.spec_cells();
    let len = geom.spec_slot_len();
    assert(slot * len + run * len <= cells * len) by (nonlinear_arith)
        requires
            0 <= slot,
            0 <= run,
            slot + run <= cells,
            len >= 0,
    ;
}

/// Two cells of one tile share a slot only when they are the same cell.
pub(crate) proof fn lemma_slot_index_injective(
    row_a: int,
    col_a: int,
    row_b: int,
    col_b: int,
    rows: int,
    cols: int,
)
    requires
        0 <= row_a < rows,
        0 <= row_b < rows,
        0 <= col_a < cols,
        0 <= col_b < cols,
        row_a * cols + col_a == row_b * cols + col_b,
    ensures
        row_a == row_b,
        col_a == col_b,
{
    if row_a < row_b {
        assert(row_a * cols + col_a < row_b * cols + col_b) by (nonlinear_arith)
            requires
                0 <= row_a < row_b,
                0 <= col_a < cols,
                0 <= col_b,
        ;
    } else if row_b < row_a {
        assert(row_b * cols + col_b < row_a * cols + col_a) by (nonlinear_arith)
            requires
                0 <= row_b < row_a,
                0 <= col_b < cols,
                0 <= col_a,
        ;
    }
}

} // verus!

#[cfg(kani)]
#[path = "../verification/matrix_geometry.rs"]
mod geometry_proofs;
