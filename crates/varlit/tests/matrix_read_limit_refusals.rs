//! The matrix read limits an open holds a file to beyond its extents:
//! `max_matrix_slot_region_len` and `max_matrix_crc_bytes`, on one tile's
//! slots and checksums, and `max_matrix_metadata_bytes`, on the metadata
//! record.
//!
//! Each limit is shown from both sides on a file that opens under the
//! default limits: one below what the file needs refuses the open, with the
//! limit's own name and the two numbers, and leaves the file as it was;
//! exactly what it needs opens it. `matrix_open_limits.rs` covers the limits
//! on the extents.

use std::path::Path;

use varlit::{Error, FormatSpec, MatrixDimensions, MatrixKey, ReadLimits, varlit_format};

// Two blocks with different tiles and slot widths, so a limit is held to the
// block that needs the most and not to the first one.
varlit_format! {
    pub format Tiled {
        magic: b"MTXLIM01";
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
        aux { thumbnail: 300, }
        blocks {
            matrix Spectrum(id = 1, dims = [scan, mz], category = spectra, tile = [4, 8]) {
                value: u64,
            }
            matrix Trace(id = 2, dims = [scan, ch], category = traces, tile = [16, 32]) {
                value: u32,
            }
        }
    }
}

fn spec() -> FormatSpec {
    Tiled::spec()
}

const SPECTRUM_KEY: MatrixKey = MatrixKey::new(3, 5);
const TRACE_KEY: MatrixKey = MatrixKey::new(20, 40);

/// A file with one committed cell in each block; its bytes.
fn created(path: &Path) -> varlit::Result<Vec<u8>> {
    let dims = MatrixDimensions::from_pairs([("scan", 64), ("mz", 32), ("ch", 48)]);
    let mut writer = spec().create_writer_with_dims(path, dims)?;
    writer.write_matrix_cell(SPECTRUM_KEY, &Spectrum { value: 7 })?;
    writer.commit_matrix_cell::<Spectrum>(SPECTRUM_KEY)?;
    writer.write_matrix_cell(TRACE_KEY, &Trace { value: 9 })?;
    writer.commit_matrix_cell::<Trace>(TRACE_KEY)?;
    writer.sync()?;
    drop(writer);
    Ok(std::fs::read(path)?)
}

/// The cells of one tile of each block and the bytes one cell's slot holds,
/// from the format's own descriptors.
fn tiles() -> Vec<(u64, u64)> {
    spec()
        .matrix_blocks()
        .iter()
        .map(|block| {
            let [rows, cols] = block.effective_tile();
            (rows * cols, block.slot_stride)
        })
        .collect()
}

/// The length of the matrix metadata record's payload, from the record
/// header in front of it.
fn metadata_len(bytes: &[u8]) -> u64 {
    let payload = bytes
        .windows(4)
        .position(|window| window == b"VMTA")
        .expect("a matrix metadata record");
    let len_at = payload - 32 + 16;
    u64::from_le_bytes(bytes[len_at..len_at + 8].try_into().expect("eight bytes"))
}

fn refusal<T>(result: varlit::Result<T>) -> (&'static str, u64, u64) {
    match result {
        Err(Error::LimitExceeded {
            resource,
            actual,
            limit,
        }) => (resource, actual, limit),
        Err(other) => panic!("expected a limit refusal, got {other:?}"),
        Ok(_) => panic!("expected a limit refusal, the call succeeded"),
    }
}

/// Opens `path` every way under `limits` set by `with`: one below `needs`
/// is refused as `resource` and changes nothing, `needs` itself opens the
/// file and reads both cells back.
fn held_to(
    path: &Path,
    pristine: &[u8],
    resource: &'static str,
    needs: u64,
    with: fn(ReadLimits, u64) -> ReadLimits,
) -> varlit::Result<()> {
    let below = with(ReadLimits::missing(), needs - 1);
    let expected = (resource, needs, needs - 1);
    assert_eq!(
        refusal(spec().open_reader_with_limits(path, below)),
        expected
    );
    assert_eq!(
        refusal(spec().open_writer_with_limits(path, below)),
        expected
    );
    assert_eq!(
        std::fs::read(path)?,
        pristine,
        "a refused open changed the file"
    );

    let exact = with(ReadLimits::missing(), needs);
    let reader = spec().open_reader_with_limits(path, exact)?;
    let mut spectrum = Spectrum { value: 0 };
    reader.read_matrix_cell::<Spectrum>(SPECTRUM_KEY, &mut spectrum)?;
    assert_eq!(spectrum.value, 7);
    let mut trace = Trace { value: 0 };
    reader.read_matrix_cell::<Trace>(TRACE_KEY, &mut trace)?;
    assert_eq!(trace.value, 9);
    drop(reader);
    drop(spec().open_writer_with_limits(path, exact)?);
    Ok(())
}

