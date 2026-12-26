//! Keyed batches held in caller buffers (`KeyedBatch`) and stored with
//! `put_keyed_batch`: the same result as puts and removes one at a time,
//! checks before anything is stored, and old or new values after a failure
//! part way.
// The test formats declare `integrity: crc32`.

use std::collections::BTreeMap;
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
    magic: b"KEYBATCH"; version: 1; endian: little; integrity: crc32; blocks: [Account, Setting];
} }

fn spec() -> FormatSpec {
    Format::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_ring_bytes(1 << 20)
}

fn row(id: u64, len: usize, fill: u64) -> Account {
    Account {
        id,
        bytes: (0..len)
            .map(|index| (fill as usize ^ index) as u8)
            .collect(),
    }
}

fn get_row(file: &VarlitFile, id: u64) -> Option<Account> {
    let mut out = row(0, 0, 0);
    file.get_keyed::<Account>(&id, &mut out)
        .unwrap()
        .then_some(out)
}

fn get_setting(file: &VarlitFile, name: &str) -> Option<u64> {
    let mut out = Setting {
        name: String::new(),
        value: 0,
    };
    file.get_keyed::<Setting>(&name.to_owned(), &mut out)
        .unwrap()
        .then_some(out.value)
}

fn batch<T: VarlitKeyedBlock>(spec: FormatSpec, ops: usize, bytes: usize) -> KeyedBatch<T> {
    KeyedBatch::new(spec, Vec::with_capacity(bytes), Vec::with_capacity(ops)).unwrap()
}

/// Every account the file holds, in key order, by a range scan.
fn all_accounts(file: &VarlitFile) -> Vec<Account> {
    let mut out = row(0, 0, 0);
    let mut seen = Vec::new();
    file.range_keyed::<Account, _>(.., &mut out, &mut |record| {
        seen.push(record.clone());
        Ok(true)
    })
    .unwrap();
    seen
}

/// One operation of a batch: a put of an account (key, value length, value
/// seed), a remove of one, or a put of a setting whose name is short, long,
/// or of the same length as others.
#[derive(Clone, Debug)]
enum Op {
    Put(u64, usize, u64),
    Remove(u64),
    Setting(u8, u64),
    Unset(u8),
}

/// Names of unequal lengths, several of each length: a string key's
/// encoding starts with its length.
fn setting_name(n: u8) -> String {
    match n % 3 {
        0 => format!("s{n:03}"),
        1 => format!("setting-{n:03}"),
        _ => format!("a-much-longer-setting-name-{n:03}"),
    }
}

fn op(keys: u64) -> impl proptest::strategy::Strategy<Value = Op> {
    use proptest::prelude::*;
    prop_oneof![
        6 => (0..keys, prop_oneof![4 => 0usize..200, 1 => 1100usize..3000], any::<u64>())
            .prop_map(|(id, len, fill)| Op::Put(id, len, fill)),
        2 => (0..keys).prop_map(Op::Remove),
        1 => (0u8..24, any::<u64>()).prop_map(|(n, value)| Op::Setting(n, value)),
        1 => (0u8..24).prop_map(Op::Unset),
    ]
}

/// The same operations, one at a time on `file` and in `model`.
fn apply_one_by_one(
    file: &mut VarlitFile,
    model: &mut BTreeMap<u64, Account>,
    settings: &mut BTreeMap<String, u64>,
    ops: &[Op],
) {
    for op in ops {
        match *op {
            Op::Put(id, len, fill) => {
                let block = row(id, len, fill);
                file.put_keyed(&block).unwrap();
                model.insert(id, block);
            }
            Op::Remove(id) => {
                assert_eq!(
                    file.remove_keyed::<Account>(&id).unwrap(),
                    model.remove(&id).is_some()
                );
            }
            Op::Setting(n, value) => {
                let name = setting_name(n);
                file.put_keyed(&Setting {
                    name: name.clone(),
                    value,
                })
                .unwrap();
                settings.insert(name, value);
            }
            Op::Unset(n) => {
                let name = setting_name(n);
                file.remove_keyed::<Setting>(&name).unwrap();
                settings.remove(&name);
            }
        }
    }
}

