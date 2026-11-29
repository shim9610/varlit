//! How many reads a reader's point lookup asks the kernel for. One test per
//! binary: the count comes from this process's `/proc/self/io`, which every
//! thread shares.
#![cfg(target_os = "linux")]

use varlit::{MatrixDimensions, MatrixKey, varlit_format};

varlit_format! {
    pub format Points {
        magic: b"MPOINTS1"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [cells]; };
        blocks {
            matrix Cell(id = 1, dims = [row, col], category = cells) { value: u64, }
        }
    }
}

fn read_calls() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").expect("/proc/self/io");
    io.lines()
        .find_map(|line| line.strip_prefix("syscr: "))
        .and_then(|v| v.trim().parse().ok())
        .expect("syscr")
}

/// A lookup that walks the tile directory validates its snapshot once, for
/// the whole lookup, not once per directory level: the walk, the bitmap and
/// the slot are read and then the ring header once.
#[test]
fn a_point_lookup_validates_its_snapshot_once() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("points.varlit");
    let spec = Points::spec();
    // Tiles far apart: a directory of more than one level.
    let side = 1 << 16;
    let mut writer = spec.create_writer_with_dims(
        &path,
        MatrixDimensions::from_pairs([("row", side), ("col", side)]),
    )?;
    let keys = [MatrixKey::new(0, 0), MatrixKey::new(side - 1, side - 1)];
    for (i, key) in keys.iter().enumerate() {
        writer.put_matrix_cell(*key, &Cell { value: i as u64 })?;
    }
    writer.sync()?;
    writer.close()?;
    let reader = spec.open_reader(&path)?;
    let mut cell = Cell { value: 0 };
    // Reading the counter is itself counted.
    let before = read_calls();
    let counter = read_calls() - before;

    // Tile not yet resolved: root, one entry per level, bitmap, slot, and
    // one ring header.
    let before = read_calls();
    reader.read_matrix_cell(keys[1], &mut cell)?;
    let walked = read_calls() - before - counter;
    assert_eq!(cell.value, 1);

    // The same tile again, resolved: bitmap, slot, and one ring header.
    let before = read_calls();
    reader.read_matrix_cell(keys[1], &mut cell)?;
    let cached = read_calls() - before - counter;
    assert_eq!(
        cached, 3,
        "a resolved tile reads its bitmap, its slot and the ring header once"
    );

    // The walk adds only the directory reads, each read once: the root and
    // one entry per level. Tile (2047, 2047) has a 22-bit Morton key, three
    // levels of nine bits.
    assert_eq!(
        walked - cached,
        1 + 3,
        "the directory walk is the root and three entries"
    );
    Ok(())
}