#[test]
fn a_tile_of_slots_longer_than_the_slot_region_limit_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("slots");
    let pristine = created(&path)?;
    // One tile's slots: its cells times the slot width. The second block's
    // tile is the longer one.
    let needs = tiles()
        .into_iter()
        .map(|(cells, stride)| cells * stride)
        .max()
        .expect("two blocks");
    assert_eq!(needs, 16 * 32 * 4);
    held_to(
        &path,
        &pristine,
        "matrix slot region length",
        needs,
        ReadLimits::with_max_matrix_slot_region_len,
    )
}

#[test]
fn a_tile_of_checksums_longer_than_the_crc_limit_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("crc");
    let pristine = created(&path)?;
    // Four bytes of CRC-32 for each cell of a tile.
    let needs = tiles()
        .into_iter()
        .map(|(cells, _)| cells * 4)
        .max()
        .expect("two blocks");
    assert_eq!(needs, 16 * 32 * 4);
    held_to(
        &path,
        &pristine,
        "matrix checksum bytes",
        needs,
        ReadLimits::with_max_matrix_crc_bytes,
    )
}

#[test]
fn a_metadata_record_longer_than_the_metadata_limit_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("metadata");
    let pristine = created(&path)?;
    let needs = metadata_len(&pristine);
    assert!(needs > 300, "the record holds the aux region and more");
    held_to(
        &path,
        &pristine,
        "matrix metadata bytes",
        needs,
        ReadLimits::with_max_matrix_metadata_bytes,
    )
}

/// A limit between what the two blocks need refuses the file for the
/// block that needs more, and names what that block needs.
#[test]
fn a_limit_the_smaller_block_fits_is_still_held_to_the_larger_one() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("between");
    created(&path)?;
    let tiles = tiles();
    assert_eq!(tiles, [(4 * 8, 8), (16 * 32, 4)]);

    let slots = ReadLimits::missing().with_max_matrix_slot_region_len(4 * 8 * 8);
    assert_eq!(
        refusal(spec().open_reader_with_limits(&path, slots)),
        ("matrix slot region length", 16 * 32 * 4, 4 * 8 * 8)
    );
    let crc = ReadLimits::missing().with_max_matrix_crc_bytes(4 * 8 * 4);
    assert_eq!(
        refusal(spec().open_reader_with_limits(&path, crc)),
        ("matrix checksum bytes", 16 * 32 * 4, 4 * 8 * 4)
    );
    Ok(())
}

/// Create is held to the same limits as an open, on the shape it is about
/// to lay out. What a create that stopped leaves at the path is covered by
/// `unfinished_create.rs`; here the same path is created again under limits
/// that fit.
#[test]
fn create_is_refused_under_the_limits_an_open_would_refuse() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let reference = dir.path().join("reference");
    let metadata = metadata_len(&created(&reference)?);
    let dims = || MatrixDimensions::from_pairs([("scan", 64), ("mz", 32), ("ch", 48)]);
    let exact = ReadLimits::missing()
        .with_max_matrix_slot_region_len(16 * 32 * 4)
        .with_max_matrix_crc_bytes(16 * 32 * 4)
        .with_max_matrix_metadata_bytes(metadata);
    let cases: [(&'static str, u64, ReadLimits); 3] = [
        (
            "matrix slot region length",
            16 * 32 * 4,
            ReadLimits::missing().with_max_matrix_slot_region_len(16 * 32 * 4 - 1),
        ),
        (
            "matrix checksum bytes",
            16 * 32 * 4,
            ReadLimits::missing().with_max_matrix_crc_bytes(16 * 32 * 4 - 1),
        ),
        (
            "matrix metadata bytes",
            metadata,
            ReadLimits::missing().with_max_matrix_metadata_bytes(metadata - 1),
        ),
    ];
    for (resource, needs, limits) in cases {
        let path = dir.path().join(resource.replace(' ', "-"));
        assert_eq!(
            refusal(spec().create_writer_with_dims_and_limits(&path, dims(), limits)),
            (resource, needs, needs - 1)
        );
        let mut writer = spec().create_writer_with_dims_and_limits(&path, dims(), exact)?;
        writer.sync()?;
        drop(writer);
        drop(spec().open_reader_with_limits(&path, exact)?);
    }
    Ok(())
}
