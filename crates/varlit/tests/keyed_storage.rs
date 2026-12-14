//! Bounded keyed storage on native files: a key has one record, updated in
//! place, and the file follows the live data rather than the number of
//! updates (the growth the advisory describes).

#![allow(deprecated)] // exercises the deprecated stream handles

// The test formats declare `integrity: crc32`.

use varlit::*;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "id")]
struct Account {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable", key = "name")]
struct Setting {
    #[varlit(field_id = 1)]
    name: String,
    #[varlit(field_id = 2)]
    value: u64,
}

varlit_format! { struct Format {
    magic: b"KEYSTORE"; version: 1; endian: little; integrity: crc32; blocks: [Account, Setting];
} }

fn spec() -> FormatSpec {
    Format::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_ring_bytes(1 << 20)
}

fn account(id: u64, len: usize, fill: u64) -> Account {
    Account {
        id,
        bytes: (0..len)
            .map(|index| (fill as usize ^ index) as u8)
            .collect(),
    }
}

fn get_account(file: &VarlitFile, id: u64) -> Option<Account> {
    let mut out = Account {
        id: 0,
        bytes: Vec::new(),
    };
    file.get_keyed::<Account>(&id, &mut out)
        .unwrap()
        .then_some(out)
}

fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[test]
fn puts_gets_and_removes_survive_reopen() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("keyed.varlit");
    {
        let mut file = VarlitFile::create(spec(), &path)?;
        for id in 0..500 {
            file.put_keyed(&account(id, 40 + id as usize % 300, id))?;
        }
        file.put_keyed(&Setting {
            name: "limit".into(),
            value: 7,
        })?;
        assert!(file.remove_keyed::<Account>(&3)?);
        assert!(!file.remove_keyed::<Account>(&3)?);
        // The writer sees its own changes before they are published.
        assert_eq!(get_account(&file, 4), Some(account(4, 44, 4)));
        assert_eq!(get_account(&file, 3), None);
        file.sync()?;
    }
    let file = VarlitFile::open(spec(), &path)?;
    for id in 0..500 {
        let expected = (id != 3).then(|| account(id, 40 + id as usize % 300, id));
        assert_eq!(get_account(&file, id), expected, "account {id}");
    }
    let mut setting = Setting {
        name: String::new(),
        value: 0,
    };
    assert!(file.get_keyed::<Setting>(&"limit".to_string(), &mut setting)?);
    assert_eq!(setting.value, 7);
    assert_eq!(file.keyed_storage_stats()?.keys, 500);
    Ok(())
}

#[test]
fn unsynced_changes_are_not_published() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("unsynced.varlit");
    {
        let mut file = VarlitFile::create(spec(), &path)?;
        file.put_keyed(&account(1, 10, 1))?;
        file.sync()?;
        file.put_keyed(&account(1, 20, 2))?;
        file.put_keyed(&account(2, 20, 2))?;
        // Dropped without a sync.
    }
    let file = VarlitFile::open_readonly(spec(), &path)?;
    assert_eq!(get_account(&file, 1), Some(account(1, 10, 1)));
    assert_eq!(get_account(&file, 2), None);
    Ok(())
}

#[test]
fn a_reader_keeps_its_generation_until_it_follows() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("reader.varlit");
    let mut writer = VarlitFile::create(spec(), &path)?;
    writer.put_keyed(&account(1, 10, 1))?;
    writer.sync()?;
    let mut reader = VarlitFile::open_readonly(spec(), &path)?;
    assert_eq!(get_account(&reader, 1), Some(account(1, 10, 1)));
    writer.put_keyed(&account(1, 30, 9))?;
    writer.sync()?;
    assert_eq!(get_account(&reader, 1), Some(account(1, 10, 1)));
    reader.follow()?;
    assert_eq!(get_account(&reader, 1), Some(account(1, 30, 9)));
    Ok(())
}

/// The advisory's workload, on a real file: every key updated round after
/// round with values of changing size. Before bounded keyed storage the file
/// grew by a round's data every round; now it settles and stays there.
#[test]
fn repeated_updates_do_not_grow_the_file() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("updates.varlit");
    let mut file = VarlitFile::create(spec(), &path)?;
    let mut state = 11u64;
    let keys = 2000u64;
    let rounds = 60u64;
    let mut settled = 0;
    for round in 0..rounds {
        for id in 0..keys {
            let len = 64 + (random(&mut state) % 2000) as usize;
            file.put_keyed(&account(id, len, round))?;
        }
        file.sync()?;
        if round == 20 {
            settled = std::fs::metadata(&path)?.len();
        }
    }
    let stats = file.keyed_storage_stats()?;
    let len = std::fs::metadata(&path)?.len();
    // One more heap block (a 1 MiB record, with the room that aligns its
    // pages and its framing) may still be taken while the tree settles;
    // nothing past that.
    assert!(
        len <= settled + (1 << 20) + 8192,
        "the file grew from {settled} to {len} bytes between rounds 20 and {rounds}: {stats:?}"
    );
    // Forty more rounds of about `live` bytes each wrote 40 times the live
    // data; the file holds it once, in pages a B-tree keeps at least half
    // full, plus the pages freed and not yet taken again, the ring, and the
    // regions that stage a publication larger than the ring (every page
    // rewritten each round here): a constant multiple of the live data.
    assert!(
        len < 12 * stats.live_bytes,
        "file {len} bytes for {} live: {stats:?}",
        stats.live_bytes
    );
    for id in (0..keys).step_by(97) {
        assert!(get_account(&file, id).is_some());
    }
    Ok(())
}

