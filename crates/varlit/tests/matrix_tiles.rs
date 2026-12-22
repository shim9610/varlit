//! Tiled matrix storage through the public API: what the file looks like
//! after overwrites, damage, crashes and readers that fall behind.

use std::io::{Read, Seek, SeekFrom, Write};

#[cfg(feature = "__test-fault-injection")]
use varlit::VarlitFile;
use varlit::{
    Error, FormatSpec, MatrixCellStatus, MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format,
};

varlit_format! {
    pub format Tiled {
        magic: b"TILEDT01";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks {
            matrix Cell(id = 1, dims = [row, col], category = data, tile = [4, 8]) {
                value: u64,
            }
        }
    }
}

fn spec() -> FormatSpec {
    Tiled::spec()
}

fn dims(rows: u64, cols: u64) -> MatrixDimensions {
    MatrixDimensions::from_pairs([("row", rows), ("col", cols)])
}

fn value(reader: &impl CellRead, key: MatrixKey) -> varlit::Result<u64> {
    let mut out = Cell::empty();
    reader.read(key, &mut out)?;
    Ok(out.value)
}

trait CellRead {
    fn read(&self, key: MatrixKey, out: &mut Cell) -> varlit::Result<()>;
}
impl CellRead for varlit::VarlitReader {
    fn read(&self, key: MatrixKey, out: &mut Cell) -> varlit::Result<()> {
        self.read_matrix_cell::<Cell>(key, out)
    }
}
impl CellRead for varlit::VarlitWriter {
    fn read(&self, key: MatrixKey, out: &mut Cell) -> varlit::Result<()> {
        self.read_matrix_cell::<Cell>(key, out)
    }
}

fn put(writer: &mut varlit::VarlitWriter, key: MatrixKey, value: u64) -> varlit::Result<()> {
    writer.write_matrix_cell(key, &Cell { value })?;
    writer.commit_matrix_cell::<Cell>(key)
}

/// Overwriting cells in place never grows the file: the write-ahead ring is
/// a fixed size and every cell keeps its place. Neither does a tile written
/// for the first time: its place was laid out when the matrix was created.
#[test]
fn overwrites_keep_the_file_size_and_new_tiles_add_one_tile() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("size");
    let mut writer = spec().create_writer_with_dims(&path, dims(64, 64))?;
    for row in 0..8 {
        for col in 0..16 {
            put(&mut writer, MatrixKey::new(row, col), 0)?;
        }
    }
    writer.sync()?;
    let len = std::fs::metadata(&path)?.len();
    for round in 1..300u64 {
        put(&mut writer, MatrixKey::new(round % 8, round % 16), round)?;
        put(&mut writer, MatrixKey::new(0, 0), round)?;
        writer.sync()?;
    }
    assert_eq!(
        std::fs::metadata(&path)?.len(),
        len,
        "overwrites grew the file"
    );
    // A cell in a tile nothing has touched fills that tile's place in the
    // region laid out at create: the file does not grow.
    put(&mut writer, MatrixKey::new(40, 40), 1)?;
    writer.sync()?;
    assert_eq!(
        std::fs::metadata(&path)?.len(),
        len,
        "a new tile grew the file"
    );
    let reader = spec().open_reader(&path)?;
    assert_eq!(value(&reader, MatrixKey::new(0, 0))?, 299);
    assert_eq!(value(&reader, MatrixKey::new(40, 40))?, 1);
    Ok(())
}

/// A growing dimension grows past its declared extent; columns are bounded
/// by theirs. Tiles exist only where something was written.
#[test]
fn a_growing_matrix_writes_far_past_its_extent() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grow");
    let growing = spec().with_growing_matrix_dimension("row", 4);
    let mut writer = growing.create_writer_with_dims(&path, dims(4, 1000))?;
    for (row, col) in [(0u64, 0u64), (1_000_000, 999), (5, 500)] {
        put(&mut writer, MatrixKey::new(row, col), row + col)?;
    }
    assert!(matches!(
        writer.write_matrix_cell(MatrixKey::new(0, 1000), &Cell { value: 1 }),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    writer.sync()?;
    let reader = growing.open_reader(&path)?;
    assert_eq!(value(&reader, MatrixKey::new(1_000_000, 999))?, 1_000_999);
    assert_eq!(value(&reader, MatrixKey::new(5, 500))?, 505);
    assert_eq!(
        reader.matrix_cell_status::<Cell>(MatrixKey::new(999_999, 999))?,
        MatrixCellStatus::NotCommitted
    );
    // Three tiles were written. The chunk that reached row 1,000,000 spans
    // half a million rows, but as a hole: on disk the file holds the tiles
    // written, the region records' frames and the anchors inside them.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let on_disk = std::fs::metadata(&path)?.blocks() * 512;
        assert!(on_disk < 16 << 20, "{on_disk} bytes on disk");
    }
    Ok(())
}

/// A reader keeps its snapshot while it is in the ring; once the ring has
/// moved past it, a read says so instead of mixing generations, and
/// `follow` brings the reader to the newest one.
#[test]
fn a_reader_that_falls_behind_the_ring_is_told_to_follow() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("expire");
    let small = spec().with_ring_bytes(80 * 1024);
    let mut writer = small.create_writer_with_dims(&path, dims(8, 8))?;
    put(&mut writer, MatrixKey::new(0, 0), 1)?;
    writer.sync()?;
    let mut old = small.open_reader(&path)?;
    let mut expired = false;
    for round in 2..4000u64 {
        put(&mut writer, MatrixKey::new(0, 0), round)?;
        writer.sync()?;
        match value(&old, MatrixKey::new(0, 0)) {
            Ok(seen) => {
                assert!(!expired, "an expired snapshot answered again");
                assert_eq!(seen, 1, "the old snapshot moved");
            }
            Err(Error::SnapshotExpired { .. }) => {
                expired = true;
                break;
            }
            Err(other) => return Err(other),
        }
    }
    assert!(expired, "the ring never moved past the old snapshot");
    old.follow()?;
    assert!(value(&old, MatrixKey::new(0, 0))? > 1);
    Ok(())
}

/// Changes never published are gone after a reopen, as after a crash; a
/// torn ring frame at the end is ignored, and the publication before it
/// stands.
#[test]
fn unpublished_and_torn_publications_never_reach_a_reopen() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("crash");
    {
        let mut writer = spec().create_writer_with_dims(&path, dims(8, 8))?;
        put(&mut writer, MatrixKey::new(1, 1), 11)?;
        writer.sync()?;
        put(&mut writer, MatrixKey::new(1, 1), 22)?;
        put(&mut writer, MatrixKey::new(2, 2), 22)?;
        // Dropped without a sync.
    }
    {
        let mut writer = spec().open_writer(&path)?;
        assert_eq!(value(&writer, MatrixKey::new(1, 1))?, 11);
        assert_eq!(
            writer.matrix_cell_status::<Cell>(MatrixKey::new(2, 2))?,
            MatrixCellStatus::NotCommitted
        );
        put(&mut writer, MatrixKey::new(1, 1), 33)?;
        writer.sync()?;
    }
    // Damage the newest ring frame: the 33 publication's frame holds the
    // byte pattern of its slot, the cell's encoded value.
    let mut bytes = Vec::new();
    std::fs::File::open(&path)?.read_to_end(&mut bytes)?;
    let needle = 33u64.to_le_bytes();
    let at = bytes
        .windows(8)
        .rposition(|window| window == needle)
        .expect("the frame holds the value");
    let mut file = std::fs::OpenOptions::new().write(true).open(&path)?;
    file.seek(SeekFrom::Start(at as u64))?;
    file.write_all(&[!needle[0]])?;
    file.sync_all()?;
    drop(file);
    let reader = spec().open_reader(&path)?;
    let seen = value(&reader, MatrixKey::new(1, 1))?;
    assert!(seen == 11 || seen == 33, "a damaged frame produced {seen}");
    assert_eq!(seen, 11, "the damaged frame was believed");
    Ok(())
}

