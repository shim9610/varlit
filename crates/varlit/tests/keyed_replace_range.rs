//! `replace_keyed_range`: a key range of keyed storage made exactly the puts
//! of a `KeyedBatch`, against a model; empty ranges and ranges at either end
//! of the tree; operations outside the range refused before anything
//! changes; and a replace larger than the ring and the change budget that
//! fails part way, which leaves the old records or the new ones.
// The test formats declare `integrity: crc32`.

use std::collections::BTreeMap;
use std::ops::{Bound, RangeBounds};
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
    magic: b"KEYREPLR"; version: 1; endian: little; integrity: crc32; blocks: [Account, Setting];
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

fn batch<T: VarlitKeyedBlock>(spec: FormatSpec, ops: usize, bytes: usize) -> KeyedBatch<T> {
    KeyedBatch::new(spec, Vec::with_capacity(bytes), Vec::with_capacity(ops)).unwrap()
}

/// Every account the file holds, in key order, by a range scan.
fn all_accounts(file: &VarlitFile) -> Vec<Account> {
    let mut out = account(0, 0, 0);
    let mut seen = Vec::new();
    file.range_keyed::<Account, _>(.., &mut out, &mut |record| {
        seen.push(record.clone());
        Ok(true)
    })
    .unwrap();
    seen
}

fn setting(file: &VarlitFile, name: &str) -> Option<u64> {
    let mut out = Setting {
        name: String::new(),
        value: 0,
    };
    file.get_keyed::<Setting>(&name.to_owned(), &mut out)
        .unwrap()
        .then_some(out.value)
}

/// What the replace does to the model: the range's keys become the batch's
/// last puts, the rest stay.
fn model_replace(
    model: &mut BTreeMap<u64, Account>,
    range: (Bound<u64>, Bound<u64>),
    puts: &BTreeMap<u64, Option<Account>>,
) -> ReplaceReportCounts {
    let before: Vec<u64> = model.range(range).map(|(id, _)| *id).collect();
    let stored: Vec<u64> = puts
        .iter()
        .filter_map(|(id, value)| value.as_ref().map(|_| *id))
        .collect();
    let replaced = before.iter().filter(|id| stored.contains(id)).count() as u64;
    let removed = before.len() as u64 - replaced;
    for id in before {
        model.remove(&id);
    }
    for (id, value) in puts {
        if let Some(value) = value {
            model.insert(*id, value.clone());
        }
    }
    ReplaceReportCounts {
        stored: stored.len() as u64,
        replaced,
        removed,
    }
}

#[derive(Debug, PartialEq)]
struct ReplaceReportCounts {
    stored: u64,
    replaced: u64,
    removed: u64,
}

fn counts(report: ReplaceReport) -> ReplaceReportCounts {
    ReplaceReportCounts {
        stored: report.stored,
        replaced: report.replaced,
        removed: report.removed,
    }
}

fn bound(kind: u8, key: u64) -> Bound<u64> {
    match kind % 3 {
        0 => Bound::Included(key),
        1 => Bound::Excluded(key),
        _ => Bound::Unbounded,
    }
}

fn in_range(range: &(Bound<u64>, Bound<u64>), id: u64) -> bool {
    range.contains(&id)
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// Any records, any range and any batch inside it: the file holds what
    /// the model holds, before and after a reopen, and the report counts
    /// what changed.
    #[test]
    fn a_replace_leaves_what_the_model_leaves(
        initial in proptest::collection::vec((0u64..400, 0usize..300, proptest::prelude::any::<u64>()), 0..300),
        low in 0u64..400,
        width in 0u64..400,
        kinds in (0u8..3, 0u8..3),
        ops in proptest::collection::vec((0u64..400, 0usize..2500, proptest::prelude::any::<u64>(), 0u8..5), 0..200),
        sync_before in proptest::prelude::any::<bool>(),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replace");
        let mut file = VarlitFile::create(spec(), &path).unwrap();
        let mut model = BTreeMap::new();
        for (id, len, fill) in initial {
            let value = account(id, len, fill);
            file.put_keyed(&value).unwrap();
            model.insert(id, value);
        }
        // A setting outside the account tree, which no replace touches.
        file.put_keyed(&Setting { name: "kept".into(), value: 7 }).unwrap();
        if sync_before {
            file.sync().unwrap();
        }
        let range = (bound(kinds.0, low), bound(kinds.1, low.saturating_add(width)));
        let mut ops_batch = batch::<Account>(spec(), 256, 1 << 20);
        let mut last = BTreeMap::new();
        for (id, len, fill, op) in ops {
            if !in_range(&range, id) {
                continue;
            }
            if op == 0 {
                ops_batch.remove(&id).unwrap();
                last.insert(id, None);
            } else {
                let value = account(id, len, fill);
                ops_batch.push(&value).unwrap();
                last.insert(id, Some(value));
            }
        }
        let expected = model_replace(&mut model, range, &last);
        let report = file.replace_keyed_range::<Account, _>(range, &mut ops_batch).unwrap();
        proptest::prop_assert_eq!(counts(report), expected);
        let want: Vec<Account> = model.values().cloned().collect();
        proptest::prop_assert_eq!(&all_accounts(&file), &want);
        proptest::prop_assert_eq!(setting(&file, "kept"), Some(7));
        file.sync().unwrap();
        drop(file);
        let file = VarlitFile::open_readonly(spec(), &path).unwrap();
        proptest::prop_assert_eq!(&all_accounts(&file), &want);
        proptest::prop_assert_eq!(file.keyed_storage_stats().unwrap().keys, want.len() as u64 + 1);
    }
}