#[test]
fn formats_without_keyed_storage_refuse_keyed_calls() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("plain.varlit");
    let mut file = VarlitFile::create(Format::spec(), &path)?;
    assert!(matches!(
        file.put_keyed(&account(1, 1, 1)),
        Err(Error::InvalidFormatSpec(_))
    ));
    Ok(())
}

#[test]
fn keyed_storage_is_part_of_the_schema() {
    assert_ne!(
        spec().computed_schema_hash(),
        Format::spec().computed_schema_hash()
    );
    assert!(
        Format::spec()
            .with_keyed_storage(KeyedStorage::IN_PLACE.with_free_space_percent(9))
            .validate()
            .is_err()
    );
    assert!(
        Format::spec()
            .with_index_policy(IndexPolicy::KeyedOffsetChain)
            .with_keyed_storage(KeyedStorage::IN_PLACE)
            .validate()
            .is_err()
    );
}

varlit_format! {
    pub format Profiles {
        magic: b"PROFILES";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        keyed_storage: in_place(free_space = 3%);
        blocks {
            variable Profile(id = 1, key = [user]) { user: String, bio: String, }
            fixed Visit(id = 2) { at: u64, }
        }
    }
}

#[test]
fn the_declaration_generates_put_get_and_remove() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("profiles.varlit");
    assert_eq!(
        Profiles::spec().keyed_storage(),
        Some(KeyedStorage::IN_PLACE.with_free_space_percent(3))
    );
    let mut writer = Profiles::create_writer(&path)?;
    writer.put_profile(&Profile {
        user: "ada".into(),
        bio: "first".into(),
    })?;
    writer.put_profile(&Profile {
        user: "ada".into(),
        bio: "second, longer than the first".into(),
    })?;
    // Unkeyed blocks still append to the log.
    writer.push_visit(&Visit { at: 1 })?;
    let mut out = Profile::empty();
    assert!(writer.get_profile(&"ada".to_string(), &mut out)?);
    assert_eq!(out.bio, "second, longer than the first");
    assert!(writer.remove_profile(&"ada".to_string())?);
    writer.put_profile_many(&[
        Profile {
            user: "bob".into(),
            bio: "b".into(),
        },
        Profile {
            user: "cy".into(),
            bio: "c".into(),
        },
    ])?;
    assert_eq!(
        writer.remove_profile_many(&["cy".to_string(), "dee".to_string()])?,
        1
    );
    writer.sync()?;
    drop(writer);
    let reader = Profiles::open_reader(&path)?;
    assert!(!reader.get_profile(&"ada".to_string(), &mut out)?);
    assert!(reader.get_profile(&"bob".to_string(), &mut out)?);
    assert_eq!(out.bio, "b");
    Ok(())
}

#[test]
fn keyed_blocks_of_an_in_place_format_cannot_be_appended_to_the_log() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("mixed.varlit");
    let mut file = VarlitFile::create(spec(), &path)?;
    assert!(matches!(
        file.push_info(&account(1, 1, 1)),
        Err(Error::KeyedStorageRequiresPut { block_id: 1 })
    ));
    assert!(matches!(
        file.delete::<Account>(&1),
        Err(Error::KeyedStorageRequiresPut { block_id: 1 })
    ));
    Ok(())
}

varlit_format! {
    pub format Cells {
        magic: b"KEYCELLS";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        keyed_storage: in_place;
        blocks {
            fixed Cell(id = 1, key = [row, col]) { row: u32, value: u64, col: u16, }
        }
    }
}

#[test]
fn key_fields_are_stored_once_and_come_back_from_the_key() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cells.varlit");
    let mut writer = Cells::create_writer(&path)?;
    for row in 0..100u32 {
        for col in 0..10u16 {
            writer.put_cell(&Cell {
                row,
                value: u64::from(row) * 1000 + u64::from(col),
                col,
            })?;
        }
    }
    writer.sync()?;
    // A record is its key (row, col: 6 bytes; the block type is the tree's
    // first branch, not part of the key) and its value (the one field that
    // is not a key field: 8 bytes), the key fields not repeated in the value.
    let stats = writer.inner().file().keyed_storage_stats()?;
    assert_eq!(stats.keys, 1000);
    assert_eq!(stats.live_bytes, 1000 * (4 + 2 + 8));
    drop(writer);
    let reader = Cells::open_reader(&path)?;
    let mut out = Cell::empty();
    for (row, col) in [(0u32, 0u16), (7, 3), (99, 9)] {
        assert!(reader.get_cell(&(row, col), &mut out)?);
        assert_eq!(
            out,
            Cell {
                row,
                value: u64::from(row) * 1000 + u64::from(col),
                col,
            }
        );
    }
    assert!(!reader.get_cell(&(100, 0), &mut out)?);
    Ok(())
}

fn collect(rows: &mut Vec<(u32, u16, u64)>) -> impl FnMut(&Cell) -> varlit::Result<bool> + '_ {
    move |cell| {
        rows.push((cell.row, cell.col, cell.value));
        Ok(true)
    }
}

