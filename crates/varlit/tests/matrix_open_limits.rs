//! What an open checks of a matrix's stored shape: the `max_matrix_*`
//! limits, on the extents the file stores, and that the metadata record is
//! as long as the layout those extents give.
//!
//! The crafted files here are built by this build and then edited: the
//! stored extents are changed and the fixed part's CRC32 is put right, so
//! only the checks under test can refuse them.

use varlit::{Error, FormatSpec, MatrixDimensions, MatrixKey, ReadLimits, varlit_format};

varlit_format! {
    pub format Shaped {
        magic: b"SHAPED01";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { scan: u32, ch: u32, }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [data];
            singles = [done];
            per_channel = [threshold];
        };
        aux { thumbnail: 300, }
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = data, tile = [4, 8]) {
                value: u64,
            }
        }
    }
}

varlit_format! {
    pub format ThreeDims {
        magic: b"SHAPED03";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { scan: u32, mz: u32, ch: u32, }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [spectra, traces];
            per_channel = [threshold];
        };
        aux { thumbnail: 64, }
        blocks {
            matrix Spectrum(id = 1, dims = [scan, mz], category = spectra, tile = [4, 8]) {
                value: u64,
            }
            matrix Trace(id = 2, dims = [scan, ch], category = traces, tile = [4, 8]) {
                value: u32,
            }
        }
    }
}

fn spec() -> FormatSpec {
    Shaped::spec()
}

fn dims(scan: u64, ch: u64) -> MatrixDimensions {
    MatrixDimensions::from_pairs([("scan", scan), ("ch", ch)])
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

/// The fixed part of a matrix metadata record, the fresh-tile area after it
/// and one block's region entry of a matrix that does not grow.
const META_FIXED: usize = 80;
const FRESH_AREA: usize = 24 + 16 * 16 + 8;
const REGION_ENTRY: usize = 40;

/// Where the matrix metadata record's payload starts.
fn meta_at(bytes: &[u8]) -> usize {
    bytes
        .windows(4)
        .position(|window| window == b"VMTA")
        .expect("a matrix metadata record")
}

fn put_word(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// Stores `pair` as the matrix's extents and reseals the fixed part.
fn store_pair(bytes: &mut [u8], pair: [u64; 2]) {
    let meta = meta_at(bytes);
    put_word(bytes, meta + 16, pair[0]);
    put_word(bytes, meta + 24, pair[1]);
    let crc = crc32(&bytes[meta..meta + 64]);
    bytes[meta + 64..meta + 68].copy_from_slice(&crc.to_le_bytes());
}

/// Stores `extent` in `block`'s region entry, which no checksum covers.
fn store_extent(bytes: &mut [u8], block: usize, extent: [u64; 2]) {
    let entry = meta_at(bytes) + META_FIXED + FRESH_AREA + block * REGION_ENTRY;
    put_word(bytes, entry + 16, extent[0]);
    put_word(bytes, entry + 24, extent[1]);
}

fn created(path: &std::path::Path, scan: u64, ch: u64) -> varlit::Result<()> {
    let mut writer = spec().create_writer_with_dims(path, dims(scan, ch))?;
    writer.write_matrix_cell(MatrixKey::new(1, 1), &Cell { value: 7 })?;
    writer.commit_matrix_cell::<Cell>(MatrixKey::new(1, 1))?;
    writer.sync().map(|_| ())
}

fn limit_of<T>(result: varlit::Result<T>) -> &'static str {
    match result {
        Err(Error::LimitExceeded { resource, .. }) => resource,
        Err(other) => panic!("expected a limit refusal, got {other}"),
        Ok(_) => panic!("expected a limit refusal, the call succeeded"),
    }
}

fn is_invalid_layout<T>(result: varlit::Result<T>) -> bool {
    matches!(result, Err(Error::InvalidMatrixLayout))
}

/// A reader or writer that declares tighter matrix limits than the file
/// was created under is refused: the limits are checked on the stored
/// extents, as create checks them on the requested ones.
#[test]
fn reopen_checks_the_stored_extents_against_the_matrix_limits() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("limits");
    created(&path, 64, 48)?;
    let dimension = ReadLimits::missing().with_max_matrix_dimension(32);
    assert_eq!(
        limit_of(spec().open_reader_with_limits(&path, dimension)),
        "matrix dimension"
    );
    assert_eq!(
        limit_of(spec().open_writer_with_limits(&path, dimension)),
        "matrix dimension"
    );
    let cells = ReadLimits::missing().with_max_matrix_cells(64 * 48 - 1);
    assert_eq!(
        limit_of(spec().open_reader_with_limits(&path, cells)),
        "matrix cells"
    );
    assert_eq!(
        limit_of(spec().open_writer_with_limits(&path, cells)),
        "matrix cells"
    );
    // The limits create accepted still open the file.
    let exact = ReadLimits::missing()
        .with_max_matrix_dimension(64)
        .with_max_matrix_cells(64 * 48);
    let reader = spec().open_reader_with_limits(&path, exact)?;
    let mut cell = Cell { value: 0 };
    reader.read_matrix_cell::<Cell>(MatrixKey::new(1, 1), &mut cell)?;
    assert_eq!(cell.value, 7);
    drop(reader);
    spec().open_writer_with_limits(&path, exact)?;
    Ok(())
}

