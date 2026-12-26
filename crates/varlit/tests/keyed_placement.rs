//! Keyed placement per block: in a format that declares keyed storage, a
//! keyed block type follows the format into keyed storage or declares
//! `keyed_storage = log` and keeps every version as a record of the append
//! log.
// The test formats declare `integrity: crc32`.

use varlit::*;

varlit_format! {
    pub format Ledger {
        magic: b"LEDGERKP";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        keyed_storage: in_place;
        blocks {
            /// Follows the format: keyed storage.
            variable Balance(id = 1, key = [account]) { account: u64, note: String, }
            /// Every version stays in the log.
            variable Audit(id = 2, key = [account], keyed_storage = log) {
                account: u64,
                change: String,
            }
            /// Restates the format's choice.
            fixed Limit(id = 3, key = [account], keyed_storage = in_place) {
                account: u64,
                value: u64,
            }
            fixed Visit(id = 4) { at: u64, }
        }
    }
}

fn balance(account: u64, note: &str) -> Balance {
    Balance {
        account,
        note: note.into(),
    }
}

fn audit(account: u64, change: &str) -> Audit {
    Audit {
        account,
        change: change.into(),
    }
}

/// The newest audit of every account that has one, by account.
fn newest_audits(reader: &LedgerReader) -> varlit::Result<Vec<Audit>> {
    let by_key = reader.audits_by_key()?;
    let mut accounts: Vec<u64> = by_key.keys().copied().collect();
    accounts.sort_unstable();
    let mut newest = Vec::new();
    for account in accounts {
        let mut out = Audit::empty();
        assert!(by_key.get(&account, &mut out)?);
        newest.push(out);
    }
    Ok(newest)
}

#[test]
fn one_format_holds_both_placements() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ledger.varlit");
    {
        let mut writer = Ledger::create_writer(&path)?;
        for account in 0..200u64 {
            writer.put_balance(&balance(account, "opened"))?;
            writer.push_audit(&audit(account, "opened"))?;
            writer.put_limit(&Limit {
                account,
                value: account * 10,
            })?;
        }
        for account in 0..200u64 {
            writer.put_balance(&balance(account, "credited, a longer note than before"))?;
            writer.push_audit(&audit(account, "credited"))?;
        }
        writer.push_visit(&Visit { at: 1 })?;
        assert!(writer.remove_balance(&7)?);
        writer.delete_audit(&9)?;
        writer.sync()?;

        // Keyed storage holds one record per key of the two block types
        // placed in it, and none of the audits.
        let stats = writer.keyed_storage_stats()?;
        assert_eq!(stats.keys, 199 + 200);
        // The log holds every audit version.
        let mut entries = Vec::new();
        writer
            .inner()
            .file()
            .block_entries_into::<Audit>(&mut entries)?;
        assert_eq!(entries.len(), 400);
    }

    let reader = Ledger::open_reader(&path)?;
    let mut out = Balance::empty();
    assert!(reader.get_balance(&3, &mut out)?);
    assert_eq!(out, balance(3, "credited, a longer note than before"));
    assert!(!reader.get_balance(&7, &mut out)?);
    let mut limit = Limit::empty();
    assert!(reader.get_limit(&150, &mut limit)?);
    assert_eq!(limit.value, 1500);
    let newest = newest_audits(&reader)?;
    assert_eq!(newest.len(), 199);
    assert!(newest.iter().all(|audit| audit.change == "credited"));
    assert!(newest.iter().all(|audit| audit.account != 9));
    drop(reader);

    // A writer that opens the file continues both.
    {
        let mut writer = Ledger::open_writer(&path)?;
        writer.put_balance(&balance(7, "reopened"))?;
        writer.push_audit(&audit(9, "reopened"))?;
        writer.push_audit(&audit(3, "debited"))?;
        writer.sync()?;
    }
    let reader = Ledger::open_reader(&path)?;
    assert!(reader.get_balance(&7, &mut out)?);
    assert_eq!(out.note, "reopened");
    let newest = newest_audits(&reader)?;
    assert_eq!(newest.len(), 200);
    assert_eq!(newest[3], audit(3, "debited"));
    assert_eq!(newest[9], audit(9, "reopened"));
    assert_eq!(reader.keyed_storage_stats()?.keys, 200 + 200);
    Ok(())
}

#[test]
fn a_reader_follows_both_placements() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("followed.varlit");
    let mut writer = Ledger::create_writer(&path)?;
    writer.put_balance(&balance(1, "first"))?;
    writer.push_audit(&audit(1, "first"))?;
    writer.sync()?;
    let mut reader = Ledger::open_reader(&path)?;
    writer.put_balance(&balance(1, "second"))?;
    writer.push_audit(&audit(1, "second"))?;
    writer.sync()?;
    reader.follow()?;
    let mut out = Balance::empty();
    assert!(reader.get_balance(&1, &mut out)?);
    assert_eq!(out.note, "second");
    assert_eq!(newest_audits(&reader)?, vec![audit(1, "second")]);
    Ok(())
}