#[test]
fn range_reads_visit_keys_in_order_on_writers_and_readers() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cells.varlit");
    let mut writer = Cells::create_writer(&path)?;
    // Put out of order: the tree keeps key order.
    for row in (0..300u32).rev() {
        for col in [3u16, 0, 2, 1] {
            writer.put_cell(&Cell {
                row,
                value: u64::from(row) * 10 + u64::from(col),
                col,
            })?;
        }
    }
    assert!(writer.remove_cell(&(150, 2))?);
    let mut out = Cell::empty();
    let mut rows = Vec::new();
    let visited = writer.range_cell((7, 0)..=(7, 3), &mut out, &mut collect(&mut rows))?;
    assert_eq!(visited, 4);
    assert_eq!(
        rows,
        (0..4u16)
            .map(|c| (7, c, 70 + u64::from(c)))
            .collect::<Vec<_>>()
    );
    writer.sync()?;
    drop(writer);

    let reader = Cells::open_reader(&path)?;
    let mut rows = Vec::new();
    reader.range_cell((149, 3)..(151, 0), &mut out, &mut collect(&mut rows))?;
    assert_eq!(
        rows,
        [
            (149, 3, 1493),
            (150, 0, 1500),
            (150, 1, 1501),
            (150, 3, 1503)
        ]
    );
    let mut rows = Vec::new();
    let all = reader.range_cell(.., &mut out, &mut collect(&mut rows))?;
    assert_eq!(all, 300 * 4 - 1);
    assert!(
        rows.windows(2)
            .all(|pair| (pair[0].0, pair[0].1) < (pair[1].0, pair[1].1))
    );
    let mut rows = Vec::new();
    reader.range_cell(
        (
            std::ops::Bound::Excluded((298, 3)),
            std::ops::Bound::Unbounded,
        ),
        &mut out,
        &mut collect(&mut rows),
    )?;
    assert_eq!(rows.first(), Some(&(299, 0, 2990)));
    assert_eq!(rows.len(), 4);
    // Stopping early.
    let mut seen = 0;
    let visited = reader.range_cell(.., &mut out, &mut |_| {
        seen += 1;
        Ok(seen < 3)
    })?;
    assert_eq!((visited, seen), (3, 3));
    // Reading the same handle's keyed storage from the callback is refused.
    let mut inner = Cell::empty();
    let refused = reader.range_cell(.., &mut out, &mut |_| {
        reader.get_cell(&(1, 1), &mut inner)?;
        Ok(false)
    });
    assert!(matches!(refused, Err(varlit::Error::KeyedStorageBusy)));
    Ok(())
}

// Operations that do not know about the keyed-storage heap must refuse a
// keyed-storage format instead of working around it. Before these refusals,
// a stream writer produced a file whose keyed storage could not be opened,
// keyed merge and compaction reported success with an empty output, and the
// copying rewrites failed with an unrelated checksum error.

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "fixed")]
struct Note {
    n: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "variable")]
struct AccountOp {
    #[varlit(field_id = 1)]
    fill: u8,
}

impl VarlitMerge for Account {
    type Op = AccountOp;
    fn apply_op(&mut self, op: AccountOp) -> varlit::Result<()> {
        self.bytes.fill(op.fill);
        Ok(())
    }
}

varlit_format! { struct MaintenanceFormat {
    magic: b"KEYMAINT"; version: 1; endian: little; integrity: crc32;
    blocks: [Account, Note, AccountOp];
} }

fn maintenance_spec(record_footer: bool) -> FormatSpec {
    let spec = MaintenanceFormat::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_ring_bytes(1 << 20);
    if record_footer {
        spec.with_commit_policy(CommitPolicy::RecordFooter)
            .with_liveness_policy(LivenessPolicy::FooterFlags)
    } else {
        spec
    }
}

fn maintenance_file(spec: FormatSpec, path: &std::path::Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(spec, path)?;
    for id in 0..200 {
        file.put_keyed(&account(id, 40 + id as usize % 100, id))?;
    }
    for n in 0..4 {
        file.push(&Note { n })?;
    }
    file.sync().map(|_| ())
}

fn all_accounts_intact(spec: FormatSpec, path: &std::path::Path) -> varlit::Result<()> {
    let file = VarlitFile::open_readonly(spec, path)?;
    for id in 0..200 {
        assert_eq!(
            get_account(&file, id),
            Some(account(id, 40 + id as usize % 100, id))
        );
    }
    Ok(())
}

fn refused_for_keyed_storage<T: std::fmt::Debug>(result: varlit::Result<T>) {
    match result {
        Err(varlit::Error::InvalidFormatSpec(message)) => {
            assert!(message.contains("keyed storage"), "{message}");
        }
        other => panic!("expected a keyed-storage refusal, got {other:?}"),
    }
}

#[test]
fn stream_handles_refuse_a_keyed_storage_format() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stream.varlit");
    let refused =
        VarlitStreamWriter::create(maintenance_spec(false), &path, StreamOptions::default());
    assert!(matches!(refused, Err(varlit::Error::StreamingUnsupported)));
    assert!(!path.exists(), "a refused create leaves no file behind");

    maintenance_file(maintenance_spec(false), &path)?;
    let refused =
        VarlitStreamReader::open(maintenance_spec(false), &path, StreamOptions::default());
    assert!(matches!(refused, Err(varlit::Error::StreamingUnsupported)));
    all_accounts_intact(maintenance_spec(false), &path)
}

#[test]
fn keyed_merge_and_compaction_refuse_a_keyed_storage_format() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let spec = maintenance_spec(false);
    let (base, delta) = (dir.path().join("base"), dir.path().join("delta"));
    maintenance_file(spec, &base)?;
    maintenance_file(spec, &delta)?;
    let merged = dir.path().join("merged");
    refused_for_keyed_storage(merge_keyed_files::<Account, _>(
        spec,
        base.as_path(),
        &[delta.as_path()],
        merged.as_path(),
    ));
    let compacted = dir.path().join("compacted");
    refused_for_keyed_storage(compact_keyed_file::<Account, _>(
        spec,
        base.as_path(),
        compacted.as_path(),
    ));
    refused_for_keyed_storage(compact_keyed_files::<Account, _>(
        spec,
        base.as_path(),
        &[delta.as_path()],
        compacted.as_path(),
    ));
    assert!(
        !merged.exists() && !compacted.exists(),
        "no empty output is published"
    );
    all_accounts_intact(spec, &base)
}