fn filled(path: &std::path::Path, ids: impl Iterator<Item = u64>) -> VarlitFile {
    let mut file = VarlitFile::create(spec(), path).unwrap();
    for id in ids {
        file.put_keyed(&account(id, 20, id)).unwrap();
    }
    file.sync().unwrap();
    file
}

fn ids(file: &VarlitFile) -> Vec<u64> {
    all_accounts(file).iter().map(|value| value.id).collect()
}

/// An empty range with an empty batch changes nothing; with an operation
/// it is refused. A replace of a type that holds no record yet stores the
/// batch.
#[test]
fn an_empty_range_changes_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = filled(&dir.path().join("empty"), 0..50);
    let mut ops = batch::<Account>(spec(), 8, 4096);
    #[allow(clippy::reversed_empty_ranges)]
    let report = file.replace_keyed_range::<Account, _>(30..30, &mut ops)?;
    assert_eq!(counts(report), ReplaceReportCounts { stored: 0, replaced: 0, removed: 0 });
    assert_eq!(ids(&file), (0..50).collect::<Vec<_>>());
    ops.push(&account(30, 4, 1))?;
    assert!(matches!(
        file.replace_keyed_range::<Account, _>(30..30, &mut ops),
        Err(Error::KeyedBatchOutsideRange { block_id: 1 })
    ));
    assert_eq!(ids(&file), (0..50).collect::<Vec<_>>());

    let mut fresh = VarlitFile::create(spec(), dir.path().join("fresh"))?;
    let mut ops = batch::<Account>(spec(), 8, 4096);
    for id in [3, 1, 2] {
        ops.push(&account(id, 4, id))?;
    }
    let report = fresh.replace_keyed_range::<Account, _>(.., &mut ops)?;
    assert_eq!(counts(report), ReplaceReportCounts { stored: 3, replaced: 0, removed: 0 });
    assert_eq!(ids(&fresh), [1, 2, 3]);
    Ok(())
}

/// Ranges at the start and at the end of a tree several levels high, and
/// the whole tree, emptied by an empty batch.
#[test]
fn ranges_at_either_end_of_the_tree() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = filled(&dir.path().join("ends"), 0..5000);
    assert!(file.keyed_storage_stats()?.height >= 2);
    let mut ops = batch::<Account>(spec(), 64, 1 << 16);
    for id in [0, 5, 7] {
        ops.push(&account(id, 9, 100 + id))?;
    }
    let report = file.replace_keyed_range::<Account, _>(..=10, &mut ops)?;
    assert_eq!(counts(report), ReplaceReportCounts { stored: 3, replaced: 3, removed: 8 });
    ops.clear();
    for id in [4990, 6000] {
        ops.push(&account(id, 9, 200 + id))?;
    }
    let report = file.replace_keyed_range::<Account, _>(4980.., &mut ops)?;
    assert_eq!(counts(report), ReplaceReportCounts { stored: 2, replaced: 1, removed: 19 });
    let mut want: Vec<u64> = vec![0, 5, 7];
    want.extend(11..4980);
    want.extend([4990, 6000]);
    assert_eq!(ids(&file), want);
    file.sync()?;
    ops.clear();
    let report = file.replace_keyed_range::<Account, _>(.., &mut ops)?;
    assert_eq!(report.removed, want.len() as u64);
    assert!(ids(&file).is_empty());
    file.sync()?;
    assert_eq!(file.keyed_storage_stats()?.keys, 0);
    Ok(())
}

