//! `log_storage: region` reaches the spec and its schema hash; a format
//! that declares nothing, or `linear`, hashes exactly as before the
//! declaration existed. A format with a write-ahead ring that declares a
//! region keeps its log blocks in a shared log region: with matrix blocks
//! (`log_region.rs` tests that) and with keyed storage alone
//! (`log_region_keyed.rs`). A format with neither (a log-only format) gets
//! a minimal ring of its own (`log_region_log_only.rs`). An undeclared format (`LogStorage::Auto`) creates a
//! region file where it can hold one and opens a file of either form
//! (`log_region_default.rs`); `linear` stands for a reader that knows only
//! the append log.
// The test formats declare `integrity: crc32`.

use varlit::*;

varlit_format! {
    pub format PlainLog {
        magic: b"LGRPLAIN";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        blocks {
            variable Note(id = 1) { text: String, }
            fixed Tick(id = 2) { at: u64, }
        }
    }
}

varlit_format! {
    pub format KeyedOnly {
        magic: b"LGRKEYED";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        keyed_storage: in_place;
        blocks {
            variable Balance(id = 1, key = [account]) { account: u64, note: String, }
            variable Audit(id = 2, key = [account], keyed_storage = log) { account: u64, change: String, }
            fixed Visit(id = 3) { at: u64, }
        }
    }
}

varlit_format! {
    pub format Grid {
        magic: b"LGRGRIDK";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) { rho: f64, }
            variable Particles(id = 2, key = [cell]) { cell: u64, xs: Vec<f32>, }
            variable Event(id = 3) { what: String, }
        }
    }
}

/// `KeyedOnly` and `Grid` again, in modules of their own, with the log
/// declared as the append log and as a region.
mod linear {
    varlit::varlit_format! {
        pub format KeyedOnly {
            magic: b"LGRKEYED";
            version: 1;
            schema_hash: computed;
            integrity: crc32;
            keyed_storage: in_place;
            log_storage: linear;
            blocks {
                variable Balance(id = 1, key = [account]) { account: u64, note: String, }
                variable Audit(id = 2, key = [account], keyed_storage = log) { account: u64, change: String, }
                fixed Visit(id = 3) { at: u64, }
            }
        }
    }
}

mod region {
    varlit::varlit_format! {
        pub format KeyedOnly {
            magic: b"LGRKEYED";
            version: 1;
            schema_hash: computed;
            integrity: crc32;
            keyed_storage: in_place;
            log_storage: region;
            blocks {
                variable Balance(id = 1, key = [account]) { account: u64, note: String, }
                variable Audit(id = 2, key = [account], keyed_storage = log) { account: u64, change: String, }
                fixed Visit(id = 3) { at: u64, }
            }
        }
    }

    varlit::varlit_format! {
        pub format Grid {
            magic: b"LGRGRIDK";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            keyed_storage: in_place;
            log_storage: region;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) { rho: f64, }
                variable Particles(id = 2, key = [cell]) { cell: u64, xs: Vec<f32>, }
                variable Event(id = 3) { what: String, }
            }
        }
    }
}

/// What the three formats above hashed to on the tree before `log_storage`
/// could be declared (commit `bbcf618`), printed by that build. Never
/// refresh these from the current build: they are the evidence that an
/// undeclared format keeps its hash.
const PLAIN_LOG_HASH: u64 = 0x9896_58e9_77f1_4b78;
const KEYED_ONLY_HASH: u64 = 0x8d6d_2cef_9d2e_2cff;
const GRID_HASH: u64 = 0xca47_0f1d_30d9_279e;
const GRID_GROWING_HASH: u64 = 0x9292_c0f3_218d_e731;

#[test]
fn a_format_that_declares_no_log_region_hashes_as_it_did() {
    for (name, spec, hash) in [
        ("log only", PlainLog::spec(), PLAIN_LOG_HASH),
        ("keyed storage", KeyedOnly::spec(), KEYED_ONLY_HASH),
        ("matrix and keyed storage", Grid::spec(), GRID_HASH),
        (
            "growing matrix",
            Grid::spec().with_growing_matrix_dimension("cell", 64),
            GRID_GROWING_HASH,
        ),
    ] {
        assert_eq!(spec.log_storage(), LogStorage::Auto, "{name}");
        assert_eq!(spec.computed_schema_hash(), hash, "{name}");
        // Declaring the append log changes no hash.
        let restated = spec.with_log_storage(LogStorage::Linear);
        assert_eq!(restated.computed_schema_hash(), hash, "{name}");
        assert!(!spec.schema_debug_dump().contains("log_storage"), "{name}");
    }
    assert_eq!(PlainLog::spec().schema_hash(), PLAIN_LOG_HASH);
    assert_eq!(KeyedOnly::spec().schema_hash(), KEYED_ONLY_HASH);
    assert_eq!(Grid::spec().schema_hash(), GRID_HASH);
    // `log_storage: linear` hashes as no declaration does.
    assert_eq!(linear::KeyedOnly::spec().schema_hash(), KEYED_ONLY_HASH);
    assert_eq!(linear::KeyedOnly::spec().log_storage(), LogStorage::Linear);
}