#[test]
fn copying_rewrites_refuse_a_keyed_storage_format() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;

    // Record-footer formats: defragment and replace_block.
    let spec = maintenance_spec(true);
    let path = dir.path().join("footer.varlit");
    maintenance_file(spec, &path)?;
    {
        let mut file = VarlitFile::open(spec, &path)?;
        refused_for_keyed_storage(file.defragment());
        refused_for_keyed_storage(file.replace_block(0, &Note { n: 9 }));
    }
    all_accounts_intact(spec, &path)?;

    // Plain formats: the copying rewrite is refused; an equal-size in-place
    // replacement of an ordinary block does not move keyed pages and works.
    let spec = maintenance_spec(false);
    let path = dir.path().join("plain.varlit");
    maintenance_file(spec, &path)?;
    {
        let mut file = VarlitFile::open(spec, &path)?;
        refused_for_keyed_storage(file.replace_rewrite(0, &Note { n: 9 }));
        file.replace_fixed(1, &Note { n: 10 })?;
        file.sync()?;
    }
    all_accounts_intact(spec, &path)
}

#[test]
fn a_batch_stores_what_the_same_puts_one_by_one_store() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let one = dir.path().join("one.varlit");
    let many = dir.path().join("many.varlit");
    let mut state = 7u64;
    let rounds: Vec<Vec<Account>> = (0..6)
        .map(|round| {
            (0..400)
                .map(|_| {
                    let id = random(&mut state) % 600;
                    // Values from a few bytes to several overflow pages.
                    let len = (random(&mut state) % 9000) as usize;
                    account(id, len, round * 1000 + id)
                })
                .collect()
        })
        .collect();
    let removals: Vec<u64> = (0..600).step_by(7).collect();
    let mut by_one = VarlitFile::create(spec(), &one)?;
    let mut by_many = VarlitFile::create(spec(), &many)?;
    let mut removed_one = 0;
    for (n, round) in rounds.iter().enumerate() {
        for value in round {
            by_one.put_keyed(value)?;
        }
        by_many.put_keyed_many(round)?;
        if n == 3 {
            for id in &removals {
                removed_one += u64::from(by_one.remove_keyed::<Account>(id)?);
            }
            assert_eq!(
                by_many.remove_keyed_many::<Account>(&removals)?,
                removed_one
            );
        }
        by_one.sync()?;
        by_many.sync()?;
    }
    drop(by_one);
    drop(by_many);
    let by_one = VarlitFile::open_readonly(spec(), &one)?;
    let by_many = VarlitFile::open_readonly(spec(), &many)?;
    for id in 0..600 {
        assert_eq!(
            get_account(&by_many, id),
            get_account(&by_one, id),
            "key {id}"
        );
    }
    // A key given twice in one batch keeps its later value.
    let mut file = VarlitFile::open(spec(), &many)?;
    file.put_keyed_many(&[account(1, 10, 1), account(1, 20, 2)])?;
    assert_eq!(get_account(&file, 1), Some(account(1, 20, 2)));
    Ok(())
}

#[test]
fn a_batch_with_a_block_over_the_limits_stores_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("limited.varlit");
    let spec =
        spec().with_resource_limits(ResourceLimits::MISSING.with_max_logical_payload_len(2 << 20));
    let mut file = VarlitFile::create(spec, &path)?;
    file.put_keyed(&account(1, 10, 1))?;
    let batch = [account(1, 30, 2), account(2, 30, 2), account(3, 3 << 20, 3)];
    assert!(matches!(
        file.put_keyed_many(&batch),
        Err(varlit::Error::LimitExceeded { .. })
    ));
    assert_eq!(get_account(&file, 1), Some(account(1, 10, 1)));
    assert_eq!(get_account(&file, 2), None);
    Ok(())
}

/// A format whose batches are put in key order `order` blocks at a time.
fn ordered_spec(order: u32) -> FormatSpec {
    Format::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE.with_batch_order(order))
        .with_ring_bytes(1 << 20)
}

fn setting(name: &str, value: u64) -> Setting {
    Setting {
        name: name.into(),
        value,
    }
}

fn get_setting(file: &VarlitFile, name: &str) -> Option<u64> {
    let mut out = setting("", 0);
    file.get_keyed::<Setting>(&name.to_owned(), &mut out)
        .unwrap()
        .then_some(out.value)
}

/// One step of a batch-order case: a batch of puts (key, value length,
/// value seed), of setting puts sharing long name prefixes, or of removes.
#[derive(Clone, Debug)]
enum BatchOp {
    Put(Vec<(u64, usize, u64)>),
    Settings(Vec<(u8, u64)>),
    Remove(Vec<u64>),
}

/// Names longer than 12 bytes that share their first 12 bytes (the length
/// prefix and the start), so only the place in the batch orders them.
fn setting_name(n: u8) -> String {
    format!(
        "shared-prefix-{}",
        "x".repeat(usize::from(n % 4)) + &n.to_string()
    )
}