#[test]
fn each_block_type_is_written_the_way_it_is_placed() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refusals.varlit");
    let mut file = VarlitFile::create(Ledger::spec(), &path)?;
    assert!(Ledger::spec().keyed_block_in_place(Balance::ID));
    assert!(!Ledger::spec().keyed_block_in_place(Audit::ID));
    assert!(Ledger::spec().keyed_block_in_place(Limit::ID));

    // A block in keyed storage is put, not appended.
    assert!(matches!(
        file.push_info(&balance(1, "x")),
        Err(Error::KeyedStorageRequiresPut { block_id: 1 })
    ));
    assert!(matches!(
        file.delete::<Balance>(&1),
        Err(Error::KeyedStorageRequiresPut { block_id: 1 })
    ));
    // A block in the log is appended, not put.
    let in_log = |result: varlit::Result<()>| {
        assert!(
            matches!(
                &result,
                Err(Error::InvalidFormatSpec(message)) if message.contains("placed in the append log")
            ),
            "{result:?}"
        );
    };
    in_log(file.put_keyed(&audit(1, "x")));
    in_log(file.put_keyed_many(&[audit(1, "x")]));
    in_log(file.remove_keyed::<Audit>(&1).map(drop));
    in_log(file.remove_keyed_many::<Audit>(&[1]).map(drop));
    let mut out = Audit::empty();
    in_log(file.get_keyed::<Audit>(&1, &mut out).map(drop));
    in_log(
        file.range_keyed::<Audit, _>(.., &mut out, &mut |_| Ok(true))
            .map(drop),
    );
    in_log(
        file.read_keyed_value_parts::<Audit>(&1, 0, &mut [0u8; 64], &mut |_| Ok(true))
            .map(drop),
    );
    file.push_info(&audit(1, "x"))?;
    file.delete::<Audit>(&1)?;
    file.put_keyed(&balance(1, "x"))?;
    file.sync()?;
    Ok(())
}

// The same declarations with no per-block placement, with the format's
// choice restated on every keyed block, and with one block moved to the log.
macro_rules! hash_format {
    ($name:ident, $($first:tt)*) => {
        #[allow(dead_code)]
        mod $name {
            varlit::varlit_format! {
                pub format Hashed {
                    magic: b"HASHEDKP";
                    version: 1;
                    schema_hash: computed;
                    integrity: crc32;
                    keyed_storage: in_place;
                    blocks {
                        variable First(id = 1, key = [id] $($first)*) { id: u64, text: String, }
                        fixed Second(id = 2) { at: u64, }
                    }
                }
            }
        }
    };
}
hash_format!(unplaced,);
hash_format!(restated, , keyed_storage = in_place);
hash_format!(logged, , keyed_storage = log);

#[test]
fn only_a_block_moved_to_the_log_changes_the_schema_hash() {
    let unplaced = unplaced::Hashed::spec().computed_schema_hash();
    assert_eq!(restated::Hashed::spec().computed_schema_hash(), unplaced);
    assert_ne!(logged::Hashed::spec().computed_schema_hash(), unplaced);
    // A file of one is refused by the other.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hashed.varlit");
    drop(unplaced::Hashed::create_writer(&path).unwrap());
    assert!(restated::Hashed::open_reader(&path).is_ok());
    assert!(matches!(
        logged::Hashed::open_reader(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));
}

// The derive takes the same setting, bare or as a string, and the builder
// takes it on the block's identity.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "id")]
struct Plain {
    id: u64,
    text: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(
    id = 2,
    version = 1,
    kind = "variable",
    key = "id",
    keyed_storage = "log"
)]
struct Logged {
    id: u64,
    text: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = variable, key = [id], keyed_storage = in_place)]
struct Placed {
    id: u64,
    text: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "fixed")]
struct Unkeyed {
    at: u64,
}

varlit_format! { struct Derived {
    magic: b"DERIVEKP"; version: 1; endian: little; integrity: crc32;
    keyed_storage: in_place;
    blocks: [Plain, Logged, Placed, Unkeyed];
} }

// Keyed storage may also be added to a spec after `spec()`.
varlit_format! { struct DerivedLater {
    magic: b"DERIVEKL"; version: 1; endian: little; integrity: crc32;
    blocks: [Plain, Logged, Placed, Unkeyed];
} }

