#![cfg(feature = "mmap")]
//! `mmap_matrix` of a file whose newest publications are not in place yet:
//! one too large for the write-ahead ring (held in an index) and a small
//! one after it (held in the ring). The mapping shows what a cell read
//! shows, for a reader, for a reader that has not followed, and for the
//! writer.

use varlit::{MatrixDimensions, MatrixKey, VarlitFile, VarlitWriter, varlit_format};

varlit_format! {
    pub format Layered {
        magic: b"GAPMLAY1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks {
            matrix Wide(id = 1, dims = [row, col], category = data, tile = [4, 8]) {
                bytes: [u8; 1024],
            }
        }
    }
}

const ROWS: u64 = 24;
const COLS: u64 = 16;

fn keys() -> impl Iterator<Item = MatrixKey> {
    (0..ROWS).flat_map(|row| (0..COLS).map(move |col| MatrixKey::new(row, col)))
}

fn put(writer: &mut VarlitWriter, key: MatrixKey, value: u8) -> varlit::Result<()> {
    writer.write_matrix_cell(
        key,
        &Wide {
            bytes: [value; 1024],
        },
    )?;
    writer.commit_matrix_cell::<Wide>(key)
}

/// Checks that a mapping of `file` shows `expected(key)` in every cell, and
/// that a cell read of the same handle agrees.
fn mapping_shows(file: &VarlitFile, expected: &dyn Fn(MatrixKey) -> u8) -> varlit::Result<()> {
    mapping_and_reads_show(file, expected, expected)
}

/// Checks that a mapping of `file` shows `expected(key)` in every cell and
/// a cell read of the same handle `read(key)`.
fn mapping_and_reads_show(
    file: &VarlitFile,
    expected: &dyn Fn(MatrixKey) -> u8,
    read: &dyn Fn(MatrixKey) -> u8,
) -> varlit::Result<()> {
    // SAFETY: nothing publishes or otherwise modifies the file while the
    // mapping is alive; it is dropped before this function returns.
    let mapping = unsafe { file.mmap_matrix()? };
    let mut cell = Wide { bytes: [0; 1024] };
    for key in keys() {
        let want = [expected(key); 1024];
        let window = mapping.cell_payload_window::<Wide>(key)?;
        assert!(
            window == want,
            "{key:?} maps as {} .. {}, not {}",
            window[0],
            window[1023],
            want[0]
        );
        file.read_matrix_cell(key, &mut cell)?;
        assert!(
            cell.bytes == [read(key); 1024],
            "{key:?} reads as {}",
            cell.bytes[0]
        );
    }
    Ok(())
}

#[test]
fn a_mapping_shows_publications_held_in_an_index_and_in_the_ring() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("layered");
    let spec = Layered::spec()
        .with_ring_bytes(varlit::FormatSpec::MIN_RING_BYTES)
        .with_ring_growth_percent(0);
    let dims = MatrixDimensions::from_pairs([("row", ROWS), ("col", COLS)]);
    let mut writer = spec.create_writer_with_dims(&path, dims)?;
    for key in keys() {
        put(&mut writer, key, 1)?;
    }
    writer.sync()?;
    mapping_shows(writer.file(), &|_| 1)?;

    // Six times the ring in one publication. The last cell is written
    // early too, while the publication still fits the ring, and again at
    // its end: the later value is the one published.
    let last = MatrixKey::new(ROWS - 1, COLS - 1);
    put(&mut writer, last, 7)?;
    for key in keys() {
        put(&mut writer, key, 2)?;
    }
    // The writer's own mapping shows what it published, not what is open.
    mapping_and_reads_show(writer.file(), &|_| 1, &|_| 2)?;
    writer.sync()?;
    let checkpoints = writer.file().storage_stats()?.checkpoints;
    assert_eq!(
        writer.file().storage_stats()?.segments,
        0,
        "the ring grew instead"
    );
    let held = spec.open_reader(&path)?;
    mapping_shows(held.file(), &|_| 2)?;
    mapping_shows(writer.file(), &|_| 2)?;

    // A small publication over one cell of the large one.
    let small = MatrixKey::new(5, 5);
    put(&mut writer, small, 3)?;
    writer.sync()?;
    assert_eq!(
        writer.file().storage_stats()?.checkpoints,
        checkpoints,
        "the publications were put in place"
    );
    let newest = |key: MatrixKey| if key == small { 3 } else { 2 };
    let reader = spec.open_reader(&path)?;
    mapping_shows(reader.file(), &newest)?;
    mapping_shows(writer.file(), &newest)?;
    // A reader that has not followed maps its own generation.
    mapping_shows(held.file(), &|_| 2)?;

    // In place, the mappings show the same.
    writer.checkpoint()?;
    mapping_shows(writer.file(), &newest)?;
    let reader = spec.open_reader(&path)?;
    mapping_shows(reader.file(), &newest)?;
    Ok(())
}
