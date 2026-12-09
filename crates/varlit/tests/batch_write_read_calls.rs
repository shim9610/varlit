//! How many reads a batch write asks the kernel for. One test per binary:
//! the count comes from this process's `/proc/self/io`, which every thread
//! shares.
#![cfg(all(target_os = "linux", feature = "integrity"))]

use varlit::{
    KeyedStorage, MatrixDimensions, MatrixKey, VarlitFile, VarlitKeyedBlock, varlit_format,
};

varlit_format! {
    pub format Points {
        magic: b"MBATCHRC"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [cells]; };
        blocks {
            matrix Cell(id = 1, dims = [row, col], category = cells) { value: u64, }
        }
    }
}

varlit_format! {
    pub format Records {
        magic: b"KBATCHRC"; version: 1; endian: little; integrity: crc32;
        keyed_storage: in_place;
        blocks {
            variable Record(id = 1, key = [id]) { id: u64, body: Vec<u8>, }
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

fn spread(i: u64) -> u64 {
    i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 1
}

/// Reads of keyed puts of `ids` handed over in one batch to a file whose
/// batches are ordered `order` keys at a time.
fn keyed_batch_reads(dir: &std::path::Path, order: u32, ids: &[u64]) -> varlit::Result<u64> {
    let spec = Records::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE.with_batch_order(order))
        .with_ring_bytes(4 << 20);
    let mut file = VarlitFile::create(spec, dir.join(format!("keyed-{order}")))?;
    let mut sorted: Vec<u64> = (0..20_000).map(spread).collect();
    sorted.sort_unstable();
    for chunk in sorted.chunks(5000) {
        let records: Vec<Record> = chunk
            .iter()
            .map(|id| Record {
                id: *id,
                body: vec![1; 48],
            })
            .collect();
        file.put_keyed_many(&records)?;
    }
    file.sync()?;
    drop(file);
    let mut file = VarlitFile::open(spec, dir.join(format!("keyed-{order}")))?;
    let records: Vec<Record> = ids
        .iter()
        .map(|id| Record {
            id: *id,
            body: vec![2; 48],
        })
        .collect();
    let before = read_calls();
    file.put_keyed_many(&records)?;
    let calls = read_calls() - before;
    let mut out = Record {
        id: 0,
        body: Vec::new(),
    };
    for record in &records {
        assert!(file.get_keyed::<Record>(&record.key(), &mut out)?);
        assert_eq!(out.body, record.body);
    }
    Ok(calls)
}

/// A batch of cells in no order reads each tile's commit bitmap once per
/// tile it touches, not once per cell; a batch of keyed puts in no order
/// reads the tree's pages for keys stored near each other once, not once
/// per key, so it reads far fewer than the same batch kept in its order.
#[test]
fn ordered_batches_read_per_tile_and_per_page_not_per_key() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("points.varlit");
    let spec = Points::spec();
    let side = 1024u64;
    let tile = varlit::__private::matrix_default_tile(8);
    let mut writer = spec.create_writer_with_dims(
        &path,
        MatrixDimensions::from_pairs([("row", side), ("col", side)]),
    )?;
    // Every tile written and published, so the batch stages through the
    // ring.
    for row in (0..side).step_by(tile[0] as usize) {
        for col in (0..side).step_by(tile[1] as usize) {
            writer.put_matrix_cell(MatrixKey::new(row, col), &Cell { value: 1 })?;
        }
    }
    writer.sync()?;
    drop(writer);
    let mut writer = spec.open_writer(&path)?;
    // 4000 cells in no order over the 16 tiles of the first 256 rows and
    // columns: 250 cells a tile.
    let keys: Vec<MatrixKey> = (0..4000)
        .map(|i| {
            let at = spread(i);
            MatrixKey::new(at % 256, (at >> 20) % 256)
        })
        .collect();
    let tiles = (256 / tile[0]) * (256 / tile[1]);
    let values: Vec<Cell> = (0..4000).map(|value| Cell { value }).collect();
    let before = read_calls();
    writer.put_matrix_cells(&keys, &values)?;
    let calls = read_calls() - before;
    assert!(
        calls <= 2 * tiles + 8,
        "{calls} reads for 4000 cells in {tiles} tiles"
    );

    let ids: Vec<u64> = (0..4000)
        .map(|i| spread(i * 5 + 3) % 20_000)
        .map(spread)
        .collect();
    let ordered = keyed_batch_reads(dir.path(), KeyedStorage::DEFAULT_BATCH_ORDER, &ids)?;
    let as_given = keyed_batch_reads(dir.path(), 0, &ids)?;
    assert!(
        ordered * 4 < as_given,
        "an ordered batch read {ordered} times, the same batch as given {as_given}"
    );
    Ok(())
}
