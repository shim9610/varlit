//! How many reads and writes a region write asks the kernel for. One test
//! per binary: the count comes from this process's `/proc/self/io`, which
//! every thread shares.
#![cfg(all(target_os = "linux", feature = "integrity"))]

use varlit::{MatrixDimensions, MatrixKey, MatrixRegion, varlit_format};

varlit_format! {
    pub format Plane {
        magic: b"MREGCALL"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [cells]; };
        blocks {
            matrix Cell(id = 1, dims = [row, col], category = cells) { value: u64, }
        }
    }
}

/// This process's read and write calls so far.
fn calls() -> (u64, u64) {
    let io = std::fs::read_to_string("/proc/self/io").expect("/proc/self/io");
    let field = |name: &str| {
        io.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .expect(name)
    };
    (field("syscr: "), field("syscw: "))
}

/// The read and write calls `put` and the sync after it make.
fn counted(
    writer: &mut varlit::VarlitWriter,
    put: impl FnOnce(&mut varlit::VarlitWriter) -> varlit::Result<()>,
) -> varlit::Result<(u64, u64)> {
    let (reads, writes) = calls();
    put(writer)?;
    writer.sync()?;
    let (r, w) = calls();
    Ok((r - reads, w - writes))
}

/// A region write onto published tiles reads each tile's commit bitmap at
/// most once and stages each tile's bitmap once, so it makes far fewer
/// write calls than the same cells put one by one, which stage a bitmap
/// per cell, and no more reads.
#[test]
fn a_region_write_calls_per_tile_not_per_cell() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let side = 1024u64;
    let spec = Plane::spec();
    let tile = varlit::__private::matrix_default_tile(8);
    let mut paths = Vec::new();
    for name in ["region", "cells"] {
        let path = dir.path().join(name);
        let mut writer = spec.create_writer_with_dims(
            &path,
            MatrixDimensions::from_pairs([("row", side), ("col", side)]),
        )?;
        // Every tile written and published, so the region stages through
        // the ring.
        for row in (0..side).step_by(tile[0] as usize) {
            for col in (0..side).step_by(tile[1] as usize) {
                writer.put_matrix_cell(MatrixKey::new(row, col), &Cell { value: 1 })?;
            }
        }
        writer.sync()?;
        paths.push(path);
    }
    // 256 x 256 cells, cut at every edge: 25 tiles.
    let region = MatrixRegion::new(40..296, 40..296);
    let values: Vec<Cell> = (0..region.cells().unwrap())
        .map(|value| Cell { value })
        .collect();
    let mut writer = spec.open_writer(&paths[0])?;
    let (region_reads, region_writes) =
        counted(&mut writer, |w| w.put_matrix_region(region, &values))?;
    drop(writer);
    let mut writer = spec.open_writer(&paths[1])?;
    let (cell_reads, cell_writes) = counted(&mut writer, |w| {
        let mut at = 0;
        for row in region.row_start..region.row_end {
            for col in region.col_start..region.col_end {
                w.put_matrix_cell(MatrixKey::new(row, col), &values[at])?;
                at += 1;
            }
        }
        Ok(())
    })?;
    drop(writer);
    let tiles = 5 * 5;
    assert!(
        region_reads <= 2 * tiles + 16,
        "{region_reads} reads for a region over {tiles} tiles"
    );
    assert!(
        region_reads <= cell_reads && region_writes * 100 < cell_writes,
        "a region made {region_reads} reads and {region_writes} writes, \
         the same cells one by one {cell_reads} and {cell_writes}"
    );
    let reader = spec.open_reader(&paths[0])?;
    let mut out = vec![Cell { value: 0 }; values.len()];
    let page = reader.read_matrix_region_into(region, &mut out)?;
    assert_eq!(page.filled, values.len());
    assert!(out.iter().zip(&values).all(|(a, b)| a.value == b.value));
    eprintln!(
        "region: {region_reads} reads, {region_writes} writes; \
         cell by cell: {cell_reads} reads, {cell_writes} writes"
    );
    Ok(())
}