/// The same operations as two batches, one per block type, in their order.
fn apply_as_batches(
    file: &mut VarlitFile,
    accounts: &mut KeyedBatch<Account>,
    settings: &mut KeyedBatch<Setting>,
    ops: &[Op],
) {
    accounts.clear();
    settings.clear();
    for op in ops {
        match *op {
            Op::Put(id, len, fill) => accounts.push(&row(id, len, fill)).unwrap(),
            Op::Remove(id) => accounts.remove(&id).unwrap(),
            Op::Setting(n, value) => settings
                .push(&Setting {
                    name: setting_name(n),
                    value,
                })
                .unwrap(),
            Op::Unset(n) => settings.remove(&setting_name(n)).unwrap(),
        }
    }
    file.put_keyed_batch(accounts).unwrap();
    file.put_keyed_batch(settings).unwrap();
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

    /// Batches of puts and removes store what the same operations one at a
    /// time store: a key repeated in a batch keeps its last operation (a
    /// put after a remove puts, a remove after a put removes), values kept
    /// in overflow pages included, string keys of equal and unequal
    /// lengths, and batches over many leaves whose puts and removes split
    /// and merge leaves part way through the batch.
    #[test]
    fn batches_store_what_one_at_a_time_stores(
        keys in proptest::sample::select(vec![40u64, 3000]),
        batches in proptest::collection::vec(proptest::collection::vec(op(3000), 0..400), 1..5),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut by_one = VarlitFile::create(spec(), dir.path().join("one")).unwrap();
        let mut by_batch = VarlitFile::create(spec(), dir.path().join("batch")).unwrap();
        let mut accounts = batch::<Account>(spec(), 400, 2 << 20);
        let mut settings = batch::<Setting>(spec(), 400, 64 << 10);
        let mut model = BTreeMap::new();
        let mut names = BTreeMap::new();
        // A tree of many leaves to start from.
        let mut seed = Vec::new();
        for id in (0..keys).step_by(2) {
            seed.push(Op::Put(id, 60 + (id as usize % 5) * 30, id));
        }
        let ops_of = |ops: &[Op]| -> Vec<Op> {
            ops.iter()
                .map(|op| match *op {
                    Op::Put(id, len, fill) => Op::Put(id % keys, len, fill),
                    Op::Remove(id) => Op::Remove(id % keys),
                    ref other => other.clone(),
                })
                .collect()
        };
        for chunk in seed.chunks(400) {
            apply_one_by_one(&mut by_one, &mut model, &mut names, chunk);
            apply_as_batches(&mut by_batch, &mut accounts, &mut settings, chunk);
        }
        for (n, ops) in batches.iter().enumerate() {
            let ops = ops_of(ops);
            apply_one_by_one(&mut by_one, &mut model, &mut names, &ops);
            apply_as_batches(&mut by_batch, &mut accounts, &mut settings, &ops);
            if n % 2 == 1 {
                by_one.sync().unwrap();
                by_batch.sync().unwrap();
            }
        }
        let expected: Vec<Account> = model.values().cloned().collect();
        proptest::prop_assert_eq!(&all_accounts(&by_batch), &expected);
        for n in 0..24 {
            let name = setting_name(n);
            proptest::prop_assert_eq!(get_setting(&by_batch, &name), names.get(&name).copied());
        }
        let one = by_one.keyed_storage_stats().unwrap();
        let many = by_batch.keyed_storage_stats().unwrap();
        proptest::prop_assert_eq!(one.keys, many.keys);
        proptest::prop_assert_eq!(one.live_bytes, many.live_bytes);
        by_batch.sync().unwrap();
        drop(by_batch);
        let reopened = VarlitFile::open_readonly(spec(), dir.path().join("batch")).unwrap();
        proptest::prop_assert_eq!(&all_accounts(&reopened), &expected);
    }
}

