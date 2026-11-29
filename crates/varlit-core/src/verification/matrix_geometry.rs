//! Tile arithmetic for a matrix block whose shape passed spec validation:
//! every cell has exactly one slot, the slot lies inside its tile, and the
//! tiles of a region lie one after another without overlapping.
use super::{BlockGeom, TILE_HEADER_LEN, after_pages, tile_offset};
use crate::format::{MATRIX_MAX_TILE_BYTES, MATRIX_MAX_TILE_CELLS};

/// A tile with sides up to 63: bounded so the product of two unknowns
/// stays within what the solver decides quickly. Nothing in the property
/// depends on the scale; the largest admitted shapes are exercised by the
/// native tests.
fn bounded_tile() -> [u64; 2] {
    let rows: u8 = kani::any();
    let cols: u8 = kani::any();
    kani::assume(rows != 0 && cols != 0 && rows < 64 && cols < 64);
    [u64::from(rows), u64::from(cols)]
}

/// A cell inside a tile gets a slot index below the tile's cell count, and
/// its commit bit lies inside the bitmap.
#[kani::proof]
fn a_cell_inside_a_tile_gets_one_of_its_slots() {
    let tile = bounded_tile();
    let row: u8 = kani::any();
    let col: u8 = kani::any();
    kani::assume(u64::from(row) < tile[0] && u64::from(col) < tile[1]);
    let geom = BlockGeom {
        block_id: 0,
        stride: 1,
        tile,
        extent: [1, 1],
        growing: false,
        region: crate::matrix_tiles::geometry::Region::NONE,
    };
    let slot = BlockGeom::slot_index(u64::from(row), u64::from(col), tile[1]);
    assert!(slot < geom.cells());
    assert!(slot / 8 < geom.bitmap_len());
}

/// Every slot of a block lies after the header and the bitmap unit and ends
/// inside the tile record, for every admitted cell count up to 2^20 at four
/// strides: the smallest, a word, an odd one and one that fills 64 MiB with
/// few cells. The stride is a constant in each case, so the proof is linear
/// in the unknowns. The cell count stands for any tile shape with that many
/// cells.
#[kani::proof]
fn every_slot_lies_inside_its_tile_record() {
    let stride: u64 = match kani::any::<u8>() % 4 {
        0 => 1,
        1 => 8,
        2 => 61,
        _ => 65_532,
    };
    let cells: u32 = kani::any();
    let slot: u32 = kani::any();
    kani::assume(cells != 0 && u64::from(cells) <= MATRIX_MAX_TILE_CELLS && slot < cells);
    kani::assume(u64::from(cells) * (stride + 4) <= MATRIX_MAX_TILE_BYTES);
    let geom = BlockGeom {
        block_id: kani::any(),
        stride,
        tile: [1, u64::from(cells)],
        extent: [1, 1],
        growing: false,
        region: crate::matrix_tiles::geometry::Region::NONE,
    };
    let tile_bytes = geom.tile_bytes();
    assert!(
        tile_bytes <= TILE_HEADER_LEN + MATRIX_MAX_TILE_CELLS / 8 + 4 + 8 + MATRIX_MAX_TILE_BYTES
    );
    assert!(geom.bitmap_at() == TILE_HEADER_LEN);
    assert!(geom.bitmap_at() + geom.bitmap_unit_len() <= geom.slots_at());
    assert_eq!(geom.slots_at() % 8, 0);
    let at = geom.slot_at(u64::from(slot));
    assert!(at >= geom.slots_at());
    assert!(at + geom.slot_len() <= tile_bytes);
}

/// Two tiles of a region never share a byte: for every record shape with a
/// stride at least as long as a record's tiles, tile `i` ends at or before
/// tile `i + d` starts, and every tile ends within `i64::MAX`. Tiles per
/// record, tile sizes and the slack in the stride are taken from fixed cases
/// (one, a few, the most a small tile allows; a byte, a word, an odd size, a
/// page; none, a record framing, a page) so the proof is linear in the
/// unknowns; the base, the index and the distance are free.
#[kani::proof]
fn tiles_of_a_region_never_overlap() {
    let per_record: u64 = match kani::any::<u8>() % 4 {
        0 => 1,
        1 => 3,
        2 => 7,
        _ => 255,
    };
    let tile_bytes: u64 = match kani::any::<u8>() % 4 {
        0 => 1,
        1 => 8,
        2 => 61,
        _ => 4096,
    };
    let slack: u64 = match kani::any::<u8>() % 3 {
        0 => 0,
        1 => 64,
        _ => 4096,
    };
    let stride = per_record * tile_bytes + slack;
    let base = u64::from(kani::any::<u32>());
    let index = u64::from(kani::any::<u16>());
    let gap = u64::from(kani::any::<u8>());
    kani::assume(gap != 0);
    let first = tile_offset(base, per_record, stride, tile_bytes, index);
    let later = tile_offset(base, per_record, stride, tile_bytes, index + gap);
    if let (Some(first), Some(later)) = (first, later) {
        assert!(first + tile_bytes <= later);
        assert!(later + tile_bytes <= i64::MAX as u64);
    }
    assert!(tile_offset(base, 0, stride, tile_bytes, index).is_none());
}

/// Laying a metadata region after another one either yields the offset just
/// past its whole pages or is refused: it never wraps into an offset that
/// would put two regions on the same bytes.
#[kani::proof]
fn a_metadata_region_ends_after_whole_pages_or_is_refused() {
    const PAGE: u64 = 256;
    let at: u64 = kani::any();
    let bytes: u64 = kani::any();
    let exact = u128::from(at) + (u128::from(bytes) + 255) / 256 * 256;
    match after_pages(at, bytes, PAGE) {
        Some(end) => {
            assert_eq!(u128::from(end), exact);
            assert!(end >= at);
            assert!(u128::from(end) >= u128::from(at) + u128::from(bytes));
            assert!((end - at).is_multiple_of(PAGE));
        }
        None => assert!(exact > u128::from(u64::MAX)),
    }
}