fn batch_op() -> impl proptest::strategy::Strategy<Value = BatchOp> {
    use proptest::prelude::*;
    prop_oneof![
        4 => proptest::collection::vec((0u64..40, prop_oneof![0usize..64, 1000usize..3000], any::<u64>()), 0..24)
            .prop_map(BatchOp::Put),
        1 => proptest::collection::vec((0u8..12, any::<u64>()), 0..12).prop_map(BatchOp::Settings),
        1 => proptest::collection::vec(0u64..40, 0..12).prop_map(BatchOp::Remove),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(32))]

    /// Batches put and removed in key order, a chunk of 1, 2, 3 or 7 at a
    /// time (or in the order given), store and remove what the same puts
    /// and removes made one at a time do: keys repeated inside a chunk and
    /// across a chunk's boundary keep their later value, keys sharing their
    /// first 12 bytes keep theirs, values longer than a leaf (kept in
    /// overflow pages) included, and a batch removes as many as the removes
    /// one by one find.
    #[test]
    fn ordered_batches_store_what_single_puts_store(
        order in proptest::sample::select(vec![0u32, 1, 2, 3, 7]),
        ops in proptest::collection::vec(batch_op(), 1..6),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut by_one = VarlitFile::create(spec(), dir.path().join("one")).unwrap();
        let mut by_batch = VarlitFile::create(ordered_spec(order), dir.path().join("batch")).unwrap();
        for (n, op) in ops.iter().enumerate() {
            match op {
                BatchOp::Put(puts) => {
                    let blocks: Vec<Account> =
                        puts.iter().map(|(id, len, fill)| account(*id, *len, *fill)).collect();
                    for block in &blocks {
                        by_one.put_keyed(block).unwrap();
                    }
                    by_batch.put_keyed_many(&blocks).unwrap();
                }
                BatchOp::Settings(puts) => {
                    let blocks: Vec<Setting> =
                        puts.iter().map(|(n, value)| setting(&setting_name(*n), *value)).collect();
                    for block in &blocks {
                        by_one.put_keyed(block).unwrap();
                    }
                    by_batch.put_keyed_many(&blocks).unwrap();
                }
                BatchOp::Remove(ids) => {
                    let mut removed = 0;
                    for id in ids {
                        removed += u64::from(by_one.remove_keyed::<Account>(id).unwrap());
                    }
                    proptest::prop_assert_eq!(
                        by_batch.remove_keyed_many::<Account>(ids).unwrap(),
                        removed
                    );
                }
            }
            if n % 2 == 1 {
                by_one.sync().unwrap();
                by_batch.sync().unwrap();
            }
        }
        for id in 0..40 {
            proptest::prop_assert_eq!(get_account(&by_batch, id), get_account(&by_one, id), "key {}", id);
        }
        for n in 0..12 {
            let name = setting_name(n);
            proptest::prop_assert_eq!(get_setting(&by_batch, &name), get_setting(&by_one, &name));
        }
        proptest::prop_assert_eq!(
            by_batch.keyed_storage_stats().unwrap().keys,
            by_one.keyed_storage_stats().unwrap().keys
        );
        by_batch.sync().unwrap();
        drop(by_batch);
        let reopened = VarlitFile::open_readonly(ordered_spec(order), dir.path().join("batch")).unwrap();
        for id in 0..40 {
            proptest::prop_assert_eq!(get_account(&reopened, id), get_account(&by_one, id), "key {}", id);
        }
    }
}

/// A key repeated on both sides of a chunk's boundary, and inside one
/// chunk out of key order, keeps the value given last in the batch.
#[test]
fn a_key_repeated_across_chunks_keeps_its_last_value() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = VarlitFile::create(ordered_spec(3), dir.path().join("k3"))?;
    // Chunks: [9, 5, 9] [5, 1, 9] [5].
    let batch = [
        account(9, 10, 1),
        account(5, 2000, 2),
        account(9, 20, 3),
        account(5, 30, 4),
        account(1, 40, 5),
        account(9, 1500, 6),
        account(5, 50, 7),
    ];
    file.put_keyed_many(&batch)?;
    assert_eq!(get_account(&file, 9), Some(account(9, 1500, 6)));
    assert_eq!(get_account(&file, 5), Some(account(5, 50, 7)));
    assert_eq!(get_account(&file, 1), Some(account(1, 40, 5)));
    assert_eq!(file.remove_keyed_many::<Account>(&[9, 5, 9, 1, 5, 2])?, 3);
    assert_eq!(file.keyed_storage_stats()?.keys, 0);
    Ok(())
}

/// A batch whose only bad block is in its last chunk stores nothing: every
/// block is checked before the first chunk is stored.
#[test]
fn a_bad_block_in_the_last_chunk_stores_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let spec = ordered_spec(3)
        .with_resource_limits(ResourceLimits::MISSING.with_max_logical_payload_len(2 << 20));
    let mut file = VarlitFile::create(spec, dir.path().join("limited"))?;
    file.put_keyed(&account(1, 10, 1))?;
    let mut batch: Vec<Account> = (0..7).map(|id| account(id, 30, 9)).collect();
    batch.push(account(8, 3 << 20, 9));
    assert!(matches!(
        file.put_keyed_many(&batch),
        Err(varlit::Error::LimitExceeded { .. })
    ));
    assert_eq!(get_account(&file, 1), Some(account(1, 10, 1)));
    for id in [0, 2, 6, 8] {
        assert_eq!(get_account(&file, id), None, "key {id}");
    }
    assert_eq!(file.keyed_storage_stats()?.keys, 1);
    Ok(())
}

/// A batch order beyond the most is refused when the format is checked.
#[test]
fn a_batch_order_beyond_the_most_is_refused() {
    assert!(
        ordered_spec(KeyedStorage::MAX_BATCH_ORDER)
            .validate()
            .is_ok()
    );
    assert!(matches!(
        ordered_spec(KeyedStorage::MAX_BATCH_ORDER + 1).validate(),
        Err(varlit::Error::InvalidFormatSpec(_))
    ));
    assert_eq!(
        KeyedStorage::IN_PLACE.batch_order(),
        KeyedStorage::DEFAULT_BATCH_ORDER
    );
}

