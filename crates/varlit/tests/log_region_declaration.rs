//! `log_storage: region` is an experimental declaration: it reaches the
//! spec and its schema hash, and a format that declares none behaves and
//! hashes exactly as before the declaration existed. A format with matrix
//! blocks that declares one keeps its log blocks in a shared log region
//! (`log_region.rs` tests that); a format without matrix blocks is still
//! refused when a file is created or opened.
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

const REFUSAL: &str = "a log region needs matrix blocks in this build";

fn refused<T>(result: varlit::Result<T>) -> bool {
    matches!(result, Err(Error::InvalidFormatSpec(message)) if message.contains(REFUSAL))
}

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
        assert_eq!(spec.log_storage(), LogStorage::Linear, "{name}");
        assert_eq!(spec.computed_schema_hash(), hash, "{name}");
        // Restating the default changes nothing.
        let restated = spec.with_log_storage(LogStorage::Linear);
        assert_eq!(restated.computed_schema_hash(), hash, "{name}");
        assert!(!spec.schema_debug_dump().contains("log_storage"), "{name}");
    }
    assert_eq!(PlainLog::spec().schema_hash(), PLAIN_LOG_HASH);
    assert_eq!(KeyedOnly::spec().schema_hash(), KEYED_ONLY_HASH);
    assert_eq!(Grid::spec().schema_hash(), GRID_HASH);
    // `log_storage: linear` is the same declaration as none.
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

#[test]
fn a_declared_log_region_without_matrix_blocks_is_refused_at_create_and_open() -> varlit::Result<()>
{
    let dir = tempfile::tempdir().expect("tempdir");
    let declared = region::KeyedOnly::spec();
    assert!(refused(declared.validate()));

    // Nothing is created: not through the generated entry points, not
    // through the spec.
    let path = dir.path().join("declared.varlit");
    assert!(refused(region::KeyedOnly::create_writer(&path)));
    assert!(refused(region::KeyedOnly::create(&path)));
    assert!(refused(VarlitFile::create(declared, &path)));
    assert!(!path.exists(), "a refused create leaves no file");
    // With matrix blocks the declaration is accepted.
    region::Grid::spec().validate()?;

    // A file of the undeclared format is not opened as a region file, for
    // reading or for writing, and is left as it was.
    let path = dir.path().join("linear.varlit");
    {
        let mut writer = KeyedOnly::create_writer(&path)?;
        writer.put_balance(&Balance {
            account: 1,
            note: "one".into(),
        })?;
        writer.push_visit(&Visit { at: 7 })?;
        writer.sync()?;
    }
    let before = std::fs::read(&path).expect("read the file");
    assert!(refused(region::KeyedOnly::open_reader(&path)));
    assert!(refused(region::KeyedOnly::open_writer(&path)));
    assert!(refused(VarlitFile::open(declared, &path)));
    assert_eq!(std::fs::read(&path).expect("read the file"), before);
    let reader = KeyedOnly::open_reader(&path)?;
    let mut out = Balance::empty();
    assert!(reader.get_balance(&1, &mut out)?);
    assert_eq!(out.note, "one");
    Ok(())
}

#[test]
fn a_log_region_needs_a_ring_and_a_pinned_hash() {
    let message = |spec: FormatSpec| match spec.validate() {
        Err(Error::InvalidFormatSpec(message)) => message,
        other => panic!("expected an invalid spec, got {other:?}"),
    };
    let no_ring = PlainLog::spec().with_log_storage(LogStorage::Region);
    assert_eq!(
        message(no_ring),
        "a log region needs a write-ahead ring: matrix blocks or keyed storage"
    );
    let unpinned = KeyedOnly::spec()
        .with_log_storage(LogStorage::Region)
        .with_schema_hash(0);
    assert_eq!(
        message(unpinned),
        "a log region requires a pinned schema hash"
    );
    let pinned = KeyedOnly::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash();
    assert!(message(pinned).contains(REFUSAL));
    // The undeclared formats are valid, as before.
    PlainLog::spec().validate().expect("valid");
    KeyedOnly::spec().validate().expect("valid");
    Grid::spec().validate().expect("valid");
}

/// The refusal by a reader that knows only the append log: a file whose
/// header carries the hash of the declared format does not open with the
/// undeclared format, whose hash is what an earlier release computes for
/// the same declaration. This format has no matrix blocks, so no build
/// writes a region file of it: the file here is an ordinary one created
/// under the declared format's hash.
#[test]
fn a_reader_of_the_append_log_refuses_the_declared_hash() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("declared-hash.varlit");
    let declared = region::KeyedOnly::spec().schema_hash();
    {
        let mut file = VarlitFile::create(KeyedOnly::spec().with_schema_hash(declared), &path)?;
        file.push(&Visit { at: 1 })?;
        file.sync()?;
    }
    let opened = KeyedOnly::open_reader(&path);
    assert!(
        matches!(
            opened,
            Err(Error::SchemaHashMismatch { expected, actual })
                if expected == KEYED_ONLY_HASH && actual == declared
        ),
        "the undeclared format must refuse the declared hash"
    );
    assert!(matches!(
        KeyedOnly::open_writer(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));

    // The limit of this mechanism: the comparison is opt-in. A reader whose
    // format does not pin its schema hash compares nothing, so the hash
    // does not stop it.
    let unpinned = KeyedOnly::spec().with_schema_hash(0);
    VarlitFile::open(unpinned, &path)?;
    Ok(())
}