/// A put or a remove outside the range is refused before anything
/// changes, whichever bound it passes; the typed writer method replaces as
/// the untyped one does.
#[test]
fn an_operation_outside_the_range_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = filled(&dir.path().join("outside"), 0..100);
    for (op, range) in [
        (9u64, (Bound::Included(10), Bound::Excluded(20))),
        (20, (Bound::Included(10), Bound::Excluded(20))),
        (10, (Bound::Excluded(10), Bound::Unbounded)),
        (21, (Bound::Unbounded, Bound::Included(20))),
    ] {
        for remove in [false, true] {
            let mut ops = batch::<Account>(spec(), 8, 4096);
            ops.push(&account(15, 4, 1))?;
            if remove {
                ops.remove(&op)?;
            } else {
                ops.push(&account(op, 4, 1))?;
            }
            assert!(matches!(
                file.replace_keyed_range::<Account, _>(range, &mut ops),
                Err(Error::KeyedBatchOutsideRange { block_id: 1 })
            ));
            assert_eq!(ids(&file), (0..100).collect::<Vec<_>>());
        }
    }
    drop(file);
    let mut writer = spec().open_writer(dir.path().join("outside"))?;
    let mut ops = batch::<Account>(spec(), 8, 4096);
    ops.push(&account(50, 4, 1))?;
    let report = writer.replace_keyed_range::<Account, _>(40..60, &mut ops)?;
    assert_eq!(counts(report), ReplaceReportCounts { stored: 1, replaced: 1, removed: 19 });
    writer.sync()?;
    Ok(())
}

/// The old records and the new ones of a replace that writes past the ring
/// and the change budget, which would end rounds part way through a
/// `put_keyed_batch`.
fn crash_spec() -> FormatSpec {
    Format::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE.with_change_budget(1 << 20))
        .with_ring_bytes(1 << 20)
}

const CRASH_KEYS: u64 = 600;

fn old(id: u64) -> Account {
    account(id, if id.is_multiple_of(5) { 2000 } else { 40 }, id)
}

fn new(id: u64) -> Account {
    account(id, 6000, id + 7)
}

/// The range replaced: keys 100 to 499. The batch puts the even ones, so
/// the odd ones are removed; 2.4 MB in all, past the ring and the budget.
fn crash_batch() -> varlit::Result<KeyedBatch<Account>> {
    let mut ops = batch::<Account>(crash_spec(), 400, 3 << 20);
    for id in (100..500).rev().filter(|id| id % 2 == 0) {
        ops.push(&new(id))?;
    }
    Ok(ops)
}

/// Which the file shows: every account old, or the range replaced and the
/// rest old. Panics on a mix.
fn whole(file: &VarlitFile, what: &str) -> bool {
    let got = all_accounts(file);
    let before: Vec<Account> = (0..CRASH_KEYS).map(old).collect();
    let after: Vec<Account> = (0..CRASH_KEYS)
        .filter(|id| !(100..500).contains(id) || id % 2 == 0)
        .map(|id| if (100..500).contains(&id) { new(id) } else { old(id) })
        .collect();
    assert!(got == before || got == after, "{what}: a mix of old and new records");
    got == after
}

fn crash_template(path: &std::path::Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(crash_spec(), path)?;
    let blocks: Vec<Account> = (0..CRASH_KEYS).map(old).collect();
    file.put_keyed_many(&blocks)?;
    file.sync()?;
    Ok(())
}

/// A replace larger than the ring and the change budget is published
/// whole: a reader that follows while it runs and a reopen after it show
/// the old records or the new ones.
#[test]
fn a_replace_larger_than_the_ring_is_published_whole() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("large");
    crash_template(&path)?;
    let mut file = VarlitFile::open(crash_spec(), &path)?;
    let mut ops = crash_batch()?;
    let report = file.replace_keyed_range::<Account, _>(100..500, &mut ops)?;
    assert_eq!(counts(report), ReplaceReportCounts { stored: 200, replaced: 200, removed: 200 });
    {
        let reader = VarlitFile::open_readonly(crash_spec(), &path)?;
        whole(&reader, "a reader before the sync");
    }
    file.sync()?;
    drop(file);
    let file = VarlitFile::open_readonly(crash_spec(), &path)?;
    assert!(whole(&file, "after the sync"));
    Ok(())
}