/// The last operation on a key counts, whatever came before it in the
/// batch; a batch is sorted once and stays sorted for another submission.
#[test]
fn the_last_operation_on_a_key_counts() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = VarlitFile::create(spec(), dir.path().join("last"))?;
    file.put_keyed(&row(1, 10, 1))?;
    file.put_keyed(&row(2, 10, 2))?;
    let mut ops = batch::<Account>(spec(), 16, 64 << 10);
    // 1: put, remove -> removed. 2: remove, put -> put. 3: put, put -> the
    // later. 4: remove of a key not there.
    ops.push(&row(1, 2000, 3))?;
    ops.remove(&2)?;
    ops.push(&row(3, 10, 4))?;
    ops.remove(&1)?;
    ops.push(&row(2, 1500, 5))?;
    ops.remove(&4)?;
    ops.push(&row(3, 20, 6))?;
    assert_eq!(ops.len(), 7);
    file.put_keyed_batch(&mut ops)?;
    assert_eq!(get_row(&file, 1), None);
    assert_eq!(get_row(&file, 2), Some(row(2, 1500, 5)));
    assert_eq!(get_row(&file, 3), Some(row(3, 20, 6)));
    assert_eq!(get_row(&file, 4), None);
    assert_eq!(file.keyed_storage_stats()?.keys, 2);
    // Sorted in place, the same batch applies the same again.
    file.put_keyed(&row(1, 10, 1))?;
    file.put_keyed_batch(&mut ops)?;
    assert_eq!(get_row(&file, 1), None);
    assert_eq!(ops.len(), 7);
    ops.clear();
    assert!(ops.is_empty());
    file.put_keyed_batch(&mut ops)?;
    assert_eq!(file.keyed_storage_stats()?.keys, 2);
    Ok(())
}

/// A batch never grows its buffers: an operation that does not fit is
/// refused and leaves the batch as it was; one over the format's limits
/// too. The buffers come back with their capacity.
#[test]
fn a_full_batch_refuses_and_keeps_what_it_holds() -> varlit::Result<()> {
    let limited =
        spec().with_resource_limits(ResourceLimits::MISSING.with_max_logical_payload_len(2 << 20));
    let mut ops = batch::<Account>(limited, 3, 4096);
    ops.push(&row(1, 1000, 1))?;
    ops.push(&row(2, 1000, 2))?;
    let (used, room) = ops.bytes_used();
    assert_eq!(room, 4096);
    assert!(matches!(
        ops.push(&row(3, 3000, 3)),
        Err(Error::LimitExceeded {
            resource: "keyed batch bytes",
            ..
        })
    ));
    assert_eq!(ops.bytes_used(), (used, 4096));
    assert_eq!(ops.len(), 2);
    ops.remove(&9)?;
    assert!(matches!(
        ops.remove(&10),
        Err(Error::LimitExceeded {
            resource: "keyed batch entries",
            ..
        })
    ));
    assert_eq!((ops.len(), ops.capacity()), (3, 3));
    let mut big = batch::<Account>(limited, 4, 8 << 20);
    assert!(matches!(
        big.push(&row(3, 3 << 20, 3)),
        Err(Error::LimitExceeded { .. })
    ));
    assert_eq!(big.bytes_used().0, 0);
    let (bytes, entries) = ops.into_parts();
    assert_eq!(
        (bytes.len(), bytes.capacity(), entries.capacity()),
        (0, 4096, 3)
    );
    Ok(())
}