/// Extents edited in the file are held to the same limits, and the stored
/// pair has to be the first block's extents, as create writes them.
#[test]
fn edited_extents_are_refused_at_open() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("edited");
    created(&path, 64, 48)?;
    let pristine = std::fs::read(&path)?;
    let limits = ReadLimits::missing()
        .with_max_matrix_dimension(4096)
        .with_max_matrix_cells(1 << 20);

    // Extents past the dimension limit, pair and entry alike.
    let mut bytes = pristine.clone();
    store_pair(&mut bytes, [64, 1 << 40]);
    store_extent(&mut bytes, 0, [64, 1 << 40]);
    std::fs::write(&path, &bytes)?;
    assert_eq!(
        limit_of(spec().open_reader_with_limits(&path, limits)),
        "matrix dimension"
    );
    assert_eq!(
        limit_of(spec().open_writer_with_limits(&path, limits)),
        "matrix dimension"
    );

    // Each extent within the dimension limit, their product past the cell
    // limit.
    let mut bytes = pristine.clone();
    store_pair(&mut bytes, [4096, 4096]);
    store_extent(&mut bytes, 0, [4096, 4096]);
    std::fs::write(&path, &bytes)?;
    assert_eq!(
        limit_of(spec().open_reader_with_limits(&path, limits)),
        "matrix cells"
    );

    // A product that is no `u64` is a damaged layout under any limits.
    let mut bytes = pristine.clone();
    store_pair(&mut bytes, [1 << 40, 1 << 40]);
    store_extent(&mut bytes, 0, [1 << 40, 1 << 40]);
    std::fs::write(&path, &bytes)?;
    assert!(spec().open_reader(&path).is_err());

    // The pair and the first block's entry disagree.
    let mut bytes = pristine.clone();
    store_extent(&mut bytes, 0, [64, 40]);
    std::fs::write(&path, &bytes)?;
    assert!(is_invalid_layout(spec().open_reader(&path)));
    assert!(is_invalid_layout(spec().open_writer(&path)));

    std::fs::write(&path, &pristine)?;
    spec().open_reader_with_limits(&path, limits)?;
    Ok(())
}