/// A flipped bit in a cell's bytes is a checksum mismatch on read; one in a
/// tile's commit bitmap makes the category's reads fail and is a finding
/// of `verify_matrix_metadata`, and clearing the category recovers it.
#[test]
fn a_tile_header_that_names_another_tile_is_reported() -> varlit::Result<()> {
    // A chunk offset or a page moved inside the file puts whole, valid tiles
    // where others belong: every header still passes its own checksum. The
    // verification pass checks each header against the place it was read
    // from, not against the coordinates the header itself names.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("moved");
    let (first, second) = (0x1111_2222_3333_4444u64, 0x5555_6666_7777_8888u64);
    {
        let small = spec().with_ring_bytes(69_632);
        let mut writer = small.create_writer_with_dims(&path, dims(128, 8))?;
        put(&mut writer, MatrixKey::new(0, 0), first)?;
        put(&mut writer, MatrixKey::new(100, 0), second)?;
        writer.sync()?;
        for round in 0..600 {
            put(&mut writer, MatrixKey::new(50, 0), round)?;
            writer.sync()?;
        }
    }
    assert!(
        spec()
            .open_reader(&path)?
            .verify_matrix_metadata()?
            .findings
            .is_empty()
    );
    let mut bytes = Vec::new();
    std::fs::File::open(&path)?.read_to_end(&mut bytes)?;
    // Each tile's header starts at the last tile magic before its cell.
    let header_of = |marker: u64| {
        let cell = bytes
            .windows(8)
            .position(|window| window == marker.to_le_bytes())
            .expect("the cell is in place");
        bytes[..cell]
            .windows(4)
            .rposition(|window| window == b"VTIL")
            .expect("its tile has a header")
    };
    let (from, to) = (header_of(second), header_of(first));
    assert_ne!(from, to);
    // The checked part of a header: magic, version, block, coordinates, CRC.
    let header = bytes[from..from + 36].to_vec();
    let mut file = std::fs::OpenOptions::new().write(true).open(&path)?;
    file.seek(SeekFrom::Start(to as u64))?;
    file.write_all(&header)?;
    file.sync_all()?;
    drop(file);
    let report = spec().open_reader(&path)?.verify_matrix_metadata()?;
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert!(matches!(
        report.recommended_actions[..],
        [varlit::MatrixRecoveryAction::ClearCategory { .. }]
    ));
    Ok(())
}

#[test]
fn damage_in_place_is_reported_and_a_category_clear_recovers() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("damage");
    let marker = 0x5eed_5eed_5eed_5eedu64;
    {
        // The smallest ring, cycled through another tile until the first
        // tile's frames are checkpointed and overwritten: its bytes are then
        // only in place.
        let small = spec().with_ring_bytes(69_632);
        let mut writer = small.create_writer_with_dims(&path, dims(128, 8))?;
        put(&mut writer, MatrixKey::new(0, 0), marker)?;
        put(&mut writer, MatrixKey::new(0, 1), 7)?;
        writer.sync()?;
        for round in 0..600 {
            put(&mut writer, MatrixKey::new(100, 0), round)?;
            writer.sync()?;
        }
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)?.read_to_end(&mut bytes)?;
    let copies = bytes
        .windows(8)
        .filter(|window| *window == marker.to_le_bytes())
        .count();
    assert_eq!(copies, 1, "the marker is in its tile and nowhere else");
    let at = bytes
        .windows(8)
        .position(|window| window == marker.to_le_bytes())
        .expect("the cell is in place");
    let flip = |offset: usize| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?;
        let mut byte = [0u8];
        file.seek(SeekFrom::Start(offset as u64))?;
        file.read_exact(&mut byte)?;
        file.seek(SeekFrom::Start(offset as u64))?;
        file.write_all(&[byte[0] ^ 1])?;
        file.sync_all()
    };
    flip(at)?;
    let reader = spec().open_reader(&path)?;
    assert!(matches!(
        value(&reader, MatrixKey::new(0, 0)),
        Err(Error::MatrixChecksumMismatch { .. })
    ));
    assert_eq!(value(&reader, MatrixKey::new(0, 1))?, 7);
    drop(reader);
    flip(at)?;

    // The tile's bitmap sits between its 40-byte header and its slots; the
    // first slot starts 8-aligned after the bitmap and its checksum.
    let bitmap = at - 8; // 32 cells: 4 bitmap bytes and 4 checksum bytes
    flip(bitmap)?;
    let reader = spec().open_reader(&path)?;
    assert!(value(&reader, MatrixKey::new(0, 1)).is_err());
    let report = reader.verify_matrix_metadata()?;
    assert!(
        !report.findings.is_empty(),
        "the damaged bitmap went unreported"
    );
    drop(reader);
    // Clearing the category resets the damaged bitmap; rebuilding from the
    // per-cell checksums then commits every cell whose bytes are intact.
    let mut writer = spec().open_writer(&path)?;
    writer.clear_matrix_category("data")?;
    // The two intact cells of the damaged tile, and the other tile's one.
    assert_eq!(writer.rebuild_matrix_commit_from_crc::<Cell>()?, 3);
    writer.sync()?;
    drop(writer);
    let reader = spec().open_reader(&path)?;
    assert_eq!(value(&reader, MatrixKey::new(0, 0))?, marker);
    assert_eq!(value(&reader, MatrixKey::new(0, 1))?, 7);
    Ok(())
}

/// A cell read is charged against `MaterializedBytes` before anything is
/// allocated for it.
#[test]
fn a_cell_read_is_refused_by_the_materialization_limit() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("limit");
    {
        let mut writer = spec().create_writer_with_dims(&path, dims(8, 8))?;
        put(&mut writer, MatrixKey::new(0, 0), 9)?;
        writer.sync()?;
    }
    let tight = spec().read_limits().with_max_materialized_bytes(4);
    let reader = spec().open_reader_with_limits(&path, tight)?;
    assert!(matches!(
        value(&reader, MatrixKey::new(0, 0)),
        Err(Error::LimitExceeded { .. })
    ));
    Ok(())
}

/// A large matrix file opens from an anchor: its tiles are records like any
/// other, and the open frames about one anchor spacing of them.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_large_matrix_file_opens_from_an_anchor() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("anchored");
    let anchored = spec().with_anchors(varlit::AnchorPolicy::every(16, true));
    {
        let mut writer = anchored.create_writer_with_dims(&path, dims(4096, 64))?;
        for row in (0..4096).step_by(4) {
            for col in (0..64).step_by(8) {
                put(&mut writer, MatrixKey::new(row, col), row * 64 + col)?;
            }
            if row % 256 == 0 {
                writer.sync()?;
            }
        }
        writer.sync()?;
    }
    let before = VarlitFile::records_framed();
    let reader = anchored.open_reader(&path)?;
    let framed = VarlitFile::records_framed() - before;
    assert!(framed < 400, "the open framed {framed} records");
    assert_eq!(value(&reader, MatrixKey::new(4092, 56))?, 4092 * 64 + 56);
    assert_eq!(value(&reader, MatrixKey::new(0, 0))?, 0);
    Ok(())
}