/// A batch is checked before anything is stored: one made for a format
/// with another payload limit or byte order, or for a format that does not
/// register its type, stores nothing.
#[test]
fn a_batch_for_another_format_stores_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = VarlitFile::create(spec(), dir.path().join("other"))?;
    file.put_keyed(&row(1, 10, 1))?;
    let other =
        spec().with_resource_limits(ResourceLimits::MISSING.with_max_logical_payload_len(2 << 20));
    let mut ops = batch::<Account>(other, 8, 4096);
    for id in 0..5 {
        ops.push(&row(id, 30, 9))?;
    }
    assert!(matches!(
        file.put_keyed_batch(&mut ops),
        Err(Error::InvalidFormatSpec(_))
    ));
    assert_eq!(get_row(&file, 1), Some(row(1, 10, 1)));
    assert_eq!(file.keyed_storage_stats()?.keys, 1);

    varlit_format! { struct Plain {
        magic: b"KEYBATCP"; version: 1; endian: little; integrity: crc32; blocks: [Setting];
    } }
    assert!(matches!(
        KeyedBatch::<Account>::new(Plain::spec(), Vec::new(), Vec::new()),
        Err(Error::UnregisteredBlock(1))
    ));
    Ok(())
}

/// A batch large enough to split many leaves, then to empty most of them,
/// in a tree of several levels.
#[test]
fn a_batch_that_reshapes_the_tree_stores_what_it_holds() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = VarlitFile::create(spec(), dir.path().join("shape"))?;
    let mut ops = batch::<Account>(spec(), 20_000, 8 << 20);
    for id in (0..20_000u64).rev() {
        ops.push(&row(id * 3, 100 + (id as usize % 7) * 20, id))?;
    }
    file.put_keyed_batch(&mut ops)?;
    let stats = file.keyed_storage_stats()?;
    assert!(stats.height >= 3 && stats.leaf_pages > 300, "{stats:?}");
    ops.clear();
    for id in 0..20_000u64 {
        if id % 10 != 0 {
            ops.remove(&(id * 3))?;
        } else {
            ops.push(&row(id * 3 + 1, 50, id))?;
        }
    }
    file.put_keyed_batch(&mut ops)?;
    file.sync()?;
    let got = all_accounts(&file);
    let want: Vec<Account> = (0..20_000u64)
        .filter(|id| id % 10 == 0)
        .flat_map(|id| {
            [
                row(id * 3, 100 + (id as usize % 7) * 20, id),
                row(id * 3 + 1, 50, id),
            ]
        })
        .collect();
    assert_eq!(got, want);
    Ok(())
}

