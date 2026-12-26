//! `put_matrix_region` stores what the same cells put one by one store, is
//! checked whole before anything is staged, and leaves each cell old or new
//! when it fails part way.

use varlit::{
    Error, FormatSpec, MatrixDimensions, MatrixKey, MatrixRegion, VarlitMatrixBlock, varlit_format,
};

varlit_format! {
    pub format Square {
        magic: b"MREGSQ01"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix Big(id = 1, dims = [row, col], category = data) { value: u64, } }
    }
}
varlit_format! {
    pub format Small {
        magic: b"MREGSM01"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix Little(id = 1, dims = [row, col], category = data, tile = [4, 8]) { value: u64, } }
    }
}
varlit_format! {
    pub format Tall {
        magic: b"MREGTA01"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix Narrow(id = 1, dims = [row, col], category = data, tile = [8, 1]) { value: u64, } }
    }
}
varlit_format! {
    pub format Wide {
        magic: b"MREGWI01"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix Flat(id = 1, dims = [row, col], category = data, tile = [1, 16]) { value: u64, } }
    }
}
varlit_format! {
    pub format Odd {
        magic: b"MREGOD01"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix Uneven(id = 1, dims = [row, col], category = data, tile = [3, 5]) { value: u64, } }
    }
}

/// A cell type of one of the formats above: a `u64` value.
trait Cell: VarlitMatrixBlock + Sized {
    fn of(value: u64) -> Self;
    fn value(&self) -> u64;
}
macro_rules! cell {
    ($($ty:ident),*) => {$(
        impl Cell for $ty {
            fn of(value: u64) -> Self {
                Self { value }
            }
            fn value(&self) -> u64 {
                self.value
            }
        }
    )*};
}
cell!(Big, Little, Narrow, Flat, Uneven);

fn shaped(spec: FormatSpec, growing: bool) -> FormatSpec {
    if growing {
        spec.with_growing_matrix_dimension("row", 7)
    } else {
        spec
    }
}

fn create(
    spec: FormatSpec,
    path: &std::path::Path,
    rows: u64,
    cols: u64,
) -> varlit::Result<varlit::VarlitWriter> {
    spec.create_writer_with_dims(
        path,
        MatrixDimensions::from_pairs([("row", rows), ("col", cols)]),
    )
}

/// Every cell of the two files reads the same, committed or not.
fn same_cells<T: Cell>(
    spec: FormatSpec,
    a: &std::path::Path,
    b: &std::path::Path,
    rows: u64,
    cols: u64,
) -> varlit::Result<()> {
    let a = spec.open_reader(a)?;
    let b = spec.open_reader(b)?;
    for row in 0..rows {
        for col in 0..cols {
            let key = MatrixKey::new(row, col);
            let (mut x, mut y) = (T::of(0), T::of(0));
            let rx = a.read_matrix_cell(key, &mut x).map(|()| x.value());
            let ry = b.read_matrix_cell(key, &mut y).map(|()| y.value());
            assert_eq!(rx.ok(), ry.ok(), "cell {row}, {col}");
        }
    }
    Ok(())
}

/// The values of `region`, row-major, tagged with `round`.
fn values_of<T: Cell>(region: MatrixRegion, round: u64) -> Vec<T> {
    let mut values = Vec::new();
    for row in region.row_start..region.row_end {
        for col in region.col_start..region.col_end {
            values.push(T::of((round << 40) | (row << 20) | col));
        }
    }
    values
}

/// The rows a matrix is created with (fewer than `rows` when it grows), and
/// the rows and columns its regions cover.
#[derive(Clone, Copy)]
struct Shape {
    created: u64,
    rows: u64,
    cols: u64,
}

const fn fixed(rows: u64, cols: u64) -> Shape {
    Shape {
        created: rows,
        rows,
        cols,
    }
}

/// Puts each region of `regions` (synced after each) with
/// `put_matrix_region` into one file and cell by cell into another, and
/// checks that the two files hold the same cells.
fn region_matches_cells<T: Cell>(
    spec: FormatSpec,
    shape: Shape,
    regions: &[MatrixRegion],
) -> varlit::Result<()> {
    let Shape {
        created,
        rows,
        cols,
    } = shape;
    let dir = tempfile::tempdir()?;
    let (one, many) = (dir.path().join("one"), dir.path().join("many"));
    let mut by_one = create(spec, &one, created, cols)?;
    let mut by_region = create(spec, &many, created, cols)?;
    for (round, region) in regions.iter().enumerate() {
        let values = values_of::<T>(*region, round as u64);
        let mut at = 0;
        for row in region.row_start..region.row_end {
            for col in region.col_start..region.col_end {
                by_one.put_matrix_cell(MatrixKey::new(row, col), &values[at])?;
                at += 1;
            }
        }
        by_region.put_matrix_region(*region, &values)?;
        by_one.sync()?;
        by_region.sync()?;
    }
    drop(by_one);
    drop(by_region);
    same_cells::<T>(spec, &many, &one, rows, cols)
}