fn filled_grid(path: &std::path::Path, rows: u64, cols: u64) -> varlit::Result<()> {
    let mut writer = spec().create_writer_with_dims(path, dims(rows, cols))?;
    for row in 0..rows {
        for col in 0..cols {
            put(&mut writer, MatrixKey::new(row, col), row * 1000 + col)?;
        }
    }
    writer.sync().map(|_| ())
}

/// A region is read row-major into the caller's buffer, page by page: each
/// page fills what the buffer holds and names where to continue, across
/// tile boundaries, until the region is done.
#[test]
fn a_region_reads_in_pages_that_continue_where_they_stopped() -> varlit::Result<()> {
    use varlit::MatrixRegion;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("region");
    filled_grid(&path, 20, 30)?;
    let reader = spec().open_reader(&path)?;
    // 5 rows x 13 columns crossing tile rows (4) and tile columns (8).
    let region = MatrixRegion::new(3..8, 5..18);
    let mut expected = Vec::new();
    for row in 3..8 {
        for col in 5..18 {
            expected.push(row * 1000 + col);
        }
    }
    for page_len in [1usize, 7, 13, 64, 100] {
        let mut got = Vec::new();
        let mut out = vec![Cell::empty(); page_len];
        let mut page = reader.read_matrix_region_into::<Cell>(region, &mut out)?;
        loop {
            got.extend(out[..page.filled].iter().map(|cell| cell.value));
            let Some(next) = page.next else { break };
            assert_eq!(
                page.filled, page_len,
                "a page ended before its buffer was full"
            );
            page = reader.read_matrix_region_from::<Cell>(next, &mut out)?;
        }
        assert_eq!(got, expected, "page of {page_len}");
    }
    // The encoded form matches.
    let mut bytes = vec![0u8; 8 * 30];
    let page = reader.read_matrix_region_bytes_into::<Cell>(region, &mut bytes)?;
    assert_eq!(page.filled, 30);
    let first: Vec<u64> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|b| u64::from_le_bytes(*b))
        .collect();
    assert_eq!(first, expected[..30]);
    let cursor = page.next.expect("the region goes on");
    assert_eq!(cursor.next_key(), MatrixKey::new(5, 9));
    Ok(())
}

/// A row and a column are regions one cell wide.
#[test]
fn rows_and_columns_are_one_wide_regions() -> varlit::Result<()> {
    use varlit::MatrixRegion;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("rowcol");
    filled_grid(&path, 12, 20)?;
    let reader = spec().open_reader(&path)?;
    let mut row = vec![Cell::empty(); 20];
    let page = reader.read_matrix_region_into::<Cell>(MatrixRegion::row(9, 0..20), &mut row)?;
    assert_eq!((page.filled, page.next), (20, None));
    assert!(
        row.iter()
            .enumerate()
            .all(|(c, cell)| cell.value == 9000 + c as u64)
    );
    let mut column = vec![Cell::empty(); 12];
    let page =
        reader.read_matrix_region_into::<Cell>(MatrixRegion::column(17, 0..12), &mut column)?;
    assert_eq!((page.filled, page.next), (12, None));
    assert!(
        column
            .iter()
            .enumerate()
            .all(|(r, cell)| cell.value == r as u64 * 1000 + 17)
    );
    Ok(())
}