/// The writer and the typed method of a format forward the batch.
#[test]
fn the_writer_and_the_typed_method_store_a_batch() -> varlit::Result<()> {
    varlit_format! {
        pub format Typed {
            magic: b"KEYBATCT"; version: 1; endian: little; integrity: crc32;
            keyed_storage: in_place;
            blocks {
                variable Item(id = 1, key = [id]) { id: u64, body: Vec<u8>, }
            }
        }
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("typed");
    let mut writer = Typed::create_writer(&path)?;
    let mut items = KeyedBatch::<Item>::new(
        Typed::spec(),
        Vec::with_capacity(1024),
        Vec::with_capacity(4),
    )?;
    items.push(&Item {
        id: 2,
        body: vec![2],
    })?;
    items.push(&Item {
        id: 1,
        body: vec![1],
    })?;
    writer.put_item_batch(&mut items)?;
    items.clear();
    items.remove(&2)?;
    writer.inner_mut().put_keyed_batch(&mut items)?;
    let mut out = Item {
        id: 0,
        body: Vec::new(),
    };
    assert!(writer.get_item(&1, &mut out)?);
    assert_eq!(out.body, vec![1]);
    assert!(!writer.get_item(&2, &mut out)?);
    Ok(())
}

/// An I/O failure part way through a batch, at any of its writes, leaves a
/// file that opens and in which every key holds its old value or its new
/// one (or, for a removed key, its old value or none).
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_batch_that_fails_part_way_leaves_old_or_new_values() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let keys = 300u64;
    let old = |id: u64| row(id, if id.is_multiple_of(5) { 2000 } else { 40 }, id);
    // 2 MB in all, past the 1 MiB change budget: a round ends and is
    // published part way through the batch.
    let new = |id: u64| row(id, 8000, id + 7);
    let spec = || {
        Format::spec()
            .with_keyed_storage(KeyedStorage::IN_PLACE.with_change_budget(1 << 20))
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
    let mut ops = batch::<Account>(spec(), 400, 4 << 20);
    for id in (0..keys).rev() {
        if id % 7 == 3 {
            ops.remove(&id)?;
        } else {
            ops.push(&new(id))?;
        }
    }
    let old_rows: Vec<Account> = (0..keys).map(old).collect();
    let new_rows: Vec<Option<Account>> =
        (0..keys).map(|id| (id % 7 != 3).then(|| new(id))).collect();
    let (mut failures, mut mixed) = (0, 0);
    let mut after = 0;
    loop {
        let path = dir.path().join(format!("fail-{after}"));
        std::fs::write(&path, &bytes)?;
        let stored = {
            let mut file = VarlitFile::open(spec(), &path)?;
            VarlitFile::inject_in_place_write_failure(Some(after));
            let result = file.put_keyed_batch(&mut ops);
            VarlitFile::inject_in_place_write_failure(None);
            result.is_ok()
        };
        let file = VarlitFile::open_readonly(spec(), &path)?;
        let mut changed = 0;
        for id in 0..keys {
            let got = get_row(&file, id);
            let (old, now) = (&old_rows[id as usize], &new_rows[id as usize]);
            assert!(
                got.as_ref() == Some(old) || &got == now,
                "after {after} writes, key {id}: {got:?}"
            );
            changed += u64::from(got.as_ref() != Some(old));
        }
        drop(file);
        std::fs::remove_file(&path)?;
        if stored {
            break;
        }
        failures += 1;
        mixed += u32::from(changed > 0 && changed < keys);
        // Every eleventh write: some forty failure points over the batch,
        // half of them past the round published part way through it.
        after += 11;
        assert!(after < 100_000, "the batch never completed");
    }
    assert!(
        failures > 20 && mixed > 0,
        "{failures} failed, {mixed} mixed"
    );
    Ok(())
}

/// A batch holds a value to the record payload limit readers hold a keyed
/// value to, as `put_keyed` does: a longer one is refused by `push`, the
/// batch keeps what it held, and a reader reads every value stored.
#[test]
fn a_batch_refuses_a_value_its_readers_could_not_read() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("record-limit");
    let limit = 1u64 << 20;
    let spec = spec().with_resource_limits(ReadLimits::STANDARD.with_max_record_payload_len(limit));
    let largest = row(2, limit as usize - 64, 2);
    {
        let mut file = VarlitFile::create(spec, &path)?;
        let mut ops = batch::<Account>(spec, 8, 4 << 20);
        ops.push(&row(1, 10, 1))?;
        let refused = ops.push(&row(3, 3 << 20, 3));
        assert!(
            matches!(
                refused,
                Err(Error::LimitExceeded {
                    resource: "keyed record payload",
                    ..
                })
            ),
            "{refused:?}"
        );
        assert_eq!(ops.len(), 1);
        ops.push(&largest)?;
        file.put_keyed_batch(&mut ops)?;
        file.sync()?;
    }
    let reader = VarlitReader::open(spec, &path)?;
    let mut out = row(0, 0, 0);
    assert!(reader.get_keyed::<Account>(&1, &mut out)?);
    assert_eq!(out, row(1, 10, 1));
    assert!(reader.get_keyed::<Account>(&2, &mut out)?);
    assert_eq!(out, largest);
    assert!(!reader.get_keyed::<Account>(&3, &mut out)?);
    Ok(())
}

/// A batch made under another record payload limit is refused: its values
/// were held to a limit the file's readers do not share.
#[test]
fn a_batch_for_another_record_limit_stores_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = VarlitFile::create(spec(), dir.path().join("other-record"))?;
    let other =
        spec().with_resource_limits(ReadLimits::STANDARD.with_max_record_payload_len(1 << 20));
    let mut ops = batch::<Account>(other, 4, 4096);
    ops.push(&row(1, 30, 1))?;
    assert!(matches!(
        file.put_keyed_batch(&mut ops),
        Err(Error::InvalidFormatSpec(_))
    ));
    assert_eq!(file.keyed_storage_stats()?.keys, 0);
    Ok(())
}