/// An I/O failure part way through a batch, at any of its writes, leaves a
/// file that opens and in which every key holds its old value or its new
/// one.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_batch_that_fails_part_way_leaves_old_or_new_values() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let keys = 300u64;
    let old = |id: u64| account(id, if id.is_multiple_of(5) { 2000 } else { 40 }, id);
    // 1.2 MB in all, past the 1 MiB change budget: a round ends and is
    // published part way through the batch.
    let new = |id: u64| account(id, 4000, id + 7);
    let spec = || {
        Format::spec()
            .with_keyed_storage(
                KeyedStorage::IN_PLACE
                    .with_batch_order(16)
                    .with_change_budget(1 << 20),
            )
            .with_ring_bytes(1 << 20)
    };
    let template = dir.path().join("template");
    {
        let mut file = VarlitFile::create(spec(), &template)?;
        let blocks: Vec<Account> = (0..keys).map(old).collect();
        file.put_keyed_many(&blocks)?;
        file.sync()?;
    }
    let bytes = std::fs::read(&template)?;
    // Reversed, so every chunk is sorted.
    let batch: Vec<Account> = (0..keys).rev().map(new).collect();
    let (mut failures, mut mixed) = (0, 0);
    let mut after = 0;
    loop {
        let path = dir.path().join(format!("fail-{after}"));
        std::fs::write(&path, &bytes)?;
        let stored = {
            let mut file = VarlitFile::open(spec(), &path)?;
            VarlitFile::inject_in_place_write_failure(Some(after));
            let result = file.put_keyed_many(&batch);
            VarlitFile::inject_in_place_write_failure(None);
            result.is_ok()
        };
        let file = VarlitFile::open_readonly(spec(), &path)?;
        let mut new_values = 0;
        for id in 0..keys {
            let got = get_account(&file, id);
            assert!(
                got == Some(old(id)) || got == Some(new(id)),
                "after {after} writes, key {id}: {got:?}"
            );
            new_values += u64::from(got == Some(new(id)));
        }
        drop(file);
        std::fs::remove_file(&path)?;
        if stored {
            break;
        }
        failures += 1;
        mixed += u32::from(new_values > 0 && new_values < keys);
        after += 3;
        assert!(after < 100_000, "the batch never completed");
    }
    // Failures all through the batch, some after a round of it was
    // published.
    assert!(
        failures > 20 && mixed > 0,
        "{failures} failed, {mixed} mixed"
    );
    Ok(())
}

/// A copy of the file at `path` with the byte at `at` changed by `flip`,
/// written to `to`.
fn damaged_copy(bytes: &[u8], at: usize, flip: u8, to: &std::path::Path) -> std::io::Result<()> {
    let mut bytes = bytes.to_vec();
    bytes[at] ^= flip;
    std::fs::write(to, bytes)
}

/// Every key's read from the file at `path`: errors, and keys read back
/// with a value other than `expected`'s.
fn read_back(
    spec: FormatSpec,
    path: &std::path::Path,
    keys: u64,
    expected: &dyn Fn(u64) -> Account,
) -> (u64, u64) {
    let Ok(file) = VarlitFile::open_readonly(spec, path) else {
        return (keys, 0);
    };
    let (mut errors, mut wrong) = (0, 0);
    let mut out = Account {
        id: 0,
        bytes: Vec::new(),
    };
    for id in 0..keys {
        match file.get_keyed::<Account>(&id, &mut out) {
            Ok(true) if out == expected(id) => {}
            Ok(_) => wrong += 1,
            Err(_) => errors += 1,
        }
    }
    (errors, wrong)
}

/// A file declared with `integrity: crc32` and written through the public
/// API, then one bit of a page in place flipped: a reader that checks data
/// reports the page as damaged and never returns another value, for a
/// leaf, an interior page or an overflow page; a reader of the same file
/// trusted (`ReadValidation::TRUSTED`) reads it without an error, the
/// flipped value byte included.
#[test]
fn a_damaged_page_is_an_error_unless_the_file_is_trusted() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pages.varlit");
    let keys = 400u64;
    let expected = |id: u64| account(id, if id.is_multiple_of(2) { 3000 } else { 60 }, id);
    {
        let mut file = VarlitFile::create(spec(), &path)?;
        for id in 0..keys {
            file.put_keyed(&expected(id))?;
            if id % 50 == 49 {
                file.sync()?;
            }
        }
        file.sync()?;
        // Rewrites of other keys, past every key checked, with the same
        // short values: no tree shape changes, and they fill the ring (grown
        // to its most) until checkpoints put the checked keys' pages, the
        // root included, in place.
        for _ in 0..400 {
            for id in 10_000..10_200 {
                file.put_keyed(&account(id, 60, 0))?;
            }
            file.sync()?;
        }
    }
    let bytes = std::fs::read(&path)?;
    let trusted = spec()
        .with_resource_limits(ReadLimits::STANDARD.with_read_validation(ReadValidation::TRUSTED));
    let damaged = dir.path().join("damaged.varlit");
    for (magic, offsets) in [
        (b"VKLF", &[20usize, 28, 40, 4095][..]),
        (b"VKIN", &[20, 28, 40, 4095][..]),
        (b"VKOV", &[20, 32, 40, 2048, 4095][..]),
    ] {
        // Pages whose newest copy is in place (not still in the ring): a
        // checked reader reports the flip.
        let mut reported = 0;
        for page in (0..bytes.len() - 4096).step_by(4096) {
            if &bytes[page + 16..page + 20] != magic {
                continue;
            }
            for &offset in offsets {
                damaged_copy(&bytes, page + offset, 1, &damaged)?;
                let (errors, wrong) = read_back(spec(), &damaged, keys, &expected);
                assert_eq!(
                    wrong, 0,
                    "{magic:?} page {page} byte {offset}: a wrong value"
                );
                if errors > 0 {
                    reported += 1;
                }
            }
            if reported > 0 {
                break;
            }
        }
        assert!(
            reported > 0,
            "no {magic:?} page in place reported its damage"
        );
    }
    // A flipped data byte of an overflow page in place: an error when
    // checked, the flipped value with no error when trusted.
    let mut trusted_reads = 0;
    for page in (0..bytes.len() - 4096).step_by(4096) {
        if &bytes[page + 16..page + 20] != b"VKOV" {
            continue;
        }
        damaged_copy(&bytes, page + 2048, 1, &damaged)?;
        let (errors, _) = read_back(spec(), &damaged, keys, &expected);
        if errors == 0 {
            continue;
        }
        assert_eq!(read_back(trusted, &damaged, keys, &expected), (0, 1));
        trusted_reads += 1;
        break;
    }
    assert_eq!(trusted_reads, 1, "no overflow page in place to damage");
    Ok(())
}