#[test]
fn derived_blocks_carry_their_placement_into_the_format() -> varlit::Result<()> {
    assert_eq!(Plain::KEYED_PLACEMENT, KeyedPlacement::Format);
    assert_eq!(Logged::KEYED_PLACEMENT, KeyedPlacement::Log);
    assert_eq!(Placed::KEYED_PLACEMENT, KeyedPlacement::InPlace);
    assert_eq!(Logged::IDENTITY.keyed_placement(), KeyedPlacement::Log);

    invalid(
        DerivedLater::spec()
            .validate()
            .map(|()| DerivedLater::spec()),
        "a block is placed in keyed storage but the format declares none",
    );
    let later = DerivedLater::spec().with_keyed_storage(KeyedStorage::IN_PLACE);
    later.validate()?;
    assert!(!later.keyed_block_in_place(Logged::ID));

    let spec = Derived::spec();
    spec.validate()?;
    assert!(spec.keyed_block_in_place(Plain::ID));
    assert!(!spec.keyed_block_in_place(Logged::ID));
    assert!(spec.keyed_block_in_place(Placed::ID));

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("derived.varlit");
    let mut file = VarlitFile::create(spec, &path)?;
    file.put_keyed(&Plain {
        id: 1,
        text: "stored".into(),
    })?;
    for text in ["first", "second"] {
        file.push_info(&Logged {
            id: 1,
            text: text.into(),
        })?;
    }
    file.sync()?;
    drop(file);
    let file = VarlitFile::open_readonly(spec, &path)?;
    let mut entries = Vec::new();
    file.block_entries_into::<Logged>(&mut entries)?;
    assert_eq!(entries.len(), 2);
    assert_eq!(file.keyed_storage_stats()?.keys, 1);
    Ok(())
}

fn invalid(built: varlit::Result<FormatSpec>, expected: &str) {
    match built {
        Err(Error::InvalidFormatSpec(message)) => assert_eq!(message, expected),
        other => panic!("expected InvalidFormatSpec({expected:?}), got {other:?}"),
    }
}

fn manual(identities: &'static [BlockIdentity]) -> FormatSpecBuilder {
    const BLOCKS: &[BlockDescriptor] = &[
        BlockDescriptor::new(
            Plain::ID,
            "Plain",
            Plain::VERSION,
            Plain::KIND,
            Plain::FIELDS,
        ),
        BlockDescriptor::new(
            Unkeyed::ID,
            "Unkeyed",
            Unkeyed::VERSION,
            Unkeyed::KIND,
            Unkeyed::FIELDS,
        ),
    ];
    FormatSpec::builder()
        .magic(b"MANUALKP")
        .version(1)
        .blocks(BLOCKS)
        .block_identities(identities)
}

#[test]
fn the_builder_places_a_block_through_its_identity() -> varlit::Result<()> {
    const LOGGED: &[BlockIdentity] = &[
        Plain::IDENTITY.with_keyed_placement(KeyedPlacement::Log),
        Unkeyed::IDENTITY,
    ];
    const PLACED: &[BlockIdentity] = &[
        Plain::IDENTITY.with_keyed_placement(KeyedPlacement::InPlace),
        Unkeyed::IDENTITY,
    ];
    const UNKEYED_LOGGED: &[BlockIdentity] = &[
        Plain::IDENTITY,
        Unkeyed::IDENTITY.with_keyed_placement(KeyedPlacement::Log),
    ];
    const UNKEYED_PLACED: &[BlockIdentity] = &[
        Plain::IDENTITY,
        Unkeyed::IDENTITY.with_keyed_placement(KeyedPlacement::InPlace),
    ];
    const FOLLOWING: &[BlockIdentity] = &[Plain::IDENTITY, Unkeyed::IDENTITY];
    let stored = |identities| manual(identities).keyed_storage(KeyedStorage::IN_PLACE);

    // In a format with keyed storage: the log, or keyed storage restated.
    let logged = stored(LOGGED).build()?;
    assert!(!logged.keyed_block_in_place(Plain::ID));
    let placed = stored(PLACED).build()?;
    assert!(placed.keyed_block_in_place(Plain::ID));
    assert_eq!(
        placed.computed_schema_hash(),
        stored(FOLLOWING).build()?.computed_schema_hash()
    );
    assert_ne!(logged.computed_schema_hash(), placed.computed_schema_hash());

    // In a format without keyed storage every keyed block is in the log:
    // naming the log changes nothing, naming keyed storage cannot work.
    let plain_log = manual(LOGGED).build()?;
    assert!(!plain_log.keyed_block_in_place(Plain::ID));
    assert_eq!(
        plain_log.computed_schema_hash(),
        manual(FOLLOWING).build()?.computed_schema_hash()
    );
    invalid(
        manual(PLACED).build(),
        "a block is placed in keyed storage but the format declares none",
    );

    // Only a keyed block has a placement.
    for identities in [UNKEYED_LOGGED, UNKEYED_PLACED] {
        invalid(
            stored(identities).build(),
            "keyed placement declared for a block without a key",
        );
    }
    Ok(())
}