/// Out-of-bounds regions and uncommitted cells are refused, as by the cell
/// reads.
#[test]
fn a_region_read_refuses_what_a_cell_read_refuses() -> varlit::Result<()> {
    use varlit::MatrixRegion;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refuse");
    {
        let mut writer = spec().create_writer_with_dims(&path, dims(8, 8))?;
        put(&mut writer, MatrixKey::new(0, 0), 1)?;
        put(&mut writer, MatrixKey::new(0, 2), 3)?;
        writer.sync()?;
    }
    let reader = spec().open_reader(&path)?;
    let mut out = vec![Cell::empty(); 8];
    assert!(matches!(
        reader.read_matrix_region_into::<Cell>(MatrixRegion::row(0, 0..3), &mut out),
        Err(Error::MatrixNotCommitted)
    ));
    assert!(matches!(
        reader.read_matrix_region_into::<Cell>(MatrixRegion::row(0, 0..9), &mut out),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    assert!(matches!(
        reader.read_matrix_region_into::<Cell>(MatrixRegion::new(2..2, 0..1), &mut out),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    let mut bytes = vec![0u8; 7];
    assert!(
        reader
            .read_matrix_region_bytes_into::<Cell>(MatrixRegion::row(0, 0..1), &mut bytes)
            .is_err()
    );
    Ok(())
}

/// A page is one snapshot: while another thread publishes whole-grid
/// generations, every page a reader takes holds a single generation.
#[test]
fn a_page_never_mixes_generations() -> varlit::Result<()> {
    use varlit::MatrixRegion;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pages");
    let mut writer = spec().create_writer_with_dims(&path, dims(16, 16))?;
    for row in 0..16 {
        for col in 0..16 {
            put(&mut writer, MatrixKey::new(row, col), 0)?;
        }
    }
    writer.sync()?;
    let reader_path = path.clone();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = done.clone();
    let checker = std::thread::spawn(move || -> varlit::Result<u64> {
        let mut reader = spec().open_reader(&reader_path)?;
        let mut out = vec![Cell::empty(); 256];
        let mut pages = 0;
        // Once the writer stops nothing expires, so a reader starved of every
        // read while it ran still reads once after.
        while !stop.load(std::sync::atomic::Ordering::Relaxed) || pages == 0 {
            reader.follow()?;
            // A reader the writer's ring moves past expires and follows
            // again: that is the contract, not a mixed page.
            let page = match reader
                .read_matrix_region_into::<Cell>(MatrixRegion::new(0..16, 0..16), &mut out)
            {
                Err(varlit::Error::SnapshotExpired { .. }) => continue,
                page => page?,
            };
            assert_eq!(page.filled, 256);
            let first = out[0].value;
            assert!(
                out.iter().all(|cell| cell.value == first),
                "a page mixed generations"
            );
            pages += 1;
        }
        Ok(pages)
    });
    for generation in 1..150u64 {
        for row in 0..16 {
            for col in 0..16 {
                put(&mut writer, MatrixKey::new(row, col), generation)?;
            }
        }
        writer.sync()?;
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let pages = checker.join().expect("the checker panicked")?;
    assert!(pages > 0);
    Ok(())
}

/// A batch of keys is read in the caller's order, whatever order the keys
/// come in, across tiles, with repeats, and past one decode batch.
#[test]
fn a_key_batch_reads_in_key_order_with_repeats() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("keys");
    filled_grid(&path, 40, 60)?;
    // Scattered keys: a stride walk over the grid, then repeats.
    let mut keys: Vec<MatrixKey> = (0..1500u64)
        .map(|i| {
            let linear = (i * 1031) % 2400;
            MatrixKey::new(linear / 60, linear % 60)
        })
        .collect();
    keys.extend_from_slice(&[
        MatrixKey::new(7, 7),
        MatrixKey::new(39, 59),
        MatrixKey::new(7, 7),
    ]);
    let expected: Vec<u64> = keys.iter().map(|k| k.row() * 1000 + k.col()).collect();
    let reader = spec().open_reader(&path)?;
    let mut out = vec![Cell::empty(); keys.len()];
    reader.read_matrix_cells_into::<Cell>(&keys, &mut out)?;
    assert_eq!(out.iter().map(|c| c.value).collect::<Vec<_>>(), expected);
    let mut bytes = vec![0u8; keys.len() * 8];
    reader.read_matrix_cells_bytes_into::<Cell>(&keys, &mut bytes)?;
    let decoded: Vec<u64> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|b| u64::from_le_bytes(*b))
        .collect();
    assert_eq!(decoded, expected);
    // Seven channels of the latest row.
    let picks: Vec<MatrixKey> = [53u64, 2, 31, 9, 44, 17, 58]
        .iter()
        .map(|ch| MatrixKey::new(39, *ch))
        .collect();
    let mut seven = vec![Cell::empty(); 7];
    reader.read_matrix_cells_into::<Cell>(&picks, &mut seven)?;
    assert_eq!(
        seven.iter().map(|c| c.value).collect::<Vec<_>>(),
        vec![39053, 39002, 39031, 39009, 39044, 39017, 39058]
    );
    // An empty batch reads nothing.
    reader.read_matrix_cells_into::<Cell>(&[], &mut [])?;
    // A writer reads its own unpublished values the same way.
    let mut writer = spec().open_writer(&path)?;
    writer.write_matrix_cell(MatrixKey::new(39, 2), &Cell { value: 1 })?;
    writer.commit_matrix_cell::<Cell>(MatrixKey::new(39, 2))?;
    writer.read_matrix_cells_into::<Cell>(&picks, &mut seven)?;
    assert_eq!(seven[1].value, 1);
    assert_eq!(seven[0].value, 39053);
    Ok(())
}

/// A key batch refuses what a cell read refuses, and an output of the
/// wrong length.
#[test]
fn a_key_batch_refuses_what_a_cell_read_refuses() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("keyrefuse");
    {
        let mut writer = spec().create_writer_with_dims(&path, dims(8, 8))?;
        put(&mut writer, MatrixKey::new(0, 0), 1)?;
        put(&mut writer, MatrixKey::new(5, 6), 2)?;
        writer.sync()?;
    }
    let reader = spec().open_reader(&path)?;
    let mut out = vec![Cell::empty(); 2];
    reader
        .read_matrix_cells_into::<Cell>(&[MatrixKey::new(5, 6), MatrixKey::new(0, 0)], &mut out)?;
    assert_eq!((out[0].value, out[1].value), (2, 1));
    // Same tile, uncommitted neighbour.
    assert!(matches!(
        reader.read_matrix_cells_into::<Cell>(
            &[MatrixKey::new(0, 0), MatrixKey::new(0, 1)],
            &mut out
        ),
        Err(Error::MatrixNotCommitted)
    ));
    // A tile never written.
    assert!(matches!(
        reader.read_matrix_cells_into::<Cell>(
            &[MatrixKey::new(0, 0), MatrixKey::new(0, 7)],
            &mut out
        ),
        Err(Error::MatrixNotCommitted)
    ));
    assert!(matches!(
        reader.read_matrix_cells_into::<Cell>(
            &[MatrixKey::new(0, 0), MatrixKey::new(8, 0)],
            &mut out
        ),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    assert!(matches!(
        reader.read_matrix_cells_into::<Cell>(&[MatrixKey::new(0, 0)], &mut out),
        Err(Error::MatrixSizeMismatch { .. })
    ));
    let mut bytes = vec![0u8; 15];
    assert!(
        reader
            .read_matrix_cells_bytes_into::<Cell>(
                &[MatrixKey::new(0, 0), MatrixKey::new(5, 6)],
                &mut bytes
            )
            .is_err()
    );
    let mut bytes = vec![0u8; 8];
    assert!(matches!(
        reader.read_matrix_cells_bytes_into::<Cell>(
            &[MatrixKey::new(0, 0), MatrixKey::new(5, 6)],
            &mut bytes
        ),
        Err(Error::MatrixSizeMismatch { .. })
    ));
    Ok(())
}

/// A key batch is one snapshot: while another thread publishes whole-grid
/// generations, every batch a reader takes holds a single generation.
#[test]
fn a_key_batch_never_mixes_generations() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("keygen");
    let mut writer = spec().create_writer_with_dims(&path, dims(16, 16))?;
    for row in 0..16 {
        for col in 0..16 {
            put(&mut writer, MatrixKey::new(row, col), 0)?;
        }
    }
    writer.sync()?;
    let keys: Vec<MatrixKey> = (0..64u64)
        .map(|i| MatrixKey::new((i * 7) % 16, (i * 11) % 16))
        .collect();
    let reader_path = path.clone();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = done.clone();
    let checker = std::thread::spawn(move || -> varlit::Result<u64> {
        let mut reader = spec().open_reader(&reader_path)?;
        let mut out = vec![Cell::empty(); keys.len()];
        let mut batches = 0;
        while !stop.load(std::sync::atomic::Ordering::Relaxed) || batches == 0 {
            reader.follow()?;
            // An expired snapshot follows again (see `a_page_never_mixes_generations`).
            match reader.read_matrix_cells_into::<Cell>(&keys, &mut out) {
                Err(varlit::Error::SnapshotExpired { .. }) => continue,
                read => read?,
            }
            let first = out[0].value;
            assert!(
                out.iter().all(|cell| cell.value == first),
                "a batch mixed generations"
            );
            batches += 1;
        }
        Ok(batches)
    });
    for generation in 1..150u64 {
        for row in 0..16 {
            for col in 0..16 {
                put(&mut writer, MatrixKey::new(row, col), generation)?;
            }
        }
        writer.sync()?;
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let batches = checker.join().expect("the checker panicked")?;
    assert!(batches > 0);
    Ok(())
}

varlit_format! {
    pub format TiledWithTails {
        magic: b"TILEDHT1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        index: header_tails;
        commit: transaction_marker(on_flush);
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks {
            matrix TCell(id = 1, dims = [row, col], category = data, tile = [4, 8]) { value: u64, }
            fixed Note(id = 2) { seq: u64 }
        }
    }
}

varlit_format! {
    pub format TiledWithSlots {
        magic: b"TILEDHS1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        header_slots {
            capacity: 256;
            integrity: rolling;
            blocks: [Mark];
        }
        blocks {
            matrix SCell(id = 1, dims = [row, col], category = data, tile = [4, 8]) { value: u64, }
            variable Mark(id = 2) { at: u64, }
        }
    }
}

/// A header tail region and a header slot region both grow the file header;
/// the matrix's records start after it, wherever that is, so both combine
/// with a matrix: cells, records and the region survive a reopen.
#[test]
fn header_tails_and_header_slots_combine_with_a_matrix() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tails");
    {
        let mut writer = TiledWithTails::spec().create_writer_with_dims(&path, dims(10, 10))?;
        for i in 0..30u64 {
            let key = MatrixKey::new(i % 10, (i * 3) % 10);
            writer.write_matrix_cell(key, &TCell { value: i })?;
            writer.commit_matrix_cell::<TCell>(key)?;
            writer.push(&Note { seq: i })?;
            // `transaction_marker(on_flush)`: the flush commits the records,
            // the sync makes them and the matrix durable.
            writer.flush()?;
            writer.sync()?;
        }
    }
    let reader = TiledWithTails::spec().open_reader(&path)?;
    let mut cell = TCell::empty();
    reader.read_matrix_cell::<TCell>(MatrixKey::new(9, 7), &mut cell)?;
    assert_eq!(cell.value, 29);
    let mut notes = Vec::new();
    reader.decode_blocks_into::<Note>(&mut notes)?;
    assert_eq!(notes.len(), 30);
    assert_eq!(notes[29].seq, 29);

    let path = dir.path().join("slots");
    {
        let mut writer = TiledWithSlots::spec().create_writer_with_dims(&path, dims(10, 10))?;
        for i in 0..30u64 {
            let key = MatrixKey::new(i % 10, (i * 7) % 10);
            writer.write_matrix_cell(key, &SCell { value: i })?;
            writer.commit_matrix_cell::<SCell>(key)?;
            writer.write_header_block(&Mark { at: i })?;
            writer.sync()?;
        }
    }
    let reader = TiledWithSlots::spec().open_reader(&path)?;
    let mut cell = SCell::empty();
    reader.read_matrix_cell::<SCell>(MatrixKey::new(9, 3), &mut cell)?;
    assert_eq!(cell.value, 29);
    let mut mark = Mark::empty();
    assert!(reader.read_header_block(&mut mark)?);
    assert_eq!(mark.at, 29);
    Ok(())
}

/// Records and a growing matrix appended in turn, many times: each new chunk
/// of the matrix is appended between records, wherever the file ends, and
/// its offset is found again after a reopen. Cells of every chunk and every
/// record read back, and a writer reopened in the middle carries on.
#[test]
fn records_appended_between_the_chunks_of_a_growing_matrix() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("interleaved");
    let spec = TiledWithTails::spec().with_growing_matrix_dimension("row", 4);
    // Tile rows are 4 cells high and chunk 0 holds one tile row: rows up to
    // 4096 take chunks 0 to 10, each appended after the records before it.
    let rows = 4096u64;
    let write = |writer: &mut varlit::VarlitWriter, from: u64, to: u64| {
        for row in from..to {
            let key = MatrixKey::new(row, row % 10);
            writer.put_matrix_cell(key, &TCell { value: row * 7 })?;
            writer.push(&Note { seq: row })?;
            if row % 64 == 63 {
                writer.flush()?;
                writer.sync()?;
            }
        }
        writer.flush()?;
        writer.sync()
    };
    {
        let mut writer = spec.create_writer_with_dims(&path, dims(4, 10))?;
        write(&mut writer, 0, rows / 2)?;
    }
    {
        let mut writer = spec.open_writer(&path)?;
        write(&mut writer, rows / 2, rows)?;
    }
    let reader = spec.open_reader(&path)?;
    let mut cell = TCell::empty();
    for row in 0..rows {
        reader.read_matrix_cell::<TCell>(MatrixKey::new(row, row % 10), &mut cell)?;
        assert_eq!(cell.value, row * 7, "row {row}");
    }
    assert!(matches!(
        reader.read_matrix_cell::<TCell>(MatrixKey::new(5, 0), &mut cell),
        Err(Error::MatrixNotCommitted)
    ));
    let mut notes = Vec::new();
    reader.decode_blocks_into::<Note>(&mut notes)?;
    assert_eq!(notes.len() as u64, rows);
    assert!(notes.iter().enumerate().all(|(i, n)| n.seq == i as u64));
    Ok(())
}

varlit_format! {
    pub format SmallRecords {
        magic: b"SMALLREC";
        version: 1;
        limits {
            record_payload: 131_072;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks {
            matrix Kib4(id = 1, dims = [row, col], category = data, tile = [1, 8]) {
                v: [u64; 512],
            }
        }
    }
}

/// A growing matrix whose chunk 0 fits one region record and whose later
/// chunks take several: every chunk's records are a full record apart, the
/// stride chunk 0 was given although it had no second record to measure it
/// by. (A stride of 0 put a chunk's second record on its first, and runs read
/// other cells' bytes.)
#[test]
fn later_chunks_of_several_records_keep_their_tiles_apart() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("small-records");
    // Tiles of 8 cells of 4 KiB: 3 to a 128 KiB record. Chunk 0 holds 2 tile
    // rows (one record); chunk 2 holds 4 (two records), chunk 5 32 (eleven).
    let spec = SmallRecords::spec().with_growing_matrix_dimension("row", 2);
    let rows = 64u64;
    let value = |row: u64, col: u64| Kib4 {
        v: [row * 8 + col; 512],
    };
    {
        let mut writer = spec.create_writer_with_dims(&path, dims(2, 8))?;
        for row in 0..rows {
            for col in 0..8 {
                writer.put_matrix_cell(MatrixKey::new(row, col), &value(row, col))?;
            }
            if row % 8 == 7 {
                writer.sync()?;
            }
        }
    }
    let reader = spec.open_reader(&path)?;
    let mut cell = Kib4::empty();
    for row in 0..rows {
        for col in 0..8 {
            reader.read_matrix_cell(MatrixKey::new(row, col), &mut cell)?;
            assert_eq!(cell.v, value(row, col).v, "cell ({row}, {col})");
        }
    }
    let mut run = vec![0u8; 8 * 512 * 8];
    for row in 0..rows {
        reader.read_matrix_run_bytes_into::<Kib4>(MatrixKey::new(row, 0), &mut run)?;
        for (col, bytes) in run.as_chunks::<{ 512 * 8 }>().0.iter().enumerate() {
            let first = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            assert_eq!(first, row * 8 + col as u64, "run of row {row}");
        }
    }
    Ok(())
}

#[test]
fn diagnosing_a_tiled_matrix_file_reports_no_storage_warnings() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("diagnose");
    let mut writer = spec().create_writer_with_dims(&path, dims(16, 16))?;
    put(&mut writer, MatrixKey::new(1, 2), 7)?;
    writer.sync()?;
    drop(writer);
    let report = spec().diagnose_file(&path);
    let storage: Vec<_> = report
        .items
        .iter()
        .filter(|item| item.code.starts_with("matrix.storage."))
        .map(|item| item.code)
        .collect();
    assert!(
        storage.is_empty(),
        "tiled storage uses no sparse files, allocation maps or range removal, \
         so none of their warnings apply: {storage:?}"
    );
    Ok(())
}