#[test]
fn a_declared_log_region_is_carried_and_changes_the_hash() {
    for (declared, plain, old) in [
        (
            region::KeyedOnly::spec(),
            KeyedOnly::spec(),
            KEYED_ONLY_HASH,
        ),
        (region::Grid::spec(), Grid::spec(), GRID_HASH),
    ] {
        assert_eq!(declared.log_storage(), LogStorage::Region);
        // The macro pins the hash after the declaration is set.
        assert_eq!(declared.schema_hash(), declared.computed_schema_hash());
        assert_ne!(declared.schema_hash(), old);
        // The declaration is the only difference.
        assert_eq!(
            plain
                .with_log_storage(LogStorage::Region)
                .computed_schema_hash(),
            declared.schema_hash()
        );
        assert_eq!(
            declared
                .with_log_storage(LogStorage::Linear)
                .computed_schema_hash(),
            old
        );
        assert!(
            declared
                .schema_debug_dump()
                .contains("log_storage: Region\n")
        );
    }
}

/// Until keyed storage's metadata record could hold the region's area, a
/// format with keyed storage and no matrix blocks was refused when it
/// declared a region ("a log region needs matrix blocks in this build").
/// It is accepted now, and so is a format with neither matrix blocks nor
/// keyed storage, whose region brings a minimal ring of its own.
#[test]
fn a_declared_log_region_needs_no_matrix_blocks() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let declared = region::KeyedOnly::spec();
    declared.validate()?;
    region::Grid::spec().validate()?;

    // Keyed storage alone: a region file is created, written and read.
    let path = dir.path().join("declared.varlit");
    {
        let mut writer = region::KeyedOnly::create_writer(&path)?;
        writer.put_balance(&region::Balance {
            account: 1,
            note: "one".into(),
        })?;
        writer.push_visit(&region::Visit { at: 7 })?;
        writer.sync()?;
    }
    let reader = region::KeyedOnly::open_reader(&path)?;
    let mut out = region::Balance::empty();
    assert!(reader.get_balance(&1, &mut out)?);
    assert_eq!(out.note, "one");
    assert_eq!(declared.open_reader(&path)?.record_count()?, 1);

    // Neither matrix blocks nor keyed storage: the region brings its own
    // write-ahead ring, and the file opens for reading and writing through
    // the spec's entry points and the file's.
    let log_only = PlainLog::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash();
    log_only.validate()?;
    let path = dir.path().join("log-only.varlit");
    {
        let mut writer = log_only.create_writer(&path)?;
        writer.push(&Tick { at: 7 })?;
        writer.sync()?;
    }
    assert_eq!(log_only.open_reader(&path)?.record_count()?, 1);
    assert_eq!(
        VarlitFile::open(log_only.clone(), &path)?.record_count()?,
        1
    );
    assert_eq!(PlainLog::spec().open_reader(&path)?.record_count()?, 1);

    // A file of the append log is not opened as a region file, for reading
    // or for writing, and is left as it was.
    let path = dir.path().join("linear.varlit");
    {
        let mut writer = PlainLog::spec()
            .with_log_storage(LogStorage::Linear)
            .create_writer(&path)?;
        writer.push(&Tick { at: 7 })?;
        writer.sync()?;
    }
    let before = std::fs::read(&path).expect("read the file");
    assert!(log_only.open_reader(&path).is_err());
    assert!(log_only.open_writer(&path).is_err());
    assert!(VarlitFile::open(log_only, &path).is_err());
    assert_eq!(std::fs::read(&path).expect("read the file"), before);
    assert_eq!(PlainLog::spec().open_reader(&path)?.record_count()?, 1);

    // A file of the keyed format's append log is not opened as a region
    // file either: the declared format computes another hash, and the file
    // is left as it was (`log_region_keyed.rs` has the refusals by the
    // metadata record's version, which do not depend on a pinned hash).
    let path = dir.path().join("keyed-linear.varlit");
    {
        let mut writer = linear::KeyedOnly::create_writer(&path)?;
        writer.put_balance(&linear::Balance {
            account: 1,
            note: "one".into(),
        })?;
        writer.push_visit(&linear::Visit { at: 7 })?;
        writer.sync()?;
    }
    let before = std::fs::read(&path).expect("read the file");
    for opened in [
        region::KeyedOnly::open_reader(&path).err(),
        region::KeyedOnly::open_writer(&path).err(),
        VarlitFile::open(declared, &path).err(),
    ] {
        assert!(
            matches!(opened, Some(Error::SchemaHashMismatch { .. })),
            "{opened:?}"
        );
    }
    assert_eq!(std::fs::read(&path).expect("read the file"), before);
    // The undeclared format opens it in the form it has, as the format
    // of the append log does.
    let reader = KeyedOnly::open_reader(&path)?;
    assert_eq!(reader.inner().spec().log_storage(), LogStorage::Linear);
    let mut out = Balance::empty();
    assert!(reader.get_balance(&1, &mut out)?);
    assert_eq!(out.note, "one");
    let reader = linear::KeyedOnly::open_reader(&path)?;
    let mut out = linear::Balance::empty();
    assert!(reader.get_balance(&1, &mut out)?);
    assert_eq!(out.note, "one");
    Ok(())
}

