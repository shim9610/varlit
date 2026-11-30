//! A format declares its write-ahead ring with `ring_bytes`: new files get a
//! ring of that size, for keyed storage alone and for a matrix (whose ring
//! keyed storage shares).

use varlit::{MatrixDimensions, varlit_format};

varlit_format! {
    pub format SmallKeyed {
        magic: b"RINGKEY1";
        version: 1;
        keyed_storage: in_place;
        blocks {
            variable Entry(id = 1, key = [key]) { key: u64, value: Vec<u8>, }
        }
    }
}

varlit_format! {
    pub format BigKeyed {
        magic: b"RINGKEY1";
        version: 1;
        keyed_storage: in_place;
        ring_bytes: 33_554_432;
        blocks {
            variable BigEntry(id = 1, key = [key]) { key: u64, value: Vec<u8>, }
        }
    }
}

varlit_format! {
    pub format BigMatrix {
        magic: b"RINGMTX1";
        version: 1;
        ring_bytes: 33_554_432;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) { v: u64, }
        }
    }
}

fn len(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

#[test]
fn a_declared_ring_sizes_new_files() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let small = dir.path().join("small");
    let big = dir.path().join("big");
    drop(SmallKeyed::spec().create_writer(&small)?);
    drop(BigKeyed::spec().create_writer(&big)?);
    // The default keyed ring is 2 MiB; the declared one 32 MiB.
    let grown = len(&big) - len(&small);
    assert!(
        (29 << 20..=31 << 20).contains(&grown),
        "the declared ring added {grown} bytes"
    );
    assert_eq!(
        BigKeyed::spec()
            .keyed_storage
            .and_then(|keyed| keyed.ring_bytes),
        Some(32 << 20)
    );
    assert_eq!(BigMatrix::spec().matrix_ring_bytes(), Some(32 << 20));
    let matrix = dir.path().join("matrix");
    let dims = MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    drop(BigMatrix::spec().create_writer_with_dims(&matrix, dims)?);
    assert!(len(&matrix) >= 32 << 20, "{} bytes", len(&matrix));
    // Reopened, the files keep their rings.
    drop(BigKeyed::spec().open_writer(&big)?);
    drop(BigMatrix::spec().open_writer(&matrix)?);
    Ok(())
}

#[test]
fn a_ring_past_the_format_bound_is_refused_at_create() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge");
    let spec = SmallKeyed::spec().with_keyed_storage(
        varlit::KeyedStorage::IN_PLACE.with_ring_bytes(varlit::FormatSpec::MAX_RING_BYTES + 8),
    );
    match spec.create_writer(&path) {
        Err(varlit::Error::LimitExceeded { .. }) => {}
        other => panic!("{:?}", other.map(drop)),
    }
}