// 65 keyed block types: too many for keyed storage, unless one is in the
// log. Built at compile time: the builder takes `'static` slices, and leaking
// heap ones would fail the LeakSanitizer job.
const MANY_KEYED: usize = 65;
const KEYED_TEMPLATE: BlockDescriptor =
    BlockDescriptor::new(1, "Keyed", 1, BlockKind::Variable, &[]);
static MANY_KEYED_BLOCKS: [BlockDescriptor; MANY_KEYED] = {
    let mut blocks = [KEYED_TEMPLATE; MANY_KEYED];
    let mut index = 0;
    while index < MANY_KEYED {
        blocks[index] =
            BlockDescriptor::new(index as u32 + 1, "Keyed", 1, BlockKind::Variable, &[]);
        index += 1;
    }
    blocks
};

/// The identities of `MANY_KEYED_BLOCKS`, with ids up to `logged` placed in
/// the log.
const fn many_keyed_identities(logged: u32) -> [BlockIdentity; MANY_KEYED] {
    const TEMPLATE: BlockIdentity = BlockIdentity::new(1, None, true, 1);
    let mut identities = [TEMPLATE; MANY_KEYED];
    let mut index = 0;
    while index < MANY_KEYED {
        let id = index as u32 + 1;
        let identity = BlockIdentity::new(id, None, true, id as u64);
        identities[index] = if id <= logged {
            identity.with_keyed_placement(KeyedPlacement::Log)
        } else {
            identity
        };
        index += 1;
    }
    identities
}
static NONE_LOGGED: [BlockIdentity; MANY_KEYED] = many_keyed_identities(0);
static ONE_LOGGED: [BlockIdentity; MANY_KEYED] = many_keyed_identities(1);
static ALL_LOGGED: [BlockIdentity; MANY_KEYED] = many_keyed_identities(65);

#[test]
fn only_blocks_in_keyed_storage_count_toward_its_64_types() -> varlit::Result<()> {
    let spec = |identities: &'static [BlockIdentity]| {
        FormatSpec::builder()
            .magic(b"MANYKPKP")
            .version(1)
            .blocks(&MANY_KEYED_BLOCKS)
            .block_identities(identities)
            .keyed_storage(KeyedStorage::IN_PLACE)
            .build()
    };
    invalid(
        spec(&NONE_LOGGED),
        "keyed storage holds at most 64 keyed block types",
    );
    spec(&ONE_LOGGED)?;
    spec(&ALL_LOGGED)?;
    Ok(())
}

// With a matrix: keyed storage shares the matrix's ring, and a keyed block
// in the log is appended beside both.
varlit_format! {
    pub format Grid {
        magic: b"GRIDKPKP";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) {
                rho: f64,
            }
            variable Particles(id = 2, key = [cell]) { cell: u64, xs: Vec<f32>, }
            variable Step(id = 3, key = [cell], keyed_storage = log) { cell: u64, at: u64, }
        }
    }
}

#[test]
fn both_placements_live_beside_a_matrix() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grid.varlit");
    let dims = MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    {
        let mut writer = Grid::spec().create_writer_with_dims(&path, dims)?;
        for at in 0..3u64 {
            for cell in 0..64u64 {
                writer.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: at as f64 })?;
                writer.put_keyed(&Particles {
                    cell,
                    xs: vec![at as f32; (cell % 5) as usize],
                })?;
                writer.push_keyed(&Step { cell, at })?;
            }
            writer.sync()?;
        }
    }
    let reader = Grid::spec().open_reader(&path)?;
    let mut field = Field::empty();
    reader.read_matrix_cell(MatrixKey::new(63, 0), &mut field)?;
    assert_eq!(field.rho, 2.0);
    let mut list = Particles::empty();
    assert!(reader.get_keyed(&63, &mut list)?);
    assert_eq!(list.xs, vec![2.0; 3]);
    assert_eq!(reader.keyed_storage_stats()?.keys, 64);
    let steps = reader.keyed_blocks::<Step>()?;
    assert_eq!(steps.len(), 64);
    let mut step = Step::empty();
    assert!(steps.get(&63, &mut step)?);
    assert_eq!(step.at, 2);
    let mut entries = Vec::new();
    reader.block_entries_into::<Step>(&mut entries)?;
    assert_eq!(entries.len(), 3 * 64);
    Ok(())
}