#[test]
fn a_log_region_needs_a_pinned_hash() {
    let message = |spec: FormatSpec| match spec.validate() {
        Err(Error::InvalidFormatSpec(message)) => message,
        other => panic!("expected an invalid spec, got {other:?}"),
    };
    // Without a pinned hash a region is refused whatever hosts its ring.
    assert_eq!(
        message(
            PlainLog::spec()
                .with_log_storage(LogStorage::Region)
                .with_schema_hash(0)
        ),
        "a log region requires a pinned schema hash"
    );
    let unpinned = KeyedOnly::spec()
        .with_log_storage(LogStorage::Region)
        .with_schema_hash(0);
    assert_eq!(
        message(unpinned),
        "a log region requires a pinned schema hash"
    );
    // With a ring and a pinned hash the declaration is valid: with keyed
    // storage alone as with matrix blocks.
    KeyedOnly::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash()
        .validate()
        .expect("valid");
    // A format with neither matrix blocks nor keyed storage declares one
    // too: the region brings its own ring.
    PlainLog::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash()
        .validate()
        .expect("valid");
    // The undeclared formats are valid, as before.
    PlainLog::spec().validate().expect("valid");
    KeyedOnly::spec().validate().expect("valid");
    Grid::spec().validate().expect("valid");
}

/// The refusal by a reader that knows only the append log: a file whose
/// header carries the hash of the declared format does not open with the
/// undeclared format, whose hash is what an earlier release computes for
/// the same declaration. The file here is an ordinary one created under
/// the declared format's hash, which shows what the hash alone does; a
/// real region file of this format is refused by its keyed storage
/// metadata record as well, whatever the reader pins.
#[test]
fn a_reader_of_the_append_log_refuses_the_declared_hash() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("declared-hash.varlit");
    let declared = region::KeyedOnly::spec().schema_hash();
    {
        let mut file =
            VarlitFile::create(linear::KeyedOnly::spec().with_schema_hash(declared), &path)?;
        file.push(&linear::Visit { at: 1 })?;
        file.sync()?;
    }
    let opened = linear::KeyedOnly::open_reader(&path);
    assert!(
        matches!(
            opened,
            Err(Error::SchemaHashMismatch { expected, actual })
                if expected == KEYED_ONLY_HASH && actual == declared
        ),
        "the undeclared format must refuse the declared hash"
    );
    assert!(matches!(
        linear::KeyedOnly::open_writer(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));

    // The limit of this mechanism: the comparison is opt-in. A reader whose
    // format does not pin its schema hash compares nothing, so the hash
    // does not stop it.
    let unpinned = linear::KeyedOnly::spec().with_schema_hash(0);
    VarlitFile::open(unpinned, &path)?;

    // A region file of the same format stops that reader too: its keyed
    // storage metadata record carries version 8, which a reader of the
    // append log, pinned or not, does not read.
    let path = dir.path().join("region.varlit");
    {
        let mut writer = region::KeyedOnly::create_writer(&path)?;
        writer.push_visit(&region::Visit { at: 1 })?;
        writer.sync()?;
    }
    assert!(matches!(
        linear::KeyedOnly::open_reader(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));
    // The undeclared format opens it in the form it has.
    assert_eq!(
        KeyedOnly::open_reader(&path)?.inner().spec().log_storage(),
        LogStorage::Region
    );
    for opened in [
        unpinned.open_reader(&path).err(),
        unpinned.open_writer(&path).err(),
    ] {
        assert!(
            matches!(
                opened,
                Some(Error::StorageVersionMismatch {
                    storage: "keyed storage",
                    expected: 9,
                    actual: 10,
                })
            ),
            "{opened:?}"
        );
    }
    Ok(())
}