// ---- a writer process killed mid-publication ----
//
// The crash tests above replay prefixes of writes in memory. This one kills
// a real writer process at arbitrary moments and reopens the real file. A
// killed process loses nothing the kernel already accepted, so this checks
// the publication protocol against partial sequences of system calls, not
// against power loss.

const CRASH_CHILD: &str = "VARLIT_MATRIX_CRASH_CHILD";
const CRASH_ROWS: u64 = 32;
const CRASH_COLS: u64 = 32;

/// A ring small enough that the child checkpoints every few publications,
/// so kills land in checkpoints as well as in publications.
fn crash_spec() -> FormatSpec {
    spec().with_ring_bytes(4096 + 64 * 1024)
}

/// A killed writer leaves its lock file behind; the next one breaks it once
/// that process is gone, as an application recovering from a crash would.
fn writer_after_kill(path: &std::path::Path) -> varlit::Result<varlit::VarlitWriter> {
    crash_spec()
        .open_writer_with_lock_policy(path, varlit::WriterLockBreakPolicy::BreakIfProcessAbsent)
}

fn crash_keys() -> impl Iterator<Item = MatrixKey> {
    (0..CRASH_ROWS).flat_map(|row| (0..CRASH_COLS).map(move |col| MatrixKey::new(row, col)))
}

