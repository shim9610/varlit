//! Index-only comparison against redb: identical keys and 52-byte descriptors.
//! Unlike the end-to-end oracle, neither side writes a native payload log here.
//! Neither side syncs: the comparison is of contents, which do not depend on it.
use super::{LATEST_LEN, tree};
use crate::fallible::Arc;
use redb::{Database, Durability, ReadableDatabase, TableDefinition};
use std::{collections::BTreeMap, fs::OpenOptions};
const TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("offsets");

#[test]
fn randomized_pages_match_redb_across_splits_and_old_roots() {
    // Epochs 0..24 insert the same fresh ids whatever the seed; a seed only
    // changes the values and the overwrites of epochs 24..48.
    for seed in [42u64, u64::MAX] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native-index");
        let file = Arc::new(
            OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .open(&path)
                .unwrap(),
        );
        file.set_len(tree::PAGE as u64).unwrap();
        let db = Database::builder()
            .set_cache_size(1024 * 1024)
            .create(dir.path().join("redb-index"))
            .unwrap();
        let transaction = db.begin_write().unwrap();
        transaction.open_table(TABLE).unwrap();
        transaction.commit().unwrap();
        let mut root = tree::Root::default();
        let mut model = BTreeMap::new();
        let mut random = seed ^ 0x9E3779B97F4A7C15;
        let mut checks = 0u64;
        for epoch in 0..48u64 {
            let old_root = root;
            let old_reader = tree::Reader::new(
                file.clone(),
                file.metadata().unwrap().len(),
                4096,
                1024 * 1024,
            );
            let old_redb = db.begin_read().unwrap();
            let old_model = model.clone();
            let mut updates = BTreeMap::new();
            for record in 0..256u64 {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let id = if epoch < 24 {
                    epoch * 256 + record
                } else {
                    random % 7000
                };
                let mut key = vec![(id % 4) as u8; if id % 3 == 0 { 128 } else { 4 }];
                key.extend_from_slice(&id.to_be_bytes());
                let mut value = [0u8; LATEST_LEN];
                value[..8].copy_from_slice(&random.to_le_bytes());
                value[8] = u8::from(random % 7 == 0); // retained tombstone descriptor
                updates.insert(key, value);
            }
            root = tree::apply(&file, &old_reader, root, &updates).unwrap();
            let mut tx = db.begin_write().unwrap();
            // A commit that is not synced is still visible to later readers.
            tx.set_durability(Durability::None).unwrap();
            {
                let mut table = tx.open_table(TABLE).unwrap();
                for (key, value) in &updates {
                    table.insert(key.as_slice(), value.as_slice()).unwrap();
                }
            }
            tx.commit().unwrap();
            model.extend(updates);
            assert_eq!(root.count, model.len() as u64);
            // Exact old roots remain valid after every split and overwrite.
            let old_table = old_redb.open_table(TABLE).unwrap();
            for (key, value) in old_model.iter().step_by(71) {
                assert_eq!(old_reader.get(old_root, key).unwrap(), Some(*value));
                assert_eq!(
                    old_table.get(key.as_slice()).unwrap().unwrap().value(),
                    value
                );
                checks += 1;
            }
            let reader = tree::Reader::new(
                file.clone(),
                file.metadata().unwrap().len(),
                4096,
                1024 * 1024,
            );
            let tx = db.begin_read().unwrap();
            let table = tx.open_table(TABLE).unwrap();
            for (key, value) in model.iter().step_by(if epoch == 47 { 1 } else { 13 }) {
                let actual = reader.get(root, key).unwrap();
                let reference = table.get(key.as_slice()).unwrap();
                assert_eq!(actual, Some(*value));
                assert_eq!(reference.unwrap().value(), value);
                checks += 1;
            }
            assert_eq!(reader.get(root, b"absent").unwrap(), None);
        }
        eprintln!(
            "INDEX_ORACLE seed={seed} keys={} checks={checks} native_bytes={} redb_bytes={}",
            model.len(),
            file.metadata().unwrap().len(),
            std::fs::metadata(dir.path().join("redb-index"))
                .unwrap()
                .len()
        );
    }
}