#[test]
fn every_handle_reports_keyed_storage_stats() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stats.varlit");
    let mut writer = Profiles::create_writer(&path)?;
    for user in ["ada", "grace", "edsger"] {
        writer.put_profile(&Profile {
            user: user.into(),
            bio: "bio".into(),
        })?;
    }
    writer.sync()?;
    // The generated writer, the `VarlitWriter` it wraps and the file all
    // report the same statistics.
    let generated = writer.keyed_storage_stats()?;
    assert_eq!(generated.keys, 3);
    assert_eq!(writer.inner().keyed_storage_stats()?, generated);
    assert_eq!(writer.inner().file().keyed_storage_stats()?, generated);
    drop(writer);

    let reader = Profiles::open_reader(&path)?;
    let generated = reader.keyed_storage_stats()?;
    assert_eq!(generated.keys, 3);
    assert_eq!(reader.inner().keyed_storage_stats()?, generated);
    assert_eq!(reader.inner().file().keyed_storage_stats()?, generated);
    let plain = VarlitReader::open(Profiles::spec(), &path)?;
    assert_eq!(plain.keyed_storage_stats()?.keys, 3);

    // A format without keyed storage has none to report, through any handle.
    let unkeyed = dir.path().join("unkeyed.varlit");
    let mut writer = VarlitWriter::create(Format::spec(), &unkeyed)?;
    assert!(matches!(
        writer.keyed_storage_stats(),
        Err(Error::InvalidFormatSpec(_))
    ));
    writer.sync()?;
    drop(writer);
    assert!(matches!(
        VarlitReader::open(Format::spec(), &unkeyed)?.keyed_storage_stats(),
        Err(Error::InvalidFormatSpec(_))
    ));
    Ok(())
}

#[test]
fn generated_from_inner_accepts_its_own_spec_and_refuses_another() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("profiles.varlit");
    let mut writer = Profiles::create_writer(&path)?;
    writer.put_profile(&Profile {
        user: "ada".into(),
        bio: "first".into(),
    })?;
    writer.sync()?;
    drop(writer);

    // The handle's spec may carry other read limits: limits are not schema.
    let limited = Profiles::spec().with_read_limits(ReadLimits::STANDARD);
    let reader = ProfilesReader::from_inner(limited.open_reader(&path)?)?;
    let mut out = Profile::empty();
    assert!(reader.get_profile(&"ada".to_string(), &mut out)?);
    let writer = ProfilesWriter::from_inner(Profiles::spec().open_writer(&path)?)?;
    assert_eq!(writer.keyed_storage_stats()?.keys, 1);
    drop(writer);
    drop(reader);

    // Another magic is refused before anything is decoded.
    let other = dir.path().join("cells.varlit");
    Cells::create_writer(&other)?.sync()?;
    assert!(matches!(
        ProfilesReader::from_inner(Cells::spec().open_reader(&other)?),
        Err(Error::InvalidMagic)
    ));
    assert!(matches!(
        ProfilesWriter::from_inner(Cells::spec().open_writer(&other)?),
        Err(Error::InvalidMagic)
    ));

    // The same magic with another schema is refused by its computed hash.
    let renamed = Profiles::spec().with_version(2);
    let renamed_path = dir.path().join("renamed.varlit");
    VarlitWriter::create(renamed, &renamed_path)?.sync()?;
    assert!(matches!(
        ProfilesReader::from_inner(renamed.open_reader(&renamed_path)?),
        Err(Error::SchemaHashMismatch { .. })
    ));
    assert!(matches!(
        ProfilesWriter::from_inner(renamed.open_writer(&renamed_path)?),
        Err(Error::SchemaHashMismatch { .. })
    ));
    Ok(())
}

#[test]
fn the_generated_reader_lends_its_inner_handle() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("inner.varlit");
    Profiles::create_writer(&path)?.sync()?;
    let reader = Profiles::open_reader(&path)?;
    let inner: &VarlitReader = reader.inner();
    assert_eq!(inner.path(), reader.path());
    // The format declares no log storage, so a new file of it keeps its
    // log in a region, and the handle's spec says so.
    assert_eq!(inner.spec().log_storage(), varlit::LogStorage::Region);
    assert_eq!(
        inner.spec().computed_schema_hash(),
        Profiles::spec()
            .with_log_storage(varlit::LogStorage::Region)
            .computed_schema_hash()
    );
    Ok(())
}

/// A keyed file created again at the same path is the same file object,
/// emptied and rewritten: a reader opened before is told by `is_current`
/// and `follow`, and never reads the new file through the pages it cached.
#[test]
fn a_reader_is_told_its_keyed_file_was_created_again_in_place() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("recreated.varlit");
    {
        let mut file = VarlitFile::create(spec(), &path)?;
        for id in 0..200 {
            file.put_keyed(&account(id, 64, id))?;
        }
        file.sync()?;
    }
    let mut reader = VarlitFile::open_readonly(spec(), &path)?;
    assert_eq!(get_account(&reader, 5), Some(account(5, 64, 5)));
    assert!(reader.is_current()?);
    reader.follow()?;

    let mut file = VarlitFile::create(spec(), &path)?;
    for id in 0..200 {
        file.put_keyed(&account(id, 64, id + 1000))?;
    }
    file.sync()?;
    assert!(!reader.is_current()?);
    assert!(matches!(reader.follow(), Err(varlit::Error::FileRecreated)));
    let reader = reader.reopen_readonly()?;
    assert!(reader.is_current()?);
    assert_eq!(get_account(&reader, 5), Some(account(5, 64, 1005)));
    Ok(())
}

