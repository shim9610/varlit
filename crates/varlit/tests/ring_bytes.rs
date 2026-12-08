//! A format declares its write-ahead ring with `ring_bytes`
//! (`FormatSpec::with_ring_bytes`): new files get a ring of that size, for
//! keyed storage alone, for a matrix, and for the ring a matrix and keyed
//! storage share. Unset, each kind keeps its own default.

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
    assert_eq!(BigKeyed::spec().ring_bytes(), Some(32 << 20));
    assert_eq!(BigMatrix::spec().ring_bytes(), Some(32 << 20));
    assert_eq!(BigShared::spec().ring_bytes(), Some(32 << 20));
    assert_eq!(SmallKeyed::spec().ring_bytes(), None);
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
    let spec = SmallKeyed::spec().with_ring_bytes(varlit::FormatSpec::MAX_RING_BYTES + 8);
    match spec.create_writer(&path) {
        Err(varlit::Error::LimitExceeded { .. }) => {}
        other => panic!("{:?}", other.map(drop)),
    }
}

// `BigShared` without a declared ring: the default a shared format gets.
varlit_format! {
    pub format DefaultShared {
        magic: b"RINGSHR0";
        version: 1;
        keyed_storage: in_place;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix DefaultSharedField(id = 1, dims = [cell, one], category = field, tile = [64, 1]) { v: u64, }
            variable DefaultSharedEntry(id = 2, key = [key]) { key: u64, value: Vec<u8>, }
        }
    }
}

varlit_format! {
    pub format BigShared {
        magic: b"RINGSHR1";
        version: 1;
        keyed_storage: in_place;
        ring_bytes: 33_554_432;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix SharedField(id = 1, dims = [cell, one], category = field, tile = [64, 1]) { v: u64, }
            variable SharedEntry(id = 2, key = [key]) { key: u64, value: Vec<u8>, }
        }
    }
}

/// The ring is not part of the schema: one setting in place of the two the
/// matrix and keyed storage had must leave every declaration's hash, and so
/// every file header, as it was. Recorded before `ring_bytes` became one
/// `FormatSpec` setting.
#[test]
fn one_ring_setting_keeps_schema_hashes() {
    assert_eq!(
        BigKeyed::spec().computed_schema_hash(),
        0xc9a6_e8a1_2266_e780
    );
    assert_eq!(
        BigMatrix::spec().computed_schema_hash(),
        0x3d31_8bd8_1f91_6958
    );
    assert_eq!(
        BigShared::spec().computed_schema_hash(),
        0x4ad7_9aac_68d3_9ac3
    );
    // And the ring does not enter it at all.
    assert_eq!(
        BigShared::spec()
            .with_ring_bytes(1 << 20)
            .computed_schema_hash(),
        BigShared::spec().computed_schema_hash()
    );
}

/// A shared format's declared ring is the one ring both kinds publish
/// through; unset, it is at least the keyed default.
#[test]
fn a_shared_format_has_one_ring() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let dims = || MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let big = dir.path().join("big");
    let default = dir.path().join("default");
    drop(BigShared::spec().create_writer_with_dims(&big, dims())?);
    let unset = DefaultShared::spec();
    assert_eq!(unset.ring_bytes(), None);
    drop(unset.create_writer_with_dims(&default, dims())?);
    assert!(len(&default) >= 2 << 20, "{} bytes", len(&default));
    let grown = len(&big) - len(&default);
    assert!(
        (29 << 20..=31 << 20).contains(&grown),
        "the declared ring added {grown} bytes"
    );
    drop(BigShared::spec().open_writer(&big)?);
    Ok(())
}

/// Ring growth is a share of the file: above 100 percent is refused, not
/// read as 100.
#[test]
fn ring_growth_above_the_whole_file_is_refused() {
    assert_eq!(
        SmallKeyed::spec().ring_growth_percent(),
        varlit::FormatSpec::DEFAULT_RING_GROWTH_PERCENT
    );
    let whole = SmallKeyed::spec().with_ring_growth_percent(100);
    assert_eq!(whole.ring_growth_percent(), 100);
    assert!(whole.validate().is_ok());
    let over = SmallKeyed::spec().with_ring_growth_percent(101);
    match over.validate() {
        Err(varlit::Error::InvalidFormatSpec(message)) => {
            assert!(message.contains("ring growth"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        over.create_writer(dir.path().join("over")),
        Err(varlit::Error::InvalidFormatSpec(_))
    ));
}

varlit_format! {
    pub format TunedKeyed {
        magic: b"RINGTUN1";
        version: 1;
        keyed_storage: in_place(free_space = 2%, change_budget = 8_388_608);
        ring_bytes: 1_048_576;
        ring_growth: 30;
        blocks {
            variable TunedEntry(id = 1, key = [key]) { key: u64, value: Vec<u8>, }
        }
    }
}

/// The DSL's ring and keyed storage options reach the spec, and a file
/// created with them opens again.
#[test]
fn dsl_ring_options_reach_the_spec() -> varlit::Result<()> {
    let spec = TunedKeyed::spec();
    assert_eq!(spec.ring_bytes(), Some(1 << 20));
    assert_eq!(spec.ring_growth_percent(), 30);
    let keyed = spec.keyed_storage().expect("keyed storage");
    assert_eq!(keyed.free_space_percent(), 2);
    assert_eq!(keyed.change_budget(), 8 << 20);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tuned");
    let mut writer = spec.create_writer(&path)?;
    writer.put_keyed(&TunedEntry {
        key: 1,
        value: vec![7; 64],
    })?;
    writer.sync()?;
    drop(writer);
    drop(spec.open_writer(&path)?);
    Ok(())
}