fn acked(path: &std::path::Path) -> u64 {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| {
            bytes
                .get(..8)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
        })
        .unwrap_or(0)
}

/// Every cell of the file holds one round's value: a publication is whole
/// or absent. Returns that round.
fn one_round(reader: &impl CellRead, context: &str) -> varlit::Result<u64> {
    let round = value(reader, MatrixKey::new(0, 0))?;
    for key in crash_keys() {
        assert_eq!(
            value(reader, key)?,
            round,
            "{context}: cell {key:?} is from another publication"
        );
    }
    Ok(round)
}

/// The writer the parent test kills; `a_killed_writer_leaves_whole_publications`
/// runs it with `--ignored`.
#[test]
#[ignore = "subprocess entry point; run by a_killed_writer_leaves_whole_publications"]
fn crash_child_publishes_rounds_until_killed() -> varlit::Result<()> {
    let Some(path) = std::env::var_os(CRASH_CHILD) else {
        return Ok(());
    };
    let path = std::path::PathBuf::from(path);
    let ack = path.with_extension("ack");
    let mut writer = writer_after_kill(&path)?;
    let mut round = value(&writer, MatrixKey::new(0, 0))?;
    loop {
        round += 1;
        for key in crash_keys() {
            put(&mut writer, key, round)?;
        }
        writer.sync()?;
        // Only after the publication is acknowledged, and replaced whole: a
        // kill never leaves a half-written acknowledgement.
        let staged = ack.with_extension("ack-next");
        std::fs::write(&staged, round.to_le_bytes())?;
        std::fs::rename(&staged, &ack)?;
    }
}

#[test]
fn a_killed_writer_leaves_whole_publications() -> varlit::Result<()> {
    if std::env::var_os(CRASH_CHILD).is_some() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("killed");
    let ack = path.with_extension("ack");
    {
        let mut writer =
            crash_spec().create_writer_with_dims(&path, dims(CRASH_ROWS, CRASH_COLS))?;
        for key in crash_keys() {
            put(&mut writer, key, 0)?;
        }
        writer.sync()?;
    }
    let mut last = 0;
    let mut advanced = 0;
    // Different delays put the kill in different places: staging, ring
    // frames, the sync, the header update, a checkpoint's in-place writes.
    for attempt in 0..32u64 {
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "crash_child_publishes_rounds_until_killed",
                "--ignored",
                "--test-threads=1",
            ])
            .env(CRASH_CHILD, &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        // Wait until the child has published at least once (process start-up
        // time varies widely between machines), then let it run a little
        // longer so the kill lands somewhere in a later publication.
        let started = std::time::Instant::now();
        while acked(&ack) <= last {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "attempt {attempt}: the child published nothing in 60 s"
            );
            assert!(
                child.try_wait()?.is_none(),
                "attempt {attempt}: the child exited by itself"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::thread::sleep(std::time::Duration::from_millis((attempt * 37) % 300));
        child.kill()?;
        child.wait()?;
        let acknowledged = acked(&ack);

        let reader = crash_spec().open_reader(&path)?;
        let seen = one_round(&reader, "reader after kill")?;
        assert!(
            seen == acknowledged || seen == acknowledged + 1,
            "attempt {attempt}: the file shows round {seen}, the writer acknowledged {acknowledged}"
        );
        assert!(
            seen >= last,
            "attempt {attempt}: round went back from {last} to {seen}"
        );
        let report = reader.verify_matrix_metadata()?;
        assert!(
            report.findings.is_empty(),
            "attempt {attempt}: {:?}",
            report.findings
        );
        drop(reader);

        // A publication whose frames are complete in the ring but whose
        // header update never happened is finished by the next writer: its
        // recovery may adopt one round more than a reader saw, never less
        // and never a partial one, and readers then see what it adopted.
        let writer = writer_after_kill(&path)?;
        let adopted = one_round(&writer, "writer after kill")?;
        assert!(
            adopted == seen || adopted == seen + 1,
            "attempt {attempt}: recovery adopted round {adopted}, a reader saw {seen}"
        );
        assert!(
            adopted <= acknowledged + 1,
            "attempt {attempt}: recovery adopted round {adopted}, acknowledged {acknowledged}"
        );
        drop(writer);
        assert_eq!(
            one_round(&crash_spec().open_reader(&path)?, "reader after recovery")?,
            adopted
        );
        advanced += u64::from(adopted > last);
        last = adopted;
    }
    assert_eq!(advanced, 32, "every run published at least one round");
    Ok(())
}

/// A region entry rewritten to describe no region is refused when the
/// matrix is opened, and a chunk-0 offset no tile can be at is refused when a
/// tile is looked up; neither is added to. (The `matrix_arbitrary` fuzz
/// target found an overflow in the read path of the earlier layout.)
#[test]
fn a_region_entry_that_cannot_be_a_region_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("hostile-region");
    let key = MatrixKey::new(1, 2);
    {
        let mut writer = spec().create_writer_with_dims(&path, dims(16, 16))?;
        put(&mut writer, key, 7)?;
        writer.sync()?;
    }
    assert_eq!(value(&spec().open_reader(&path)?, key)?, 7);
    let original = std::fs::read(&path)?;
    // The metadata record's payload starts at its magic; block 0's region
    // entry (tiles per record, stride, extents, chunk 0 offset) follows its 80 fixed
    // bytes and the 288-byte fresh-tile area.
    let meta = original
        .windows(4)
        .position(|window| window == b"VMTA")
        .expect("the metadata record");
    let entry = meta + 80 + 288;
    let hostile = |field: usize, raw: u64| -> varlit::Result<()> {
        let mut bytes = original.clone();
        bytes[entry + field..entry + field + 8].copy_from_slice(&raw.to_le_bytes());
        std::fs::write(&path, &bytes)?;
        Ok(())
    };
    for (field, raw) in [(0, 0), (32, 0)] {
        hostile(field, raw)?;
        assert!(matches!(
            spec().open_reader(&path),
            Err(Error::InvalidMatrixLayout)
        ));
    }
    hostile(32, u64::MAX - 8)?;
    let reader = spec().open_reader(&path)?;
    let mut out = Cell::empty();
    assert!(matches!(
        reader.read_matrix_cell::<Cell>(key, &mut out),
        Err(Error::InvalidMatrixLayout)
    ));
    assert!(matches!(
        reader.matrix_cell_status::<Cell>(key),
        Err(Error::InvalidMatrixLayout)
    ));
    Ok(())
}