/// A matrix that grew past its extent at create still opens under the
/// limits it was created with: the stored extents are those of create, and
/// rows added by growth are not counted against them.
#[test]
fn a_grown_matrix_reopens_under_the_limits_of_its_create() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grown");
    let limits = ReadLimits::missing()
        .with_max_matrix_dimension(16)
        .with_max_matrix_cells(8 * 16);
    let growing = spec().with_growing_matrix_dimension("scan", 8);
    {
        let mut writer = growing.create_writer_with_dims_and_limits(&path, dims(8, 16), limits)?;
        for scan in 0..400 {
            let key = MatrixKey::new(scan, scan % 16);
            writer.write_matrix_cell(key, &Cell { value: scan })?;
            writer.commit_matrix_cell::<Cell>(key)?;
        }
        writer.sync()?;
    }
    let reader = growing.open_reader_with_limits(&path, limits)?;
    let mut cell = Cell { value: 0 };
    reader.read_matrix_cell::<Cell>(MatrixKey::new(399, 399 % 16), &mut cell)?;
    assert_eq!(cell.value, 399);
    drop(reader);
    let mut writer = growing.open_writer_with_limits(&path, limits)?;
    let key = MatrixKey::new(1000, 3);
    writer.write_matrix_cell(key, &Cell { value: 1000 })?;
    writer.commit_matrix_cell::<Cell>(key)?;
    writer.sync().map(|_| ())
}

/// Stored extents that give a longer metadata layout than the metadata
/// record holds are refused: the per-channel flags and everything after
/// them are placed by the channel extent, and a write to them would land
/// past the record.
#[test]
fn extents_that_outgrow_the_metadata_record_are_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("outgrown");
    created(&path, 64, 48)?;
    let pristine = std::fs::read(&path)?;

    // 48 channels take one 256-byte page of flags; 5000 take three, which
    // moves the aux region two pages on, past the end of the record.
    let mut bytes = pristine.clone();
    store_pair(&mut bytes, [64, 5000]);
    store_extent(&mut bytes, 0, [64, 5000]);
    std::fs::write(&path, &bytes)?;
    assert!(is_invalid_layout(spec().open_reader(&path)));
    assert!(is_invalid_layout(spec().open_writer(&path)));

    // Fewer channels than the record was laid out for is as wrong: the aux
    // region would be read from where the flags are.
    let wide = dir.path().join("wide");
    created(&wide, 64, 5000)?;
    let mut bytes = std::fs::read(&wide)?;
    store_pair(&mut bytes, [64, 48]);
    store_extent(&mut bytes, 0, [64, 48]);
    std::fs::write(&wide, &bytes)?;
    assert!(is_invalid_layout(spec().open_reader(&wide)));
    assert!(is_invalid_layout(spec().open_writer(&wide)));

    std::fs::write(&path, &pristine)?;
    let mut writer = spec().open_writer(&path)?;
    writer.write_matrix_aux("thumbnail", 296, &[1, 2, 3, 4])?;
    writer.sync().map(|_| ())
}

/// The channel extent of a format whose first block does not span the
/// channel dimension is found again at open: flags and aux bytes written by
/// the creating handle are read back from the same place by a later one.
#[test]
fn a_channel_dimension_outside_the_first_block_keeps_its_layout() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("three");
    let spec = ThreeDims::spec();
    let dims = MatrixDimensions::from_pairs([("scan", 8), ("mz", 16), ("ch", 5000)]);
    {
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        writer.write_matrix_aux("thumbnail", 0, b"written at create")?;
        writer.set_matrix_channel_committed("threshold", 4999, true)?;
        writer.sync()?;
    }
    let reader = spec.open_reader(&path)?;
    let mut aux = Vec::new();
    reader.read_matrix_aux_into("thumbnail", 0, 17, &mut aux)?;
    assert_eq!(aux, b"written at create");
    assert!(reader.is_matrix_channel_committed("threshold", 4999)?);
    drop(reader);
    let mut writer = spec.open_writer(&path)?;
    assert!(writer.is_matrix_channel_committed("threshold", 4999)?);
    writer.write_matrix_aux("thumbnail", 60, &[9, 9, 9, 9])?;
    writer.sync().map(|_| ())
}