/// The region `pick` names inside a `rows` x `cols` matrix: any start, any
/// non-empty extent that stays inside.
fn region_in(rows: u64, cols: u64, pick: [u64; 4]) -> MatrixRegion {
    let row_start = pick[0] % rows;
    let col_start = pick[1] % cols;
    let row_end = row_start + 1 + pick[2] % (rows - row_start);
    let col_end = col_start + 1 + pick[3] % (cols - col_start);
    MatrixRegion::new(row_start..row_end, col_start..col_end)
}

fn check_shape(
    format: usize,
    growing: bool,
    rows: u64,
    cols: u64,
    picks: &[[u64; 4]],
) -> varlit::Result<()> {
    let regions: Vec<MatrixRegion> = picks
        .iter()
        .map(|pick| region_in(rows, cols, *pick))
        .collect();
    // A growing matrix is created with 7 rows and grows as cells land.
    let shape = Shape {
        created: if growing { 7 } else { rows },
        rows,
        cols,
    };
    let run = |spec: FormatSpec| shaped(spec, growing);
    match format {
        0 => region_matches_cells::<Big>(run(Square::spec()), shape, &regions),
        1 => region_matches_cells::<Little>(run(Small::spec()), shape, &regions),
        2 => region_matches_cells::<Narrow>(run(Tall::spec()), shape, &regions),
        3 => region_matches_cells::<Flat>(run(Wide::spec()), shape, &regions),
        _ => region_matches_cells::<Uneven>(run(Odd::spec()), shape, &regions),
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// A region write stores what the same cells put one by one store, for
    /// tiles of several shapes (wide, tall, one row, one column, not a power
    /// of two), regions anywhere (edges, single rows and columns, the whole
    /// matrix) spanning one tile or many, onto new and published tiles.
    #[test]
    fn region_writes_store_what_single_puts_store(
        format in 0usize..5,
        growing in proptest::bool::ANY,
        rows in 1u64..40,
        cols in 1u64..40,
        picks in proptest::collection::vec(proptest::array::uniform4(proptest::num::u64::ANY), 1..5),
    ) {
        check_shape(format, growing, rows, cols, &picks).unwrap();
    }
}

/// The edges: the whole matrix, a single cell in each corner, the last
/// row, the last column, a single row and a single column crossing every
/// tile.
#[test]
fn edge_regions_store_what_single_puts_store() -> varlit::Result<()> {
    let (rows, cols) = (37, 29);
    let regions = [
        MatrixRegion::new(0..rows, 0..cols),
        MatrixRegion::new(0..1, 0..1),
        MatrixRegion::new(rows - 1..rows, cols - 1..cols),
        MatrixRegion::new(0..1, cols - 1..cols),
        MatrixRegion::new(rows - 1..rows, 0..1),
        MatrixRegion::row(rows - 1, 0..cols),
        MatrixRegion::column(cols - 1, 0..rows),
        MatrixRegion::row(17, 3..cols),
        MatrixRegion::column(11, 2..rows),
        MatrixRegion::new(5..30, 7..22),
    ];
    region_matches_cells::<Big>(Square::spec(), fixed(rows, cols), &regions)?;
    region_matches_cells::<Little>(Small::spec(), fixed(rows, cols), &regions)?;
    region_matches_cells::<Narrow>(Tall::spec(), fixed(rows, cols), &regions)?;
    region_matches_cells::<Flat>(Wide::spec(), fixed(rows, cols), &regions)?;
    region_matches_cells::<Uneven>(Odd::spec(), fixed(rows, cols), &regions)
}

/// A region many times larger than the write-ahead ring is stored whole,
/// on new tiles and then onto tiles already published (so every slot is
/// staged through the ring): the ring checkpoints as it fills and nothing
/// is refused.
#[test]
fn a_region_larger_than_the_ring_is_stored() -> varlit::Result<()> {
    let spec = Small::spec()
        .with_ring_bytes(FormatSpec::MIN_RING_BYTES)
        .with_ring_growth_percent(0);
    let (rows, cols) = (300, 200);
    let whole = MatrixRegion::new(0..rows, 0..cols);
    let inner = MatrixRegion::new(1..rows - 1, 3..cols - 5);
    assert!(inner.cells().unwrap() * 12 > 8 * FormatSpec::MIN_RING_BYTES);
    region_matches_cells::<Little>(spec, fixed(rows, cols), &[whole, inner])
}

/// A region that leaves the matrix, a value count that is not the
/// region's, and an empty region with values are refused, and none of
/// them stages a cell.
#[test]
fn a_bad_region_stores_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = create(Small::spec(), &dir.path().join("bad"), 30, 20)?;
    let inside = MatrixRegion::new(2..12, 3..9);
    let values = values_of::<Little>(inside, 1);
    assert!(matches!(
        w.put_matrix_region(MatrixRegion::new(25..31, 3..9), &values[..36]),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    assert!(matches!(
        w.put_matrix_region(MatrixRegion::new(2..12, 15..21), &values),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    assert!(matches!(
        w.put_matrix_region(inside, &values[..59]),
        Err(Error::MatrixSizeMismatch {
            expected: 60,
            actual: 59
        })
    ));
    assert!(matches!(
        w.put_matrix_region(MatrixRegion::new(3..3, 0..4), &values[..1]),
        Err(Error::MatrixSizeMismatch { .. })
    ));
    assert!(matches!(
        w.put_matrix_region(MatrixRegion::new(0..u64::MAX, 0..u64::MAX), &values),
        Err(Error::MatrixSizeMismatch { .. })
    ));
    w.put_matrix_region::<Little>(MatrixRegion::new(3..3, 0..4), &[])?;
    let mut one = Little { value: 0 };
    for row in 0..30 {
        for col in 0..20 {
            assert!(
                w.read_matrix_cell(MatrixKey::new(row, col), &mut one)
                    .is_err(),
                "cell {row}, {col}"
            );
        }
    }
    w.put_matrix_region(inside, &values)?;
    w.read_matrix_cell(MatrixKey::new(11, 8), &mut one)?;
    assert_eq!(one.value, values[59].value);
    Ok(())
}

/// An I/O failure part way through a region, at any of its writes, leaves
/// a file that opens and in which every cell holds its old value or its new
/// one.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_region_that_fails_part_way_leaves_old_or_new_values() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let template = dir.path().join("template");
    let spec = Small::spec();
    let (rows, cols) = (120u64, 100u64);
    let whole = MatrixRegion::new(0..rows, 0..cols);
    let old = |row: u64, col: u64| row * cols + col;
    {
        let mut w = create(spec, &template, rows, cols)?;
        let values: Vec<Little> = (0..rows * cols).map(|value| Little { value }).collect();
        w.put_matrix_region(whole, &values)?;
        w.sync()?;
    }
    let bytes = std::fs::read(&template)?;
    let region = MatrixRegion::new(5..113, 3..97);
    let values: Vec<Little> = (region.row_start..region.row_end)
        .flat_map(|row| {
            (region.col_start..region.col_end).map(move |col| Little {
                value: old(row, col) + 1_000_000,
            })
        })
        .collect();
    let (mut failures, mut after) = (0, 0);
    let mut read = vec![Little { value: 0 }; (rows * cols) as usize];
    loop {
        let path = dir.path().join(format!("fail-{after}"));
        std::fs::write(&path, &bytes)?;
        let stored = {
            let mut w = spec.open_writer(&path)?;
            varlit::VarlitFile::inject_in_place_write_failure(Some(after));
            let result = w.put_matrix_region(region, &values).and_then(|()| w.sync());
            varlit::VarlitFile::inject_in_place_write_failure(None);
            result.is_ok()
        };
        let r = spec.open_reader(&path)?;
        // Every cell was committed by the template, so one region read
        // returns them all, row-major.
        let page = r.read_matrix_region_into(whole, &mut read)?;
        assert_eq!((page.filled, page.next.is_none()), (read.len(), true));
        let mut new = 0u64;
        for row in 0..rows {
            for col in 0..cols {
                let one = &read[(row * cols + col) as usize];
                let was = old(row, col);
                if region.contains(MatrixKey::new(row, col)) {
                    assert!(
                        one.value == was || one.value == was + 1_000_000,
                        "after {after} writes, cell {row}, {col}: {}",
                        one.value
                    );
                    new += u64::from(one.value != was);
                } else {
                    assert_eq!(one.value, was, "after {after} writes, cell {row}, {col}");
                }
            }
        }
        drop(r);
        std::fs::remove_file(&path)?;
        if stored {
            assert_eq!(new, region.cells().unwrap());
            break;
        }
        failures += 1;
        after += 1 + after / 8;
        assert!(after < 1_000_000, "the region never completed");
    }
    assert!(failures > 10, "{failures} failed");
    Ok(())
}