varlit_format! {
    pub format WideTiled {
        magic: b"TILEDW01";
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

/// One sync that overwrites more than the write-ahead ring can hold (here
/// 32 MiB of 1 KiB cells against a ring of at most 16 MiB) streams the rest
/// through overflow regions and still publishes atomically: readers see all
/// of it or none of it, a reopen finds it, the file verifies, and repeating
/// it reuses the regions instead of growing the file each time.
#[test]
fn a_sync_larger_than_the_ring_publishes_whole_and_reuses_its_overflow() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("wide");
    let (rows, cols) = (256u64, 128u64);
    let fill = |writer: &mut varlit::VarlitWriter, value: u8| -> varlit::Result<()> {
        for row in 0..rows {
            for col in 0..cols {
                let key = MatrixKey::new(row, col);
                writer.write_matrix_cell(
                    key,
                    &Wide {
                        bytes: [value; 1024],
                    },
                )?;
                writer.commit_matrix_cell::<Wide>(key)?;
            }
        }
        writer.sync().map(|_| ())
    };
    let check = |reader: &varlit::VarlitReader, value: u8| -> varlit::Result<()> {
        let mut out = Wide::empty();
        for row in (0..rows).step_by(7) {
            for col in (0..cols).step_by(5) {
                reader.read_matrix_cell::<Wide>(MatrixKey::new(row, col), &mut out)?;
                assert!(
                    out.bytes.iter().all(|b| *b == value),
                    "({row}, {col}) is not {value}"
                );
            }
        }
        Ok(())
    };
    let mut writer = WideTiled::spec().create_writer_with_dims(&path, dims(rows, cols))?;
    fill(&mut writer, 1)?;
    let mut reader = WideTiled::spec().open_reader(&path)?;
    check(&reader, 1)?;
    fill(&mut writer, 2)?;
    check(&reader, 1)?;
    reader.follow()?;
    check(&reader, 2)?;
    let after_first = std::fs::metadata(&path)?.len();
    for value in 3..7 {
        fill(&mut writer, value)?;
    }
    let grown = std::fs::metadata(&path)?.len() - after_first;
    assert!(
        grown < 64 << 20,
        "four more rewrites of 32 MiB grew the file by {grown} bytes"
    );
    drop(writer);
    let reopened = WideTiled::spec().open_reader(&path)?;
    check(&reopened, 6)?;
    reopened.verify_matrix_metadata()?;
    let report = WideTiled::spec().diagnose_file(&path);
    let problems: Vec<_> = report
        .items
        .iter()
        .filter(|item| {
            matches!(
                item.code,
                "file.matrix.recovery_finding" | "file.matrix.verification_failed"
            ) || item.code.starts_with("matrix.")
        })
        .map(|item| item.code)
        .collect();
    assert!(
        problems.is_empty(),
        "overflow records upset the diagnosis: {problems:?}"
    );
    let writer = WideTiled::spec().open_writer(&path)?;
    let mut out = Wide::empty();
    writer.read_matrix_cell::<Wide>(MatrixKey::new(rows - 1, cols - 1), &mut out)?;
    assert!(out.bytes.iter().all(|b| *b == 6));
    Ok(())
}

/// `put_matrix_cell` is `write_matrix_cell` then `commit_matrix_cell`: two
/// files written each way read back the same cells, statuses included, for a
/// new cell, an update of a committed one and one cleared before.
#[test]
fn put_is_write_then_commit() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let keys = [
        MatrixKey::new(0, 0),
        MatrixKey::new(5, 9),
        MatrixKey::new(31, 63),
    ];
    let mut files = Vec::new();
    for (name, one_step) in [("split", false), ("put", true)] {
        let path = dir.path().join(name);
        let mut writer = spec().create_writer_with_dims(&path, dims(32, 64))?;
        let store = |writer: &mut varlit::VarlitWriter, key, value| {
            if one_step {
                writer.put_matrix_cell(key, &Cell { value })
            } else {
                put(writer, key, value)
            }
        };
        for (i, key) in keys.iter().enumerate() {
            store(&mut writer, *key, i as u64)?;
        }
        writer.sync()?;
        // Updates of committed cells, and a cleared cell written again.
        store(&mut writer, keys[0], 100)?;
        writer.clear_matrix_cell::<Cell>(keys[1])?;
        writer.sync()?;
        store(&mut writer, keys[1], 101)?;
        writer.sync()?;
        drop(writer);
        files.push(path);
    }
    let split = varlit::VarlitReader::open(spec(), &files[0])?;
    let one = varlit::VarlitReader::open(spec(), &files[1])?;
    for key in keys {
        assert_eq!(value(&split, key)?, value(&one, key)?, "{key:?}");
        assert_eq!(
            split.matrix_cell_status::<Cell>(key)?,
            one.matrix_cell_status::<Cell>(key)?,
            "{key:?}"
        );
    }
    assert_eq!(value(&one, keys[0])?, 100);
    assert_eq!(value(&one, keys[1])?, 101);
    Ok(())
}

/// Tiles a session wrote in place and never published (it died before its
/// sync) are not there for the next session, which publishes the same
/// generation number, nor for that session's readers; a write into one
/// starts it anew, and a rebuild from the slots' checksums brings none of
/// its old cells back.
#[test]
fn tiles_a_crashed_session_wrote_in_place_never_appear() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("crashed-fresh");
    let status = |reader: &dyn Fn(MatrixKey) -> varlit::Result<MatrixCellStatus>,
                  key: MatrixKey| reader(key);
    {
        let mut writer = spec().create_writer_with_dims(&path, dims(256, 256))?;
        put(&mut writer, MatrixKey::new(0, 0), 1)?;
        writer.sync()?;
        // Two new tiles, written in place for the next generation: dropped
        // without a sync, as a crash before the commit would leave them.
        put(&mut writer, MatrixKey::new(200, 0), 2)?;
        put(&mut writer, MatrixKey::new(200, 200), 3)?;
        drop(writer);
    }
    {
        let reader = spec().open_reader(&path)?;
        let read = |key| reader.matrix_cell_status::<Cell>(key);
        assert_eq!(value(&reader, MatrixKey::new(0, 0))?, 1);
        for key in [MatrixKey::new(200, 0), MatrixKey::new(200, 200)] {
            assert_eq!(status(&read, key)?, MatrixCellStatus::NotCommitted);
        }
    }
    {
        // The next session publishes the same generation number.
        let mut writer = spec().open_writer(&path)?;
        assert_eq!(
            writer.matrix_cell_status::<Cell>(MatrixKey::new(200, 0))?,
            MatrixCellStatus::NotCommitted
        );
        put(&mut writer, MatrixKey::new(200, 201), 4)?;
        writer.sync()?;
    }
    let check = || -> varlit::Result<()> {
        let reader = spec().open_reader(&path)?;
        let read = |key| reader.matrix_cell_status::<Cell>(key);
        assert_eq!(value(&reader, MatrixKey::new(0, 0))?, 1);
        assert_eq!(value(&reader, MatrixKey::new(200, 201))?, 4);
        for key in [MatrixKey::new(200, 0), MatrixKey::new(200, 200)] {
            assert_eq!(
                status(&read, key)?,
                MatrixCellStatus::NotCommitted,
                "{key:?}"
            );
        }
        assert!(reader.verify_matrix_metadata()?.findings.is_empty());
        Ok(())
    };
    check()?;
    // A rebuild commits every cell whose checksum holds: the crashed
    // session's cells are not among them.
    {
        let mut writer = spec().open_writer(&path)?;
        assert_eq!(writer.rebuild_matrix_commit_from_crc::<Cell>()?, 2);
        writer.sync()?;
    }
    check()
}

