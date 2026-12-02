use super::*;
use std::fs::OpenOptions;

fn fixture() -> (tempfile::TempDir, Arc<File>) {
    let dir = tempfile::tempdir().unwrap();
    let file = Arc::new(
        OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(dir.path().join("tree"))
            .unwrap(),
    );
    file.set_len(PAGE as u64).unwrap();
    (dir, file)
}
fn reader(file: &Arc<File>, budget: usize) -> Reader {
    Reader::new(file.clone(), file.metadata().unwrap().len(), 4096, budget)
}
fn value(id: u64) -> [u8; LATEST_LEN] {
    let mut value = [0; LATEST_LEN];
    value[..8].copy_from_slice(&id.to_le_bytes());
    value
}
fn repair_crc(bytes: &mut [u8; PAGE]) {
    bytes[16..20].fill(0);
    let crc = crc32fast::hash(bytes);
    bytes[16..20].copy_from_slice(&crc.to_le_bytes());
}
fn reuse_reader(file: &Arc<File>) -> Reader {
    reader(file, 1 << 20).with_format(PageFormat::Reuse)
}

#[test]
fn reused_pages_bound_the_file_and_reclaimed_roots_are_detected() {
    let (_dir, file) = fixture();
    let keys: Vec<Vec<u8>> = (0u64..2_000).map(|k| k.to_be_bytes().to_vec()).collect();
    let mut alloc = PageAlloc::new(1);
    let mut root = Root::default();
    let mut first_root = None;
    let mut grown_after_first_rounds = 0;
    for round in 0u64..40 {
        let updates: BTreeMap<Vec<u8>, [u8; LATEST_LEN]> = keys
            .iter()
            .enumerate()
            .filter(|(i, _)| (*i as u64 + round).is_multiple_of(7) || round == 0)
            .map(|(i, key)| (key.clone(), value(round * 10_000 + i as u64)))
            .collect();
        root = apply_reusing(&file, &reuse_reader(&file), root, &updates, &mut alloc).unwrap();
        if round == 0 {
            first_root = Some(root);
        }
        // Each round models one confirmed generation that no reader
        // still needs: everything it freed becomes reusable.
        alloc.release(alloc.building).unwrap();
        alloc.building += 1;
        if round == 4 {
            grown_after_first_rounds = file.metadata().unwrap().len();
        }
    }
    // The tree is rewritten in place of the pages it freed: the file stops
    // growing once the free pool covers a round's worth of pages.
    let len = file.metadata().unwrap().len();
    assert!(
        len <= grown_after_first_rounds + 4 * PAGE as u64,
        "reuse file grew from {grown_after_first_rounds} to {len}"
    );
    let current = reuse_reader(&file);
    for (i, key) in keys.iter().enumerate() {
        let last = (0u64..40)
            .rev()
            .find(|round| (i as u64 + round).is_multiple_of(7) || *round == 0)
            .unwrap();
        assert_eq!(
            current.get(root, key).unwrap(),
            Some(value(last * 10_000 + i as u64))
        );
    }
    let mut seen = 0;
    current
        .visit(root, &mut |_, _| {
            seen += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(seen, keys.len());
    // A root from the first generation reaches pages since rewritten by
    // later ones: the birth check reports that instead of serving them.
    let stale = reuse_reader(&file);
    let first = first_root.unwrap();
    let outcome = keys
        .iter()
        .try_for_each(|key| stale.get(first, key).map(|_| ()));
    assert!(matches!(
        outcome,
        Err(ScratchError::Corrupt(
            "index page was reused by a later generation"
        ))
    ));
}

#[test]
fn pages_freed_from_a_published_generation_wait_for_release() {
    let mut alloc = PageAlloc::new(5);
    alloc.free(100, 5).unwrap();
    alloc.free(200, 3).unwrap();
    assert_eq!(alloc.reusable, vec![100]);
    assert_eq!(alloc.pending, vec![(200, 5)]);
    alloc.release(4).unwrap();
    assert_eq!(alloc.take(), Some(100));
    assert_eq!(alloc.take(), None);
    alloc.release(5).unwrap();
    assert_eq!(alloc.take(), Some(200));
}

fn assert_cache_accounting(reader: &Reader) {
    let cache = reader.cache.borrow();
    let actual = cache
        .pages
        .values()
        .map(|n| Reader::charge(n.as_ref().unwrap()))
        .sum::<usize>()
        + cache
            .keys
            .values()
            .map(|k| k.as_ref().unwrap().capacity() + 128)
            .sum::<usize>();
    assert_eq!(cache.bytes, actual);
    assert!(actual <= reader.budget);
    assert_eq!(cache.order.len(), cache.pages.len() + cache.keys.len());
}

#[test]
fn reserved_storage_pages_cannot_supply_nodes_or_long_keys() {
    for (count, key_len) in [(1u64, 8), (1, 128), (200, 8)] {
        let (_dir, file) = fixture();
        let updates = (0..count)
            .map(|id| (id.to_be_bytes().repeat(key_len / 8), value(id)))
            .collect();
        let root = apply(&file, &reader(&file, 0), Root::default(), &updates).unwrap();
        let key = vec![0; key_len];
        assert!(reader(&file, 0).get(root, &key).unwrap().is_some());
        let mut protected = reader(&file, 0).with_minimum_offset(24576);
        assert!(protected.get(root, &key).is_err());
        if count > 1 || key_len > 16 {
            // Move only the root into the allowed extent: its child/key
            // references still target reserved publication storage.
            let mut bytes = [0; PAGE];
            read_at(&file, root.offset, &mut bytes).unwrap();
            let offset = file.metadata().unwrap().len().max(24576);
            write_at(&file, offset, &bytes).unwrap();
            protected = reader(&file, 0).with_minimum_offset(24576);
            assert!(protected.get(Root { offset, ..root }, &key).is_err());
        }
    }
}

#[test]
fn distinct_long_keys_are_loaded_on_demand_and_crc_checked() {
    fn assert_send<T: Send>() {}
    assert_send::<Reader>();
    let (_dir, file) = fixture();
    let updates: BTreeMap<_, _> = (0..40u64)
        .map(|id| (id.to_be_bytes().repeat(16), value(id)))
        .collect();
    let root = apply(
        &file,
        &reader(&file, 1024 * 1024),
        Root::default(),
        &updates,
    )
    .unwrap();
    let read = reader(&file, 1024 * 1024);
    let node = read.node(root).unwrap();
    let damaged_key_offset = node.entries[5].key.offset;
    drop(node);
    assert_eq!(
        read.key_reads.get(),
        0,
        "opening a page must not fetch unrelated long keys"
    );
    let query = 20u64.to_be_bytes().repeat(16);
    assert_eq!(read.get(root, &query).unwrap(), Some(value(20)));
    assert_eq!(read.key_reads.get(), 1);
    for _ in 0..100 {
        assert_eq!(read.get(root, &query).unwrap(), Some(value(20)));
    }
    assert_eq!(
        read.key_reads.get(),
        1,
        "repeated lookup should reuse the verified key"
    );
    assert_eq!(read.page_reads.get(), 1);
    assert_cache_accounting(&read);
    write_at(&file, damaged_key_offset + 20, &[0xff]).unwrap();
    let read = reader(&file, 1024 * 1024);
    assert_eq!(read.get(root, &query).unwrap(), Some(value(20)));
    assert!(read.get(root, &5u64.to_be_bytes().repeat(16)).is_err());
}

#[test]
fn ambiguous_long_prefixes_still_validate_full_order() {
    let (_dir, file) = fixture();
    let updates: BTreeMap<_, _> = (0..40u64)
        .map(|id| {
            let mut key = vec![b'x'; 128];
            key.extend_from_slice(&id.to_be_bytes());
            (key, value(id))
        })
        .collect();
    let root = apply(
        &file,
        &reader(&file, 1024 * 1024),
        Root::default(),
        &updates,
    )
    .unwrap();
    let read = reader(&file, 1024 * 1024);
    read.node(root).unwrap();
    assert_eq!(
        read.key_reads.get(),
        1,
        "adjacent ambiguous keys share one positional read"
    );
    for (key, value) in &updates {
        assert_eq!(read.get(root, key).unwrap(), Some(*value));
    }
    assert_eq!(
        read.key_reads.get(),
        1,
        "adjacent ambiguous keys share one positional read"
    );
    let mut bytes = [0; PAGE];
    read_at(&file, root.offset, &mut bytes).unwrap();
    for i in 0..LEAF_ENTRY {
        bytes.swap(HEADER + i, HEADER + LEAF_ENTRY + i);
    }
    repair_crc(&mut bytes);
    write_at(&file, root.offset, &bytes).unwrap();
    assert!(
        reader(&file, 1024 * 1024).node(root).is_err(),
        "even a repaired page CRC must not hide unsorted keys"
    );
}

#[test]
fn compact_branches_preserve_split_boundaries_and_old_roots() {
    let (_dir, file) = fixture();
    // One more than a full root's leaf capacity forces a second branch level.
    let count = fanout(PageFormat::Append, 0) * fanout(PageFormat::Append, 1) + 1;
    let initial: BTreeMap<_, _> = (0..count as u64)
        .map(|id| ((id * 2 + 2).to_be_bytes().to_vec(), value(id)))
        .collect();
    let old = apply(
        &file,
        &reader(&file, 1024 * 1024),
        Root::default(),
        &initial,
    )
    .unwrap();
    let pinned = reader(&file, 1024 * 1024);
    assert_eq!(pinned.node(old).unwrap().height, 2);
    let mut changes: BTreeMap<_, _> = initial
        .keys()
        .step_by(49)
        .map(|key| (key.clone(), value(u64::MAX)))
        .collect();
    changes.insert(0u64.to_be_bytes().to_vec(), value(7)); // new global minimum
    let root = apply(&file, &pinned, old, &changes).unwrap();
    let read = reader(&file, 1024 * 1024);
    // Keep the complete height-two tree and update set under Miri, while
    // querying both sides of every leaf boundary and every changed key.
    // Native/ASan still query all keys and all interleaved misses.
    let check_id = |id: usize| {
        !cfg!(miri)
            || id < 2
            || id + 2 >= count
            || id.is_multiple_of(fanout(PageFormat::Append, 0))
            || (id + 1).is_multiple_of(fanout(PageFormat::Append, 0))
            || id.is_multiple_of(49)
    };
    for (id, (key, before)) in initial.iter().enumerate() {
        if !check_id(id) {
            continue;
        }
        assert_eq!(pinned.get(old, key).unwrap(), Some(*before));
        assert_eq!(
            read.get(root, key).unwrap(),
            Some(*changes.get(key).unwrap_or(before))
        );
    }
    for id in 0..=count as u64 {
        if !check_id(id as usize) {
            continue;
        }
        assert_eq!(read.get(root, &(id * 2 + 1).to_be_bytes()).unwrap(), None);
    }
    assert_eq!(read.get(root, &0u64.to_be_bytes()).unwrap(), Some(value(7)));
    assert_eq!(pinned.get(old, &0u64.to_be_bytes()).unwrap(), None);
    let mut bytes = [0; PAGE];
    read_at(&file, root.offset, &mut bytes).unwrap();
    bytes[HEADER + 28..HEADER + 36].copy_from_slice(&root.offset.to_le_bytes());
    repair_crc(&mut bytes);
    write_at(&file, root.offset, &bytes).unwrap();
    assert!(
        reader(&file, 1024 * 1024)
            .get(root, &0u64.to_be_bytes())
            .is_err()
    );
}

#[test]
fn mixed_page_and_key_eviction_stays_bounded() {
    let (_dir, file) = fixture();
    let updates: BTreeMap<_, _> = (0..500u64)
        .map(|id| (id.to_be_bytes().repeat(16), value(id)))
        .collect();
    let root = apply(
        &file,
        &reader(&file, 1024 * 1024),
        Root::default(),
        &updates,
    )
    .unwrap();
    for budget in [1024, 8192, 16384] {
        let read = reader(&file, budget);
        // Preserve all 500 stored long keys and all cache budgets. Miri
        // samples the same distributed permutation twice; native/ASan
        // still check both complete permutations. The sample traverses
        // more leaf pages than any of these caches can retain.
        let probes = if cfg!(miri) { 64u64 } else { 500 };
        for _ in 0..2 {
            for id in (0..probes).map(|n| n * 137 % 500) {
                assert_eq!(
                    read.get(root, &id.to_be_bytes().repeat(16)).unwrap(),
                    Some(value(id))
                );
                assert_cache_accounting(&read);
            }
        }
    }
}

#[test]
fn previous_page_format_is_rejected() {
    let (_dir, file) = fixture();
    let updates = BTreeMap::from([(b"key".to_vec(), value(1))]);
    let root = apply(
        &file,
        &reader(&file, 1024 * 1024),
        Root::default(),
        &updates,
    )
    .unwrap();
    let mut bytes = [0; PAGE];
    read_at(&file, root.offset, &mut bytes).unwrap();
    bytes[..8].copy_from_slice(b"VIXPAGE1");
    repair_crc(&mut bytes);
    write_at(&file, root.offset, &bytes).unwrap();
    assert!(reader(&file, 1024 * 1024).get(root, b"key").is_err());
}
