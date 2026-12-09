//! How many reads a `KeyedBatch` asks the kernel for. One test per binary:
//! the count comes from this process's `/proc/self/io`, which every thread
//! shares.
#![cfg(all(target_os = "linux", feature = "integrity"))]

use varlit::{KeyedBatch, KeyedStorage, VarlitFile, VarlitKeyedBlock, varlit_format};

varlit_format! {
    pub format Records {
        magic: b"KBATCHKB"; version: 1; endian: little; integrity: crc32;
        keyed_storage: in_place;
        blocks {
            variable Record(id = 1, key = [id]) { id: u64, body: Vec<u8>, }
        }
    }
}

fn read_calls() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").expect("/proc/self/io");
    io.lines()
        .find_map(|line| line.strip_prefix("syscr: "))
        .and_then(|v| v.trim().parse().ok())
        .expect("syscr")
}

fn spread(i: u64) -> u64 {
    i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 1
}

/// How a batch is handed over.
#[derive(Clone, Copy, Debug)]
enum Way {
    /// `put_keyed_many` with batches ordered this many keys at a time.
    Many(u32),
    /// `put_keyed_many` of the batch sorted by the caller.
    Sorted,
    /// A `KeyedBatch`.
    Batch,
}

/// Reads, and page buffer hits, of keyed puts of `ids` to a file of 40 000
/// keys, handed over in one batch `way`.
fn batch_reads(dir: &std::path::Path, way: Way, ids: &[u64]) -> varlit::Result<(u64, u64)> {
    let order = match way {
        Way::Many(order) => order,
        _ => KeyedStorage::DEFAULT_BATCH_ORDER,
    };
    let spec = Records::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE.with_batch_order(order))
        .with_ring_bytes(4 << 20);
    let path = dir.join(format!("keyed-{way:?}"));
    let mut file = VarlitFile::create(spec, &path)?;
    let mut sorted: Vec<u64> = (0..40_000).map(spread).collect();
    sorted.sort_unstable();
    for chunk in sorted.chunks(5000) {
        let records: Vec<Record> = chunk
            .iter()
            .map(|id| Record {
                id: *id,
                body: vec![1; 48],
            })
            .collect();
        file.put_keyed_many(&records)?;
    }
    file.sync()?;
    drop(file);
    let mut file = VarlitFile::open(spec, &path)?;
    let mut records: Vec<Record> = ids
        .iter()
        .map(|id| Record {
            id: *id,
            body: vec![2; 48],
        })
        .collect();
    let mut batch = KeyedBatch::<Record>::new(
        spec,
        Vec::with_capacity(1 << 20),
        Vec::with_capacity(ids.len()),
    )?;
    if matches!(way, Way::Sorted) {
        records.sort_by_key(|record| record.id);
    }
    if matches!(way, Way::Batch) {
        for record in &records {
            batch.push(record)?;
        }
    }
    let hits = file.keyed_storage_stats()?.page_hits;
    let before = read_calls();
    match way {
        Way::Batch => file.put_keyed_batch(&mut batch)?,
        _ => file.put_keyed_many(&records)?,
    }
    let calls = read_calls() - before;
    let hits = file.keyed_storage_stats()?.page_hits - hits;
    let mut out = Record {
        id: 0,
        body: Vec::new(),
    };
    for record in &records {
        assert!(file.get_keyed::<Record>(&record.key(), &mut out)?);
        assert_eq!(out.body, record.body);
    }
    eprintln!("{way:?}: {calls} reads, {hits} page buffer hits");
    Ok((calls, hits))
}

/// A `KeyedBatch` larger than the order `put_keyed_many` sorts through reads
/// each leaf it touches once, as the same batch sorted by the caller does,
/// and fewer times than `put_keyed_many` ordering it a chunk at a time; and
/// it finds most keys in the leaf it holds, without the root-to-leaf search
/// that a key-ordered `put_keyed_many` makes for each key.
#[test]
fn a_keyed_batch_reads_each_leaf_once() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let ids: Vec<u64> = (0..8000)
        .map(|i| spread(i * 5 + 3) % 40_000)
        .map(spread)
        .collect();
    let (batch, batch_hits) = batch_reads(dir.path(), Way::Batch, &ids)?;
    let (sorted, sorted_hits) = batch_reads(dir.path(), Way::Sorted, &ids)?;
    let (chunked, _) = batch_reads(dir.path(), Way::Many(500), &ids)?;
    assert!(
        batch <= sorted + 4,
        "a keyed batch read {batch} times, the batch sorted by the caller {sorted}"
    );
    assert!(
        batch * 2 < chunked,
        "a keyed batch read {batch} times, the batch ordered 500 keys at a time {chunked}"
    );
    assert!(
        batch_hits * 3 < sorted_hits * 2,
        "a keyed batch hit the page buffers {batch_hits} times, the sorted batch {sorted_hits}"
    );
    Ok(())
}