/// More crashed sessions than the fresh-tile area can name: the writer that
/// finds the list full clears every tile they left and starts it over, and
/// none of their cells appears, before or after.
#[test]
fn more_crashed_sessions_than_the_area_names_leave_nothing_behind() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("many-crashes");
    {
        let mut writer = spec().create_writer_with_dims(&path, dims(1024, 256))?;
        put(&mut writer, MatrixKey::new(0, 0), 1)?;
        writer.sync()?;
    }
    // Each session publishes a generation, then writes one new tile (a
    // different one each time) in place for the next and dies before its
    // sync: twenty generations to name, more than the area holds.
    let crashed: Vec<MatrixKey> = (0..20)
        .map(|i| MatrixKey::new(64 * (1 + i / 4), 64 * (i % 4)))
        .collect();
    for (i, key) in crashed.iter().enumerate() {
        let mut writer = spec().open_writer(&path)?;
        put(&mut writer, MatrixKey::new(0, 0), 1)?;
        writer.sync()?;
        put(&mut writer, *key, 100 + i as u64)?;
        drop(writer);
        let reader = spec().open_reader(&path)?;
        for earlier in &crashed[..=i] {
            assert_eq!(
                reader.matrix_cell_status::<Cell>(*earlier)?,
                MatrixCellStatus::NotCommitted,
                "after crash {i}: {earlier:?}"
            );
        }
    }
    {
        let mut writer = spec().open_writer(&path)?;
        put(&mut writer, MatrixKey::new(1023, 255), 7)?;
        writer.sync()?;
        assert_eq!(writer.rebuild_matrix_commit_from_crc::<Cell>()?, 2);
        writer.sync()?;
    }
    let reader = spec().open_reader(&path)?;
    assert_eq!(value(&reader, MatrixKey::new(0, 0))?, 1);
    assert_eq!(value(&reader, MatrixKey::new(1023, 255))?, 7);
    for key in &crashed {
        assert_eq!(
            reader.matrix_cell_status::<Cell>(*key)?,
            MatrixCellStatus::NotCommitted,
            "{key:?}"
        );
    }
    Ok(())
}

varlit_format! {
    pub format Shaped {
        magic: b"SHAPED01";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { item: u32, one: u32, group: u32, }
        commit: cell_bitmap { keyspace = [item, one]; categories = [items, starts]; };
        blocks {
            matrix Item(id = 1, dims = [item, one], category = items, tile = [1024, 1]) {
                value: u64,
            }
            matrix Start(id = 2, dims = [group, one], category = starts, tile = [1024, 1]) {
                at: u64,
            }
        }
    }
}

/// Blocks of one format with extents of their own: each block's region is
/// sized by its own dimensions, a key is checked against its own block's
/// extents, and a small block next to a large one takes the space of what
/// it holds.
#[test]
fn blocks_of_one_format_have_extents_of_their_own() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("shaped");
    let (items, groups) = (1_000_000u64, 1_000u64);
    let dims = MatrixDimensions::from_pairs([("item", items), ("one", 1), ("group", groups)]);
    {
        let mut writer = Shaped::spec().create_writer_with_dims(&path, dims)?;
        for i in (0..items).step_by(997) {
            writer.put_matrix_cell(MatrixKey::new(i, 0), &Item { value: i * 3 })?;
        }
        for g in 0..groups {
            writer.put_matrix_cell(MatrixKey::new(g, 0), &Start { at: g * 1000 })?;
        }
        // Each block refuses keys past its own extents.
        assert!(matches!(
            writer.put_matrix_cell(MatrixKey::new(groups, 0), &Start { at: 1 }),
            Err(Error::MatrixKeyOutOfBounds { .. })
        ));
        assert!(matches!(
            writer.put_matrix_cell(MatrixKey::new(0, 1), &Item { value: 1 }),
            Err(Error::MatrixKeyOutOfBounds { .. })
        ));
        writer.put_matrix_cell(MatrixKey::new(items - 1, 0), &Item { value: 7 })?;
        writer.sync()?;
    }
    let reader = Shaped::spec().open_reader(&path)?;
    let mut item = Item { value: 0 };
    reader.read_matrix_cell(MatrixKey::new(997 * 5, 0), &mut item)?;
    assert_eq!(item.value, 997 * 15);
    reader.read_matrix_cell(MatrixKey::new(items - 1, 0), &mut item)?;
    assert_eq!(item.value, 7);
    let mut start = Start { at: 0 };
    reader.read_matrix_cell(MatrixKey::new(groups - 1, 0), &mut start)?;
    assert_eq!(start.at, (groups - 1) * 1000);
    assert!(matches!(
        reader.read_matrix_cell(MatrixKey::new(groups, 0), &mut start),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    // The small block is sized by its thousand rows, not by the million of
    // the large one: the file is the large block's 12 MB of slots and the
    // ring (at most 16 MiB). Sized like the large block, the small one would
    // add 12 MB more.
    let apparent = std::fs::metadata(&path)?.len();
    assert!(apparent < 30 << 20, "{apparent} bytes");
    Ok(())
}

/// A publication larger than half the ring appends an overflow record: a
/// storage record whose header is written first and whose extent is made
/// after it. A writer killed between the two leaves a file whose last record
/// runs past its end. No publication names that record, so a reader shows the
/// publication before, and the next writer cuts the record off and publishes
/// again (#214), also when only part of the header was written (#220).
#[test]
fn an_overflow_append_cut_short_by_a_kill_is_dropped_by_the_next_open() -> varlit::Result<()> {
    const ROWS: u64 = 1024;
    const COLS: u64 = 8;
    let fill = |writer: &mut varlit::VarlitWriter, round: u64| -> varlit::Result<()> {
        for row in 0..ROWS {
            for col in 0..COLS {
                put(writer, MatrixKey::new(row, col), round)?;
            }
        }
        writer.sync().map(drop)
    };
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("base");
    {
        let mut writer = spec().create_writer_with_dims(&base, dims(ROWS, COLS))?;
        fill(&mut writer, 0)?;
    }
    let before = std::fs::read(&base)?;
    let grown = dir.path().join("grown");
    std::fs::write(&grown, &before)?;
    {
        let mut writer = spec().open_writer(&grown)?;
        fill(&mut writer, 1)?;
    }
    let after = std::fs::read(&grown)?;
    const RECORD_HEADER: usize = 32;
    assert!(
        after.len() > before.len() + RECORD_HEADER,
        "the publication appended nothing: {} -> {}",
        before.len(),
        after.len()
    );
    // The file as the kill left it: everything before, and the header of
    // the overflow record, whose extent was never made. The header is one
    // write, and a kill or power loss can keep only its leading part (#220):
    // four bytes name the reserved storage block id, so from there on the
    // record is known to be an unfinished storage append. Fewer name no
    // block, but this format has no block that goes to the log, so its ring
    // says that nothing acknowledged lies there.
    for kept in [1, 3, 4, 6, 8, 16, 31, RECORD_HEADER] {
        let killed = dir.path().join(format!("killed-{kept}"));
        let mut cut = before.clone();
        cut.extend_from_slice(&after[before.len()..before.len() + kept]);
        std::fs::write(&killed, &cut)?;

        let reader = spec().open_reader(&killed)?;
        assert_eq!(value(&reader, MatrixKey::new(0, 0))?, 0);
        assert_eq!(value(&reader, MatrixKey::new(ROWS - 1, COLS - 1))?, 0);
        drop(reader);

        let mut writer = spec().open_writer(&killed)?;
        assert_eq!(value(&writer, MatrixKey::new(0, 0))?, 0);
        assert_eq!(
            std::fs::metadata(&killed)?.len(),
            before.len() as u64,
            "the next writer cut the unfinished record off ({kept} header bytes)"
        );
        fill(&mut writer, 2)?;
        drop(writer);
        let reader = spec().open_reader(&killed)?;
        assert_eq!(value(&reader, MatrixKey::new(0, 0))?, 2);
        assert_eq!(value(&reader, MatrixKey::new(ROWS - 1, COLS - 1))?, 2);
    }
    Ok(())
}