/// A replace and its sync whose `n`th in-place write fails, for every `n`
/// until both go through: the file shows the old records or the new ones,
/// and a failure during the replace poisons the writer.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_replace_that_fails_part_way_leaves_old_or_new_records() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let template = dir.path().join("template");
    crash_template(&template)?;
    let bytes = std::fs::read(&template)?;
    let mut ops = crash_batch()?;
    let (mut failures, mut new_seen) = (0, 0);
    let mut after = 0;
    loop {
        let path = dir.path().join(format!("fail-{after}"));
        std::fs::write(&path, &bytes)?;
        let done = {
            let mut file = VarlitFile::open(crash_spec(), &path)?;
            VarlitFile::inject_in_place_write_failure(Some(after));
            let replaced = file.replace_keyed_range::<Account, _>(100..500, &mut ops);
            let synced = replaced.is_ok() && file.sync().is_ok();
            VarlitFile::inject_in_place_write_failure(None);
            if replaced.is_err() {
                assert!(
                    file.sync().is_err(),
                    "after {after} writes: a failed replace left the writer usable"
                );
            }
            synced
        };
        let file = VarlitFile::open_readonly(crash_spec(), &path)?;
        let shows_new = whole(&file, &format!("after {after} writes"));
        drop(file);
        std::fs::remove_file(&path)?;
        if done {
            assert!(shows_new, "a completed replace is not shown");
            break;
        }
        failures += 1;
        new_seen += u32::from(shows_new);
        after += 7;
        assert!(after < 100_000, "the replace never completed");
    }
    assert!(failures > 20, "{failures} failed");
    let _ = new_seen;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "name")]
struct Small {
    #[varlit(field_id = 1)]
    name: String,
    #[varlit(field_id = 2)]
    value: u32,
}

varlit_format! { struct SmallFormat {
    magic: b"KEYREPLS"; version: 1; endian: little; integrity: crc32;
    limits { record_payload: 70_000; }
    blocks: [Small];
} }

/// A range whose removed keys do not all fit in the handle's read buffer
/// (70,000 bytes of record payload and 4 KiB more, the least a minimal
/// ring allows; keys of 200 bytes) is walked in
/// several passes: the counts and the records are those of the model,
/// with kept keys between passes counted once.
#[test]
fn a_range_walked_in_several_passes_counts_each_key_once() -> varlit::Result<()> {
    let spec = || SmallFormat::spec().with_keyed_storage(KeyedStorage::IN_PLACE);
    // Keys of one length, so the model's string order is the encoded order
    // (a string key's encoding starts with its length).
    let name = |n: u32| format!("{n:05}{}", "k".repeat(195));
    let added = |n: u32| format!("{n:05}{}", "n".repeat(195));
    let dir = tempfile::tempdir()?;
    let mut file = VarlitFile::create(spec(), dir.path().join("passes"))?;
    let mut model = BTreeMap::new();
    for n in 0..3000u32 {
        file.put_keyed(&Small { name: name(n), value: n })?;
        model.insert(name(n), n);
    }
    file.sync()?;
    let (low, high) = (name(100), name(2900));
    let mut ops = batch::<Small>(spec(), 4096, 1 << 20);
    for n in (100..2900u32).filter(|n| n % 5 == 0 || n % 7 == 0) {
        ops.push(&Small { name: name(n), value: n + 1 })?;
    }
    for n in 150..154u32 {
        ops.push(&Small { name: added(n), value: 9 })?;
    }
    let report = file.replace_keyed_range::<Small, _>(low.clone()..high.clone(), &mut ops)?;
    let before: Vec<String> = model.range(low.clone()..high.clone()).map(|(k, _)| k.clone()).collect();
    let kept = before
        .iter()
        .filter(|k| {
            let n: u32 = k[..5].parse().unwrap();
            n.is_multiple_of(5) || n.is_multiple_of(7)
        })
        .count() as u64;
    assert_eq!(
        counts(report),
        ReplaceReportCounts {
            stored: kept + 4,
            replaced: kept,
            removed: before.len() as u64 - kept,
        }
    );
    for key in before {
        let n: u32 = key[..5].parse().unwrap();
        if n.is_multiple_of(5) || n.is_multiple_of(7) {
            model.insert(key, n + 1);
        } else {
            model.remove(&key);
        }
    }
    for n in 150..154u32 {
        model.insert(added(n), 9);
    }
    file.sync()?;
    let mut out = Small { name: String::new(), value: 0 };
    let mut seen = Vec::new();
    file.range_keyed::<Small, _>(.., &mut out, &mut |record| {
        seen.push((record.name.clone(), record.value));
        Ok(true)
    })?;
    assert_eq!(seen, model.into_iter().collect::<Vec<_>>());
    Ok(())
}