/// The spec of the tests below: a declared record payload limit of
/// `record` bytes, which readers hold keyed values to.
fn record_limited_spec(record: u64) -> FormatSpec {
    spec().with_resource_limits(ReadLimits::STANDARD.with_max_record_payload_len(record))
}

/// A value the writer accepts is one its readers can read: a value over the
/// record payload limit is refused before anything is written, alone or in
/// a batch, and everything accepted reads back on a reader.
#[test]
fn the_writer_refuses_a_value_its_readers_could_not_read() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("record-limit.varlit");
    let limit = 1u64 << 20;
    let spec = record_limited_spec(limit);
    let largest = account(5, limit as usize - 64, 5);
    {
        let mut file = VarlitFile::create(spec, &path)?;
        file.put_keyed(&account(1, 10, 1))?;
        let refused = file.put_keyed(&account(2, 3 << 20, 2));
        assert!(
            matches!(refused, Err(varlit::Error::LimitExceeded { .. })),
            "{refused:?}"
        );
        let refused =
            file.put_keyed_many(&[account(3, 10, 3), account(4, (limit + 1) as usize, 4)]);
        assert!(
            matches!(refused, Err(varlit::Error::LimitExceeded { .. })),
            "{refused:?}"
        );
        assert_eq!(get_account(&file, 2), None);
        assert_eq!(get_account(&file, 3), None);
        assert_eq!(get_account(&file, 4), None);
        file.put_keyed(&largest)?;
        file.sync()?;
    }
    let reader = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(get_account(&reader, 1), Some(account(1, 10, 1)));
    assert_eq!(get_account(&reader, 5), Some(largest));
    let mut out = account(0, 0, 0);
    assert_eq!(
        reader.range_keyed::<Account, _>(.., &mut out, &mut |_| Ok(true))?,
        2
    );
    Ok(())
}

/// Keyed storage keeps growing under a declared record payload limit: its
/// blocks stay within the limit, so puts never stop for it.
#[test]
fn keyed_storage_grows_past_a_one_mib_record_limit() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("growth.varlit");
    let spec = record_limited_spec(1 << 20);
    let count = 20_000u64;
    {
        let mut file = VarlitFile::create(spec, &path)?;
        for id in 0..count {
            file.put_keyed(&account(id, 100, id))?;
        }
        file.sync()?;
        assert!(file.keyed_storage_stats()?.heap_bytes > 2 << 20);
    }
    let reader = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(reader.keyed_storage_stats()?.keys, count);
    for id in (0..count).step_by(97).chain([count - 1]) {
        assert_eq!(
            get_account(&reader, id),
            Some(account(id, 100, id)),
            "account {id}"
        );
    }
    Ok(())
}

/// A keyed storage format with no declared ring gets one that fits its
/// record payload limit; a declared ring past the limit is refused when the
/// spec is validated, not when a file is created.
#[test]
fn the_ring_fits_the_record_limit_or_the_spec_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let limit = 1u64 << 20;
    let limits = ReadLimits::STANDARD.with_max_record_payload_len(limit);
    let default_ring = Format::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_resource_limits(limits);
    let mut file = VarlitFile::create(default_ring, dir.path().join("default-ring.varlit"))?;
    file.put_keyed(&account(1, 10, 1))?;
    file.sync()?;
    let declared = default_ring.with_ring_bytes(2 << 20);
    assert!(
        matches!(
            declared.validate(),
            Err(varlit::Error::InvalidFormatSpec(_))
        ),
        "{:?}",
        declared.validate()
    );
    assert!(matches!(
        VarlitFile::create(declared, dir.path().join("declared-ring.varlit")),
        Err(varlit::Error::InvalidFormatSpec(_))
    ));
    default_ring.with_ring_bytes(limit).validate()?;
    Ok(())
}

/// The spec of a keyed storage format with `types` (at most 65) keyed
/// block types. The descriptors live in a static, not a leak, so the
/// sanitizer job sees them reachable.
fn keyed_types_spec(types: u32) -> FormatSpec {
    static TABLES: std::sync::OnceLock<(Vec<BlockDescriptor>, Vec<BlockIdentity>)> =
        std::sync::OnceLock::new();
    let (blocks, identities) = TABLES.get_or_init(|| {
        (
            (1..=65)
                .map(|id| BlockDescriptor::new(id, "Keyed", 1, BlockKind::Variable, &[]))
                .collect(),
            (1..=65)
                .map(|id| BlockIdentity::new(id, None, true, u64::from(id)))
                .collect(),
        )
    });
    let types = usize::try_from(types).unwrap();
    FormatSpec::new(
        b"KEYTYPES",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        &blocks[..types],
    )
    .with_block_identities(&identities[..types])
    .with_keyed_storage(KeyedStorage::IN_PLACE)
}

/// Keyed storage holds 64 keyed block types; a format declaring more is
/// refused when it is validated, not at the first put of the 65th type.
#[test]
fn more_than_64_keyed_block_types_are_refused_at_validation() {
    keyed_types_spec(64).validate().unwrap();
    assert!(matches!(
        keyed_types_spec(65).validate(),
        Err(varlit::Error::InvalidFormatSpec(_))
    ));
}
