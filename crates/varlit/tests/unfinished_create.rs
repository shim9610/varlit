//! A create that stops after the file header (it failed, or the process
//! died) leaves a file with no data. Opening it is refused at once, by every
//! open, instead of opening and failing at the first keyed or matrix call.

use varlit::{FormatSpec, MatrixDimensions, VarlitFile, varlit_format};

varlit_format! {
    pub format Keyed {
        magic: b"UNFINKY1";
        version: 1;
        integrity: crc32;
        keyed_storage: in_place;
        blocks {
            variable Entry(id = 1, key = [key]) { key: u64, value: Vec<u8>, }
        }
    }
}

varlit_format! {
    pub format Grid {
        magic: b"UNFINMX1";
        version: 1;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) { v: u64, }
        }
    }
}

/// Every open there is, with `spec`, of `path`.
fn every_open(spec: FormatSpec, path: &std::path::Path) -> Vec<(&'static str, varlit::Result<()>)> {
    vec![
        ("open", VarlitFile::open(spec, path).map(drop)),
        ("open_scan", VarlitFile::open_scan(spec, path).map(drop)),
        ("open_lazy", VarlitFile::open_lazy(spec, path).map(drop)),
        (
            "open_lazy_or_scan",
            VarlitFile::open_lazy_or_scan(spec, path).map(drop),
        ),
        (
            "open_recover",
            VarlitFile::open_recover(spec, path).map(drop),
        ),
        (
            "open_readonly",
            VarlitFile::open_readonly(spec, path).map(drop),
        ),
        (
            "open_readonly_scan",
            VarlitFile::open_readonly_scan(spec, path).map(drop),
        ),
        (
            "open_readonly_lazy",
            VarlitFile::open_readonly_lazy(spec, path).map(drop),
        ),
        (
            "open_readonly_lazy_or_scan",
            VarlitFile::open_readonly_lazy_or_scan(spec, path).map(drop),
        ),
        (
            "open_readonly_without_directory",
            VarlitFile::open_readonly_without_directory(spec, path, &mut Vec::new()).map(drop),
        ),
        ("open_reader", spec.open_reader(path).map(drop)),
        ("open_writer", spec.open_writer(path).map(drop)),
    ]
}

fn assert_refused(spec: FormatSpec, path: &std::path::Path, what: &str) {
    for (open, result) in every_open(spec, path) {
        assert!(result.is_err(), "{what}: {open} opened an unfinished file");
    }
}

/// A whole file opens with every open but the lazy-only ones, which need an
/// open digest this file never wrote (they refuse it whole or not).
fn assert_opens(spec: FormatSpec, path: &std::path::Path) {
    for (open, result) in every_open(spec, path) {
        if open == "open_lazy" || open == "open_readonly_lazy" {
            continue;
        }
        result.unwrap_or_else(|error| panic!("{open} refused a whole file: {error}"));
    }
}

// Keyed storage checks its pages with CRCs, which need the integrity feature.
#[cfg(feature = "integrity")]
#[test]
fn a_keyed_file_whose_create_stopped_is_refused_by_every_open() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("keyed");
    // A ring past the bound fails the create after the file header.
    let failing = Keyed::spec().with_ring_bytes(FormatSpec::MAX_RING_BYTES + 8);
    assert!(failing.create_writer(&path).is_err());
    assert!(path.exists(), "the create left no file to check");
    assert_refused(Keyed::spec(), &path, "keyed");
    // Created again (and synced, as the lazy opens need), it opens.
    let mut writer = Keyed::spec().create_writer(&path)?;
    writer.sync()?;
    drop(writer);
    assert_opens(Keyed::spec(), &path);
    Ok(())
}

#[test]
fn a_matrix_file_whose_create_stopped_is_refused_by_every_open() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grid");
    let dims = || MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let failing = Grid::spec().with_ring_bytes(FormatSpec::MAX_RING_BYTES + 8);
    assert!(failing.create_writer_with_dims(&path, dims()).is_err());
    assert!(path.exists(), "the create left no file to check");
    assert_refused(Grid::spec(), &path, "matrix");
    let mut writer = Grid::spec().create_writer_with_dims(&path, dims())?;
    writer.sync()?;
    drop(writer);
    assert_opens(Grid::spec(), &path);
    Ok(())
}
