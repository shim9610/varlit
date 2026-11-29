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

/// A point lookup reads the cell's commit bitmap, its slot and the ring
/// header once, and nothing else: a tile's place is computed from its
/// coordinates, so the first lookup of a tile costs what any other does,
/// however far out the tile is.
#[test]
fn a_point_lookup_reads_its_bitmap_its_slot_and_nothing_to_find_the_tile() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("points.varlit");
    let spec = Points::spec();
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

    for (i, key) in keys.iter().enumerate() {
        for pass in ["first", "second"] {
            let before = read_calls();
            reader.read_matrix_cell(*key, &mut cell)?;
            let calls = read_calls() - before - counter;
            assert_eq!(cell.value, i as u64);
            assert_eq!(
                calls, 3,
                "{pass} lookup of {key:?}: the bitmap, the slot and the ring header"
            );
        }
    }
    Ok(())
}
