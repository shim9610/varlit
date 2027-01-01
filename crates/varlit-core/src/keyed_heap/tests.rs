use std::collections::BTreeMap;

use super::heap::{KeyedHeap as Heap, Tuning};
use super::{MAX_BUDGET, MIN_BUDGET, PAGE_BYTES, State};
use crate::matrix_tiles::ring_store::RingStore;
use crate::matrix_tiles::store::memory::MemStore;
use crate::matrix_tiles::store::{TileSource, TileStore};
use crate::matrix_tiles::view::RingReader;

/// The heap with the ring it owns, called as a keyed-only file calls it.
struct KeyedHeap {
    heap: Heap,
    ring: RingStore,
}

impl core::ops::Deref for KeyedHeap {
    type Target = Heap;
    fn deref(&self) -> &Heap {
        &self.heap
    }
}

impl KeyedHeap {
    fn create(
        store: &mut dyn TileStore,
        ring: u64,
        ratio: u16,
        budget: u64,
        tuning: Tuning,
    ) -> crate::Result<Self> {
        let (heap, ring) = Heap::create(store, ring, ratio, budget, [7; 16], tuning)?;
        Ok(Self { heap, ring })
    }
    fn open(store: &mut dyn TileStore, meta: u64, tuning: Tuning) -> crate::Result<Self> {
        let (heap, ring) = Heap::open(store, meta, tuning)?;
        Ok(Self { heap, ring })
    }
    fn put(
        &mut self,
        store: &mut dyn TileStore,
        block: u32,
        key: &[u8],
        value: &[u8],
    ) -> crate::Result<()> {
        self.heap.put(store, &mut self.ring, block, key, value)
    }
    fn delete(&mut self, store: &mut dyn TileStore, block: u32, key: &[u8]) -> crate::Result<bool> {
        self.heap.delete(store, &mut self.ring, block, key)
    }
    fn publish(&mut self, store: &mut dyn TileStore) -> crate::Result<u64> {
        self.heap.publish(store, &mut self.ring)
    }
    fn find(
        &self,
        store: &dyn TileSource,
        block: u32,
        key: &[u8],
    ) -> crate::Result<Option<super::heap::Found>> {
        self.heap.find(store, &self.ring, block, key)
    }
    fn read_payload(
        &self,
        store: &dyn TileSource,
        found: &super::heap::Found,
        out: &mut [u8],
    ) -> crate::Result<()> {
        self.heap.read_payload(store, &self.ring, found, out)
    }
    fn seek(
        &self,
        store: &dyn TileSource,
        block: u32,
        from: Option<(&[u8], bool)>,
    ) -> crate::Result<Option<super::tree::Cursor>> {
        self.heap.seek(store, &self.ring, block, from)
    }
    fn scan(
        &self,
        store: &dyn TileSource,
        cursor: super::tree::Cursor,
        visit: &mut super::tree::Visit<'_>,
    ) -> crate::Result<()> {
        self.heap.scan(store, &self.ring, cursor, visit)
    }
    fn check_consistency(&self, store: &dyn TileSource) -> Result<(), String> {
        self.heap.check_consistency(store, &self.ring)
    }
}

/// A keyed reader with its own ring reader.
struct KeyedReader {
    keyed: super::reader::KeyedReader,
    ring: RingReader,
}

impl KeyedReader {
    fn open(store: &dyn TileSource, meta: u64) -> crate::Result<Self> {
        let (keyed, ring) = super::reader::KeyedReader::open(store, meta, false)?;
        Ok(Self { keyed, ring })
    }
    fn trusted(store: &dyn TileSource, meta: u64) -> crate::Result<Self> {
        let mut reader = Self::open(store, meta)?;
        reader.keyed.set_verify(false);
        Ok(reader)
    }
    fn follow(&mut self, store: &dyn TileSource) -> crate::Result<bool> {
        self.keyed.follow(store, &mut self.ring)
    }
    fn get(
        &mut self,
        store: &dyn TileSource,
        block: u32,
        buf: &mut Vec<u8>,
        key_at: usize,
        max: u64,
        encode: &mut dyn FnMut(&mut Vec<u8>) -> crate::Result<()>,
    ) -> crate::Result<bool> {
        self.keyed.get(
            store,
            &mut self.ring,
            super::reader::Lookup {
                block_id: block,
                key_at,
                max_payload: max,
            },
            buf,
            encode,
        )
    }
}

const RING: u64 = 1 << 20;
const BUDGET: u64 = super::DEFAULT_BUDGET;
/// Small tree pages: deep trees from a few thousand keys. Two of the
/// largest cells still fit a page.
const SMALL_PAGES: Tuning = Tuning {
    node_bytes: 2400,
    ..Tuning::DEFAULT
};

type Model = BTreeMap<(u32, Vec<u8>), Vec<u8>>;

fn create(store: &mut MemStore, budget: u64, tuning: Tuning) -> KeyedHeap {
    KeyedHeap::create(store, RING, 50, budget, tuning).unwrap()
}

fn get(heap: &KeyedHeap, store: &MemStore, block: u32, key: &[u8]) -> Option<Vec<u8>> {
    let found = heap.find(store, block, key).unwrap()?;
    let mut out = vec![0u8; found.payload_len() as usize];
    heap.read_payload(store, &found, &mut out).unwrap();
    Some(out)
}

fn check(heap: &KeyedHeap, store: &MemStore, model: &Model) {
    for ((block, key), value) in model {
        assert_eq!(
            get(heap, store, *block, key).as_deref(),
            Some(&value[..]),
            "block {block} key {key:?}"
        );
    }
    assert_eq!(heap.state().keys, model.len() as u64);
}

fn consistent(heap: &KeyedHeap, store: &MemStore, when: &str) {
    if let Err(error) = heap.check_consistency(store) {
        panic!("{when}: {error}: {:?}", heap.stats);
    }
}

fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn value(len: usize, fill: u64) -> Vec<u8> {
    (0..len).map(|i| (i as u64 ^ fill) as u8).collect()
}

#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn puts_deletes_and_reopens_match_a_model_across_splits() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, SMALL_PAGES);
    let mut model = Model::new();
    let mut state = 1u64;
    for round in 0..4u64 {
        for step in 0..1500u64 {
            let key = (random(&mut state) % 3000).to_le_bytes().to_vec();
            let block = 1 + (random(&mut state) % 2) as u32;
            if random(&mut state).is_multiple_of(5) {
                let removed = heap.delete(&mut store, block, &key).unwrap();
                assert_eq!(removed, model.remove(&(block, key)).is_some());
            } else {
                let len = match random(&mut state) % 8 {
                    0 => 6000,
                    1 => 1100,
                    _ => (random(&mut state) % 300) as usize,
                };
                let bytes = value(len, round * 10_000 + step);
                heap.put(&mut store, block, &key, &bytes).unwrap();
                model.insert((block, key), bytes);
            }
        }
        heap.publish(&mut store).unwrap();
        if round % 2 == 1 {
            heap = KeyedHeap::open(&mut store, heap.meta, SMALL_PAGES).unwrap();
        }
        check(&heap, &store, &model);
        consistent(&heap, &store, &format!("round {round}"));
    }
    assert!(heap.height(1).unwrap() >= 3, "{:?}", heap.state());
}

/// Values of every length, around every boundary a cell and an overflow
/// chain have, and keys long enough to spill into overflow pages, read back.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn values_and_keys_of_any_length_round_trip() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    let mut model = Model::new();
    let data = super::tree::OVERFLOW_DATA as usize;
    let lengths = [
        0,
        1,
        1000,
        1012,
        1013,
        1100,
        data,
        data + 256,
        data + 1500,
        3 * data + 7,
        1 << 20,
    ];
    for (index, len) in lengths.into_iter().enumerate() {
        let key = (index as u64).to_be_bytes().to_vec();
        let bytes = value(len, index as u64);
        heap.put(&mut store, 1, &key, &bytes).unwrap();
        model.insert((1, key), bytes);
    }
    // Long keys sharing long prefixes: separators that spill too.
    for index in 0..40u64 {
        let mut key = vec![b'k'; 5000];
        key.extend_from_slice(&index.to_be_bytes());
        let bytes = value(64, index);
        heap.put(&mut store, 2, &key, &bytes).unwrap();
        model.insert((2, key), bytes);
    }
    let mut huge = vec![7u8; 150_000];
    huge.push(1);
    heap.put(&mut store, 3, &huge, b"huge key").unwrap();
    model.insert((3, huge), b"huge key".to_vec());
    check(&heap, &store, &model);
    consistent(&heap, &store, "written");
    heap.publish(&mut store).unwrap();
    let heap = KeyedHeap::open(&mut store, heap.meta, Tuning::DEFAULT).unwrap();
    check(&heap, &store, &model);
    consistent(&heap, &store, "reopened");
}

/// Long keys on small pages: interior pages fill with spilled separators.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn long_keys_build_deep_trees() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, SMALL_PAGES);
    let mut model = Model::new();
    let mut state = 5u64;
    for step in 0..3000u64 {
        let mut key = vec![b'p'; 300 + (random(&mut state) % 300) as usize];
        key.extend_from_slice(&random(&mut state).to_be_bytes());
        let bytes = value((random(&mut state) % 200) as usize, step);
        heap.put(&mut store, 1, &key, &bytes).unwrap();
        model.insert((1, key), bytes);
        if step % 3 == 0 {
            let victim = model
                .keys()
                .nth((random(&mut state) % model.len() as u64) as usize)
                .cloned();
            if let Some((block, key)) = victim {
                assert!(heap.delete(&mut store, block, &key).unwrap());
                model.remove(&(block, key));
            }
        }
    }
    check(&heap, &store, &model);
    consistent(&heap, &store, "after the steps");
    assert!(heap.height(1).unwrap() >= 3, "{:?}", heap.state());
}

/// Every key rewritten round after round, with values of new sizes: the
/// pages freed are taken again, and the storage stops growing.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn rewriting_every_key_does_not_grow_the_storage() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, MIN_BUDGET, Tuning::DEFAULT);
    let mut state = 11u64;
    let mut settled = 0;
    for round in 0..18u64 {
        for id in 0..600u64 {
            let len = 64 + (random(&mut state) % 6000) as usize;
            heap.put(&mut store, 1, &id.to_le_bytes(), &value(len, round))
                .unwrap();
        }
        heap.publish(&mut store).unwrap();
        if round == 8 {
            settled = heap.state().pages;
            consistent(&heap, &store, "round 8");
        }
    }
    consistent(&heap, &store, "after the rounds");
    let pages = heap.state().pages;
    assert!(
        pages <= settled + settled / 10,
        "{pages} pages, {settled} at round 8: {:?} {:?}",
        heap.stats,
        heap.state()
    );
    assert!(heap.stats.pages_reused > 0, "{:?}", heap.stats);
}

/// Deleting most keys merges and frees leaves; their pages wait in the free
/// list, and new keys take them before any block is added.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn deletes_shrink_the_tree_and_new_keys_reuse_the_pages() {
    let mut store = MemStore::new();
    // One round for all the deletes: a crash shows the state before them.
    let mut heap = create(&mut store, super::MAX_BUDGET, SMALL_PAGES);
    let mut model = Model::new();
    for key in 0..20_000u64 {
        let bytes = value(20, key);
        heap.put(&mut store, 1, &key.to_be_bytes(), &bytes).unwrap();
        model.insert((1, key.to_be_bytes().to_vec()), bytes);
    }
    heap.publish(&mut store).unwrap();
    let peak = *heap.state();
    let published = model.clone();
    for key in 0..20_000u64 {
        if key % 50 != 0 {
            assert!(heap.delete(&mut store, 1, &key.to_be_bytes()).unwrap());
            model.remove(&(1, key.to_be_bytes().to_vec()));
        }
        if key % 2000 == 0 {
            consistent(&heap, &store, &format!("delete {key}"));
        }
    }
    assert!(
        heap.state().leaves * 4 <= peak.leaves,
        "{:?} after, {peak:?} at the peak",
        heap.state()
    );
    check(&heap, &store, &model);
    consistent(&heap, &store, "after the deletes");
    let pending = store.writes_since_sync();
    for keep in (0..pending).step_by((pending / 40).max(1)) {
        let mut crashed = store.crashed(keep, 3);
        let reopened = KeyedHeap::open(&mut crashed, heap.meta, SMALL_PAGES).unwrap();
        check(&reopened, &crashed, &published);
        consistent(&reopened, &crashed, &format!("crash at write {keep}"));
    }
    heap.publish(&mut store).unwrap();
    let mut heap = KeyedHeap::open(&mut store, heap.meta, SMALL_PAGES).unwrap();
    check(&heap, &store, &model);
    // As many new keys as there were: the free pages are taken first.
    for key in 20_000..39_000u64 {
        let bytes = value(20, key);
        heap.put(&mut store, 1, &key.to_be_bytes(), &bytes).unwrap();
        model.insert((1, key.to_be_bytes().to_vec()), bytes);
    }
    heap.publish(&mut store).unwrap();
    check(&heap, &store, &model);
    consistent(&heap, &store, "after growing again");
    assert!(
        heap.state().pages <= peak.pages + peak.pages / 10,
        "{:?} after growing again, {peak:?} at the peak",
        heap.state()
    );
}

/// A crash at any write after a publication leaves exactly the published
/// state once the writer reopens; a crash at any write of the publication
/// leaves one of the two generations whole.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_crash_after_any_write_keeps_a_publication_whole() {
    let mut store = MemStore::new();
    // A ring the second generation fits in: it must stay one publication.
    let mut heap = KeyedHeap::create(&mut store, 8 << 20, 50, BUDGET, SMALL_PAGES).unwrap();
    let mut model = Model::new();
    for key in 0..300u64 {
        let bytes = value(50 + key as usize % 2000, key);
        heap.put(&mut store, 1, &key.to_le_bytes(), &bytes).unwrap();
        model.insert((1, key.to_le_bytes().to_vec()), bytes);
    }
    heap.publish(&mut store).unwrap();
    heap.ring.checkpoint(&mut store, u64::MAX).unwrap();
    let meta = heap.meta;
    // A second generation that rewrites, deletes, splits and merges.
    let mut next = model.clone();
    for key in 0..400u64 {
        if key % 3 == 0 {
            heap.delete(&mut store, 1, &key.to_le_bytes()).unwrap();
            next.remove(&(1, key.to_le_bytes().to_vec()));
        } else {
            let bytes = value(900 + key as usize, key + 1);
            heap.put(&mut store, 1, &key.to_le_bytes(), &bytes).unwrap();
            next.insert((1, key.to_le_bytes().to_vec()), bytes);
        }
    }
    let pending = store.writes_since_sync();
    assert!(pending > 0);
    for keep in (0..pending).step_by((pending / 40).max(1)) {
        for torn in [0usize, 5] {
            let mut crashed = store.crashed(keep, torn);
            let heap = KeyedHeap::open(&mut crashed, meta, SMALL_PAGES).unwrap();
            check(&heap, &crashed, &model);
            consistent(&heap, &crashed, &format!("crash at write {keep}"));
        }
    }
    heap.publish(&mut store).unwrap();
    let pending = store.writes_since_sync();
    for keep in 0..=pending {
        let mut crashed = store.crashed(keep, 3);
        let reopened = KeyedHeap::open(&mut crashed, meta, SMALL_PAGES).unwrap();
        let shows = |model: &Model| {
            reopened.state().keys == model.len() as u64
                && model.iter().all(|((block, key), value)| {
                    get(&reopened, &crashed, *block, key).as_deref() == Some(&value[..])
                })
        };
        assert!(
            shows(&model) || shows(&next),
            "crash at publication write {keep}"
        );
        consistent(
            &reopened,
            &crashed,
            &format!("crash at publication write {keep}"),
        );
    }
}

/// Reopens every crash `keeps` picks of the writes since the last barrier
/// and checks that each shows one of `models` whole.
/// The crashes that lose or keep a single write are tried for one write in
/// so many: those whose index leaves the given remainder for the given
/// divisor.
fn check_crashes(
    store: &MemStore,
    meta: u64,
    models: &[&Model],
    when: &str,
    (one_in, turn): (usize, usize),
) {
    let pending = store.writes_since_sync();
    let mut keeps: Vec<Box<dyn Fn(usize) -> bool>> = vec![
        Box::new(|_| false),
        Box::new(|_| true),
        Box::new(|i| i % 2 == 0),
        Box::new(|i| i % 2 == 1),
        Box::new(move |i| i + 1 == pending),
    ];
    // Every write but one, and every write alone.
    for skip in (0..pending.min(24)).filter(|skip| skip % one_in == turn) {
        keeps.push(Box::new(move |i| i != skip));
        keeps.push(Box::new(move |i| i == skip));
    }
    for (n, keep) in keeps.iter().enumerate() {
        let mut crashed = store.crashed_keeping(&**keep);
        let reopened = KeyedHeap::open(&mut crashed, meta, SMALL_PAGES).unwrap();
        let shows = |model: &Model| {
            reopened.state().keys == model.len() as u64
                && model.iter().all(|((block, key), value)| {
                    get(&reopened, &crashed, *block, key).as_deref() == Some(&value[..])
                })
        };
        assert!(
            models.iter().any(|model| shows(model)),
            "{when}, crash {n}: no whole publication"
        );
        consistent(&reopened, &crashed, &format!("{when}, crash {n}"));
    }
}

/// Stages generation `generation` of a history: puts and deletes of about a
/// third of the ring, under a round.
fn stage_generation(
    heap: &mut KeyedHeap,
    store: &mut MemStore,
    model: &mut Model,
    seed: &mut u64,
    generation: u64,
) {
    let before = heap.ring.published();
    let ops = 40 + random(seed) as usize % 70;
    for _ in 0..ops {
        let key = random(seed) % 400;
        if random(seed).is_multiple_of(5) {
            heap.delete(store, 1, &key.to_le_bytes()).unwrap();
            model.remove(&(1, key.to_le_bytes().to_vec()));
        } else {
            let bytes = value(100 + (random(seed) % 3000) as usize, generation);
            heap.put(store, 1, &key.to_le_bytes(), &bytes).unwrap();
            model.insert((1, key.to_le_bytes().to_vec()), bytes);
        }
    }
    assert_eq!(heap.ring.published(), before, "a round was published");
}

/// Opens a read-only handle on every power loss [`check_crashes`] tries, and
/// on ones that tear a ring header as well, with no writer in between: it
/// shows one of `models` whole, never pages of a later generation under the
/// roots of an earlier one.
fn check_readers(store: &MemStore, meta: u64, models: &[&Model], when: &str) {
    let pending = store.writes_since_sync();
    let header = |index: usize| store.0.borrow().since_sync[index].1.starts_with(b"VRNG");
    let headers: Vec<usize> = (0..pending).filter(|&index| header(index)).collect();
    let mut crashes: Vec<(String, MemStore)> = Vec::new();
    for skip in (0..pending.min(24)).step_by(4) {
        crashes.push((
            format!("write {skip} lost"),
            store.crashed_keeping(&|i| i != skip),
        ));
    }
    crashes.push((
        "every header lost".into(),
        store.crashed_keeping(&|i| !header(i)),
    ));
    if let Some(&last) = headers.last() {
        // A header may straddle two sectors: one torn, the others lost.
        crashes.push((
            "the last header torn".into(),
            store.crashed_cutting(&|i, len| match (header(i), i == last) {
                (true, true) => 0..46,
                (true, false) => 0..0,
                (false, _) => 0..len,
            }),
        ));
    }
    // Either header slot alone: a power loss can lose the header written
    // last and tear the one written after it into the other slot, and the
    // slot left is then all a reader has. Ring space a checkpoint freed is
    // written over, so the slot must not still name frames in it.
    let durable = store.0.borrow().durable.clone();
    let slots: Vec<usize> = (0..durable.len().saturating_sub(4))
        .filter(|&at| durable[at..].starts_with(b"VRNG"))
        .take(2)
        .collect();
    if let [first, second] = slots[..]
        && second - first == 128
    {
        for (lost, name) in [(first, "first"), (second, "second")] {
            let crashed = store.crashed_keeping(&|i| !header(i));
            crashed.0.borrow_mut().bytes[lost..lost + 128].fill(0);
            crashes.push((format!("only the header slot not {name} left"), crashed));
        }
    }
    for (what, crashed) in &crashes {
        let mut reader = KeyedReader::open(crashed, meta).unwrap();
        let mut shows = |model: &Model| {
            model.iter().all(|((_, key), value)| {
                matches!(read(&mut reader, crashed, key), Ok(Some(found)) if found == *value)
            })
        };
        assert!(
            models.iter().any(|model| shows(model)),
            "{when}, {what}: a reader sees no whole publication"
        );
    }
}

/// Checkpoints settle on the barriers of the publications after them. A
/// crash keeps any subset of the writes since the last barrier, as a device
/// may make them durable in any order: whichever it keeps, while a
/// checkpoint settles or not, before, inside or after a publication, the
/// file shows a publication whole, the last one or, inside one, the next. A
/// reader opened before any writer repairs the file shows a whole one too,
/// one of the last three.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_crash_keeping_any_writes_while_checkpoints_settle_shows_a_whole_publication() {
    const GENERATIONS: u64 = 24;
    // A ring of one segment checkpoints and settles; one that may grow to
    // four takes segments first, and crashes land while it grows too.
    // `fail` crashes inside that generation's publication, at its first
    // barrier, and ends the history there, returning what the crash left.
    // The history that does not fail checks the same crash in every
    // generation, on a copy of the store taken at that barrier.
    // `bound` lets a checkpoint stop after one publication.
    let history = |fail: Option<u64>, segments: usize, bound: Option<u64>| -> Vec<MemStore> {
        let mut store = MemStore::new();
        let mut heap = create(&mut store, BUDGET, SMALL_PAGES);
        heap.ring.set_max_segments(segments);
        heap.ring.set_checkpoint_bytes(bound);
        let meta = heap.meta;
        let (mut model, mut last, mut seed) = (Model::new(), Model::new(), 7u64);
        let (mut second, mut third) = (Model::new(), Model::new());
        let mut inside = Vec::new();
        for generation in 0..GENERATIONS {
            stage_generation(&mut heap, &mut store, &mut model, &mut seed, generation);
            if fail == Some(generation) {
                store.fail_sync_in(1);
                assert!(heap.publish(&mut store).is_err());
                return vec![store];
            }
            if fail.is_some() {
                heap.publish(&mut store).unwrap();
                continue;
            }
            // The writes lost or kept alone: inside the publication one in
            // two, before and after it one in four, moving on by one with
            // each generation.
            let turn = generation as usize;
            let sample = (4, turn % 4);
            let when = format!("generation {generation} staged");
            check_crashes(&store, meta, &[&last], &when, sample);
            check_readers(&store, meta, &[&last, &second, &third], &when);
            store.copy_before_sync_in(1);
            heap.publish(&mut store).unwrap();
            let crashed = store.take_before_sync().unwrap();
            let when = format!("inside publication {generation}");
            check_crashes(&crashed, meta, &[&last, &model], &when, (2, turn % 2));
            check_readers(&crashed, meta, &[&last, &second, &third], &when);
            inside.push(crashed);
            let when = format!("generation {generation} published");
            check_crashes(&store, meta, &[&model], &when, sample);
            check_readers(&store, meta, &[&model, &last, &second], &when);
            third = second;
            second = last;
            last = model.clone();
        }
        if segments == 1 {
            assert!(
                heap.ring.stats.checkpoints >= 4,
                "too few checkpoints to settle: {:?}",
                heap.ring.stats
            );
        } else {
            assert!(heap.ring.stats.segments > 0, "{:?}", heap.ring.stats);
        }
        inside
    };
    // Two histories differ only in the session identifier each writer
    // draws, so the stores are compared by where and how much was written.
    let same = |a: &MemStore, b: &MemStore| {
        let (a, b) = (a.0.borrow(), b.0.borrow());
        let shape = |shared: &crate::matrix_tiles::store::memory::Shared| {
            shared
                .since_sync
                .iter()
                .map(|(at, bytes)| (*at, bytes.len()))
                .collect::<Vec<_>>()
        };
        a.bytes.len() == b.bytes.len()
            && a.durable.len() == b.durable.len()
            && a.syncs == b.syncs
            && shape(&a) == shape(&b)
    };
    for (segments, bound) in [(1, None), (4, None), (1, Some(1))] {
        let inside = history(None, segments, bound);
        // The copy is what a publication that fails at that barrier leaves.
        for generation in [0, GENERATIONS / 2, GENERATIONS - 1] {
            let failed = history(Some(generation), segments, bound);
            assert!(
                same(&failed[0], &inside[generation as usize]),
                "generation {generation}: a failed publication leaves another store"
            );
        }
    }
}

fn read(reader: &mut KeyedReader, store: &MemStore, key: &[u8]) -> crate::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    let found = reader.get(store, 1, &mut out, 0, u64::MAX, &mut |buf| {
        buf.clear();
        buf.extend_from_slice(key);
        Ok(())
    })?;
    Ok(found.then_some(out))
}

/// A handle's read of one key's value in parts: from an offset, through a
/// buffer.
type PartsRead<'a> =
    dyn FnMut(u64, &mut [u8], &mut super::tree::Part<'_>) -> crate::Result<Option<u64>> + 'a;

/// The parts a handle gives of `key`'s value from `from` through a buffer
/// of `buf` bytes, joined, at most `most` of them, and the length it
/// returned.
fn parts(
    read: &mut PartsRead<'_>,
    from: u64,
    buf: usize,
    most: usize,
) -> crate::Result<(Option<u64>, Vec<u8>)> {
    let mut buf = vec![0u8; buf];
    let mut out = Vec::new();
    let mut taken = 0usize;
    let len = read(from, &mut buf, &mut |len, at, bytes| {
        assert_eq!(at, from + out.len() as u64);
        assert!(at + bytes.len() as u64 <= len);
        out.extend_from_slice(bytes);
        taken += 1;
        Ok(taken < most)
    })?;
    Ok((len, out))
}

/// A value read in parts is the value, from every offset around the bytes
/// a leaf keeps and the pages of its chain, for a key the leaf holds whole
/// and for one long enough that the value starts inside the chain; on the
/// writer and on a reader. A reader refuses a value past its limit before
/// any part.
#[test]
#[cfg_attr(miri, ignore = "thousands of page reads; run natively")]
fn a_value_is_read_in_parts_from_any_offset() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    let data = super::tree::OVERFLOW_DATA as usize;
    let long_key = vec![b'k'; 5000];
    let cases: [(&[u8], usize); 5] = [
        (b"none", 0),
        (b"short", 700),
        (b"edge", data + 256),
        (b"long", 5 * data + 300),
        (&long_key, 3 * data + 17),
    ];
    for (index, (key, len)) in cases.iter().enumerate() {
        heap.put(&mut store, 1, key, &value(*len, index as u64))
            .unwrap();
    }
    heap.publish(&mut store).unwrap();
    let mut reader = KeyedReader::open(&store, heap.meta).unwrap();
    for (index, (key, len)) in cases.iter().enumerate() {
        let expected = value(*len, index as u64);
        let of = |max_payload| super::tree::ValueOf {
            block_id: 1,
            key,
            max_payload,
        };
        let mut from_writer = |from: u64, buf: &mut [u8], visit: &mut super::tree::Part<'_>| {
            heap.heap
                .value_parts(&store, &heap.ring, of(u64::MAX), from, buf, visit)
        };
        let mut from_reader = |from: u64, buf: &mut [u8], visit: &mut super::tree::Part<'_>| {
            reader
                .keyed
                .value_parts(&store, &mut reader.ring, of(*len as u64), from, buf, visit)
        };
        let reads: [&mut PartsRead<'_>; 2] = [&mut from_writer, &mut from_reader];
        for read in reads {
            for buf in [1, 100, data - 1, data, data + 1, 3 * data, 1 << 16] {
                // Offsets around what a leaf keeps, each page's ends
                // (wherever the chain starts) and the value's end.
                let around = [0, 1, 255, 256, 257, 1023, 1024, 1025];
                let offsets = (0..=*len + 2).filter(|from| {
                    around.contains(from)
                        || around.iter().any(|at| (from + at) % data < 3)
                        || from + 3 > *len
                });
                // A byte at a time for two pages' worth from each offset.
                let most = if buf == 1 { 2 * data } else { usize::MAX };
                for from in offsets {
                    let (seen, bytes) = parts(read, from as u64, buf, most).unwrap();
                    assert_eq!(seen, Some(*len as u64));
                    let start = from.min(*len);
                    let end = (*len).min(start.saturating_add(most.saturating_mul(buf)));
                    assert!(
                        bytes == expected[start..end],
                        "value of {len} bytes from {from} through {buf}"
                    );
                }
                let (seen, bytes) = parts(read, 0, buf, usize::MAX).unwrap();
                assert_eq!(seen, Some(*len as u64));
                assert!(bytes == expected, "value of {len} bytes through {buf}");
            }
            // An empty buffer reads no part and still gives the length.
            let seen = read(0, &mut [], &mut |_, _, _| panic!("no part")).unwrap();
            assert_eq!(seen, Some(*len as u64));
        }
        if *len > 0 {
            let refused = reader.keyed.value_parts(
                &store,
                &mut reader.ring,
                of(*len as u64 - 1),
                0,
                &mut [0u8; 8],
                &mut |_, _, _| panic!("no part of a value past the limit"),
            );
            assert!(
                matches!(refused, Err(crate::Error::LimitExceeded { .. })),
                "{refused:?}"
            );
        }
    }
    let absent = super::tree::ValueOf {
        block_id: 1,
        key: b"absent",
        max_payload: u64::MAX,
    };
    let mut buf = [0u8; 8];
    let mut none = |_: u64, _: u64, _: &[u8]| -> crate::Result<bool> { panic!("no record") };
    assert_eq!(
        heap.heap
            .value_parts(&store, &heap.ring, absent, 0, &mut buf, &mut none)
            .unwrap(),
        None
    );
    let other = super::tree::ValueOf {
        block_id: 9,
        ..absent
    };
    assert_eq!(
        reader
            .keyed
            .value_parts(&store, &mut reader.ring, other, 0, &mut buf, &mut none)
            .unwrap(),
        None
    );
}

#[test]
fn a_reader_keeps_its_generation_until_it_follows() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    heap.put(&mut store, 1, b"k", b"one").unwrap();
    heap.publish(&mut store).unwrap();
    let mut reader = KeyedReader::open(&store, heap.meta).unwrap();
    heap.put(&mut store, 1, b"k", b"two, longer").unwrap();
    heap.put(&mut store, 1, b"new", b"x").unwrap();
    assert_eq!(
        read(&mut reader, &store, b"k").unwrap().as_deref(),
        Some(&b"one"[..])
    );
    heap.publish(&mut store).unwrap();
    assert_eq!(
        read(&mut reader, &store, b"k").unwrap().as_deref(),
        Some(&b"one"[..])
    );
    assert_eq!(read(&mut reader, &store, b"new").unwrap(), None);
    assert!(reader.follow(&store).unwrap());
    assert_eq!(
        read(&mut reader, &store, b"k").unwrap().as_deref(),
        Some(&b"two, longer"[..])
    );
    assert_eq!(
        read(&mut reader, &store, b"new").unwrap().as_deref(),
        Some(&b"x"[..])
    );
}

/// A reader whose snapshot uses pages the writer has since freed and taken
/// again never reads the new contents as its own: it reads its own values
/// or expires.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_reader_never_sees_pages_taken_again() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, MIN_BUDGET, SMALL_PAGES);
    for key in 0..500u64 {
        heap.put(&mut store, 1, &key.to_le_bytes(), &value(5000, key))
            .unwrap();
    }
    heap.publish(&mut store).unwrap();
    let mut reader = KeyedReader::open(&store, heap.meta).unwrap();
    for round in 1..6u64 {
        for key in 0..500u64 {
            heap.put(
                &mut store,
                1,
                &key.to_le_bytes(),
                &value(5000, key + 1000 * round),
            )
            .unwrap();
        }
        heap.publish(&mut store).unwrap();
    }
    assert!(heap.stats.pages_reused > 0, "{:?}", heap.stats);
    let mut expired = false;
    for key in 0..500u64 {
        match read(&mut reader, &store, &key.to_le_bytes()) {
            Ok(Some(found)) => assert_eq!(found, value(5000, key), "key {key}"),
            Err(crate::Error::SnapshotExpired { .. }) => expired = true,
            other => panic!("key {key}: {other:?}"),
        }
    }
    assert!(expired, "pages were taken again under the reader");
    reader.follow(&store).unwrap();
    assert_eq!(
        read(&mut reader, &store, &7u64.to_le_bytes()).unwrap(),
        Some(value(5000, 7 + 5000))
    );
}

/// A page freed by one publication is taken again by the next, before
/// any checkpoint: its new bytes go through the ring, so a reader holding
/// an older generation still reads that generation's values, without
/// expiring, and the storage does not grow with the rewrites.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn freed_pages_are_taken_again_at_once_under_an_older_reader() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    for key in 0..8u64 {
        heap.put(&mut store, 1, &key.to_le_bytes(), &value(9000, key))
            .unwrap();
    }
    heap.publish(&mut store).unwrap();
    let mut reader = KeyedReader::open(&store, heap.meta).unwrap();
    let pages = heap.heap.state().pages;
    for round in 1..4u64 {
        for key in 0..8u64 {
            heap.put(
                &mut store,
                1,
                &key.to_le_bytes(),
                &value(9000, key + 1000 * round),
            )
            .unwrap();
        }
        heap.publish(&mut store).unwrap();
        assert_eq!(heap.ring.stats.checkpoints, 0, "round {round}");
        for key in 0..8u64 {
            assert_eq!(
                read(&mut reader, &store, &key.to_le_bytes()).unwrap(),
                Some(value(9000, key)),
                "round {round}, key {key}"
            );
        }
    }
    assert!(heap.heap.stats.pages_reused > 0, "{:?}", heap.heap.stats);
    // Each rewrite frees what the one before took: two generations' pages.
    assert!(
        heap.heap.state().pages <= 2 * pages + 4,
        "{pages} -> {}",
        heap.heap.state().pages
    );
    reader.follow(&store).unwrap();
    assert_eq!(
        read(&mut reader, &store, &3u64.to_le_bytes()).unwrap(),
        Some(value(9000, 3 + 3000))
    );
}

/// Keys loaded in order fill their leaves; rewriting them with values of
/// other sizes then moves cells between neighbours instead of splitting
/// every leaf that overflows, so the leaves stay mostly full (a split
/// alone leaves two half pages).
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn rewrites_of_other_sizes_keep_leaves_full() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    let keys = 5_000u64;
    let mut state = 9u64;
    for key in 0..keys {
        let len = 100 + (random(&mut state) % 400) as usize;
        heap.put(&mut store, 1, &key.to_be_bytes(), &value(len, key))
            .unwrap();
    }
    heap.publish(&mut store).unwrap();
    for round in 0..5u64 {
        for _ in 0..keys {
            let key = random(&mut state) % keys;
            let len = 100 + (random(&mut state) % 400) as usize;
            heap.put(&mut store, 1, &key.to_be_bytes(), &value(len, round))
                .unwrap();
        }
        heap.publish(&mut store).unwrap();
    }
    consistent(&heap, &store, "after rewrites");
    let state = heap.heap.state();
    let fill = state.record_bytes as f64 / (state.leaves * PAGE_BYTES) as f64;
    assert!(heap.heap.stats.shifts > 0, "{:?}", heap.heap.stats);
    // Splitting alone leaves them about half full here (0.49); moving
    // cells to neighbours first, about two thirds (0.69).
    assert!(fill > 0.65, "leaves {fill:.2} full: {:?}", heap.heap.stats);
}

/// The live pages of each kind in a heap built without frees: every page
/// on a page boundary of a heap block whose magic names a page kind.
fn pages_by_kind(store: &MemStore) -> BTreeMap<&'static [u8; 4], Vec<u64>> {
    let shared = store.0.borrow();
    let mut pages: BTreeMap<&'static [u8; 4], Vec<u64>> = BTreeMap::new();
    for &(kind, at, len) in &shared.appends {
        if kind != crate::matrix_tiles::RecordKind::Heap {
            continue;
        }
        let mut page = at.next_multiple_of(PAGE_BYTES);
        while page + PAGE_BYTES <= at + len {
            let start = page as usize;
            let magic = &shared.bytes[start + 16..start + 20];
            for kind in [
                super::node::LEAF_MAGIC,
                super::node::INTERIOR_MAGIC,
                super::tree::OVERFLOW_MAGIC,
            ] {
                if magic == kind {
                    pages.entry(kind).or_default().push(page);
                }
            }
            page += PAGE_BYTES;
        }
    }
    pages
}

/// A copy of `store` with bit `bit` of the byte at `at` flipped.
fn flipped(store: &MemStore, at: u64, bit: u8) -> MemStore {
    let copy = store.truncated(store.len());
    copy.0.borrow_mut().bytes[at as usize] ^= 1 << bit;
    copy
}

/// A key and what reading it gave.
type KeyRead = (Vec<u8>, crate::Result<Option<Vec<u8>>>);

/// Every key's read through `reader`: its value, or the error.
fn read_all(reader: &mut KeyedReader, store: &MemStore, model: &Model) -> Vec<KeyRead> {
    model
        .keys()
        .map(|(_, key)| (key.clone(), read(reader, store, key)))
        .collect()
}

/// A flipped bit in any part of a leaf, an interior page or an overflow
/// page in place: a checking reader and the writer report the page
/// damaged and never return a wrong value; a trusting reader reads on, so
/// a flipped value byte comes back flipped, with no error.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_flipped_bit_in_a_page_in_place_is_reported_unless_trusted() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    let mut model = Model::new();
    for key in 0..600u64 {
        // Mostly records held in their leaf; every seventh continues in
        // one or more overflow pages.
        let len = if key % 7 == 0 {
            3000 + key as usize * 10
        } else {
            40 + key as usize % 300
        };
        let bytes = value(len, key);
        heap.put(&mut store, 1, &key.to_be_bytes(), &bytes).unwrap();
        model.insert((1, key.to_be_bytes().to_vec()), bytes);
    }
    heap.publish(&mut store).unwrap();
    heap.ring.checkpoint_all(&mut store).unwrap();
    let meta = heap.meta;
    let pages = pages_by_kind(&store);
    let kinds = [
        (super::node::LEAF_MAGIC, super::tree::TREE_CRC_AT),
        (super::node::INTERIOR_MAGIC, super::tree::TREE_CRC_AT),
        (super::tree::OVERFLOW_MAGIC, super::tree::OVERFLOW_CRC_AT),
    ];
    for (magic, crc_at) in kinds {
        let page = pages[magic][0];
        // The magic, the counts or the next page, the checksum itself, the
        // first entries or data, the middle and the last byte.
        for offset in [16, 20, crc_at, 40, 2048, 4095] {
            for bit in [0, 7] {
                let at = page + offset as u64;
                let damaged = flipped(&store, at, bit);
                let what = format!(
                    "{} page {page}, byte {offset}, bit {bit}",
                    String::from_utf8_lossy(magic)
                );
                let mut reader = KeyedReader::open(&damaged, meta).unwrap();
                let reads = read_all(&mut reader, &damaged, &model);
                let mut errors = 0;
                for (key, read) in &reads {
                    match read {
                        Ok(found) => assert_eq!(
                            found.as_ref(),
                            model.get(&(1, key.clone())),
                            "{what}: a checking reader returned a wrong value"
                        ),
                        Err(crate::Error::InvalidCanonicalEncoding(_)) => errors += 1,
                        Err(error) => panic!("{what}: {error:?}"),
                    }
                }
                assert!(errors > 0, "{what}: no read reported the damage");
                // The writer reads the same pages.
                let writer = KeyedHeap::open(&mut damaged.clone(), meta, Tuning::DEFAULT);
                let failed = match writer {
                    Err(_) => true,
                    Ok(writer) => model.keys().any(|(_, key)| {
                        let read = writer.find(&damaged, 1, key).and_then(|found| {
                            let found = found.expect("every key is there");
                            let mut out = vec![0u8; found.payload_len() as usize];
                            writer.read_payload(&damaged, &found, &mut out)
                        });
                        read.is_err()
                    }),
                };
                assert!(failed, "{what}: the writer read every key");
            }
        }
    }
    // A trusting reader reads an overflow page's flipped value byte as it
    // is, with no error.
    let page = pages[super::tree::OVERFLOW_MAGIC][0];
    let damaged = flipped(&store, page + 2048, 0);
    let mut reader = KeyedReader::trusted(&damaged, meta).unwrap();
    let reads = read_all(&mut reader, &damaged, &model);
    assert!(reads.iter().all(|(_, read)| read.is_ok()), "{reads:?}");
    let wrong = reads
        .iter()
        .filter(|(key, read)| read.as_ref().unwrap().as_ref() != model.get(&(1, key.clone())))
        .count();
    assert_eq!(wrong, 1, "a trusting reader read the flipped byte back");
}

/// Random puts, deletes, publications and reopens: the storage is
/// consistent and every key reads back.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn random_histories_stay_consistent() {
    for seed in 1..=3u64 {
        let mut store = MemStore::new();
        let mut heap = create(&mut store, MIN_BUDGET, SMALL_PAGES);
        let meta = heap.meta;
        let mut model = Model::new();
        let mut published = Model::new();
        let mut state = seed;
        for step in 0..3000u32 {
            let roll = random(&mut state) % 100;
            let key = (random(&mut state) % 300).to_le_bytes().to_vec();
            if roll < 70 {
                let len = match random(&mut state) % 10 {
                    0 => 100_000,
                    1..=3 => 4_000,
                    _ => (random(&mut state) % 600) as usize,
                };
                let bytes = value(len, random(&mut state));
                let generation = heap.ring.published();
                heap.put(&mut store, 1, &key, &bytes).unwrap();
                // A put that ends a round publishes what came with it.
                model.insert((1, key), bytes);
                if heap.ring.published() != generation {
                    published = model.clone();
                }
            } else if roll < 88 {
                let generation = heap.ring.published();
                let removed = heap.delete(&mut store, 1, &key).unwrap();
                let expected = model.remove(&(1, key.clone())).is_some();
                assert_eq!(removed, expected, "seed {seed} step {step}");
                if heap.ring.published() != generation {
                    published = model.clone();
                }
            } else if roll < 97 {
                heap.publish(&mut store).unwrap();
                published = model.clone();
            } else {
                // Unpublished changes are lost; a reopened writer starts
                // from the last publication.
                heap = KeyedHeap::open(&mut store, meta, SMALL_PAGES).unwrap();
                model = published.clone();
            }
            if step % 75 == 0 {
                consistent(&heap, &store, &format!("seed {seed} step {step}"));
            }
        }
        check(&heap, &store, &model);
        consistent(&heap, &store, &format!("seed {seed} at the end"));
    }
}

#[test]
fn a_few_puts_and_deletes_match_a_model() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    let mut model = Model::new();
    for (key, len) in [(1u64, 5usize), (2, 70), (3, 0), (1, 200), (4, 33)] {
        let bytes = value(len, key);
        heap.put(&mut store, 1, &key.to_le_bytes(), &bytes).unwrap();
        model.insert((1, key.to_le_bytes().to_vec()), bytes);
    }
    assert!(heap.delete(&mut store, 1, &2u64.to_le_bytes()).unwrap());
    model.remove(&(1, 2u64.to_le_bytes().to_vec()));
    assert!(!heap.delete(&mut store, 1, &9u64.to_le_bytes()).unwrap());
    heap.publish(&mut store).unwrap();
    check(&heap, &store, &model);
    let reopened = KeyedHeap::open(&mut store, heap.meta, Tuning::DEFAULT).unwrap();
    check(&reopened, &store, &model);
    consistent(&reopened, &store, "reopened");
}

/// The state's layout is little-endian whatever the platform.
#[test]
fn the_state_layout_is_the_same_bytes_on_every_platform() {
    let state = State {
        keys: 3,
        pages: 2,
        leaves: 1,
        free: 1,
        free_head: 2 * PAGE_BYTES,
        free_tail: 2 * PAGE_BYTES,
        ..State::default()
    };
    let encoded = state.encode();
    assert_eq!(&encoded[16..24], &3u64.to_le_bytes());
    assert_eq!(&encoded[56..64], &1u64.to_le_bytes());
    assert_eq!(State::decode(&encoded).unwrap(), state);
}

/// Each block type has its own tree under the first branch: the same key
/// bytes in two types are two records, and a file holds up to 64 types.
#[test]
fn block_types_have_their_own_trees() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    let types = super::MAX_TYPES as u32;
    for block in 0..types {
        heap.put(&mut store, block * 7, b"same key", &block.to_le_bytes())
            .unwrap();
    }
    assert!(matches!(
        heap.put(&mut store, types * 7, b"same key", b"x"),
        Err(crate::Error::LimitExceeded { .. })
    ));
    heap.publish(&mut store).unwrap();
    let heap = KeyedHeap::open(&mut store, heap.meta, Tuning::DEFAULT).unwrap();
    for block in 0..types {
        assert_eq!(
            get(&heap, &store, block * 7, b"same key").as_deref(),
            Some(&block.to_le_bytes()[..])
        );
    }
    assert_eq!(get(&heap, &store, 3, b"same key"), None);
    assert_eq!(heap.state().keys, u64::from(types));
    consistent(&heap, &store, "64 types");
}

/// Every record of `block` from `from` on, in the order a scan visits them.
fn scan_all(
    heap: &KeyedHeap,
    store: &MemStore,
    block: u32,
    from: Option<(&[u8], bool)>,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut seen = Vec::new();
    let Some(cursor) = heap.seek(store, block, from).unwrap() else {
        return seen;
    };
    heap.scan(store, cursor, &mut |ctx, page, at, body| {
        let key_len = body.key.len as usize;
        let mut record = vec![0u8; key_len + body.value_len as usize];
        super::tree::read_held(ctx, page, at, body, 0, &mut record)?;
        let value = record.split_off(key_len);
        seen.push((record, value));
        Ok(true)
    })
    .unwrap();
    seen
}

/// Scans visit a type's records in key order from any start, across leaves
/// of deep trees, overflowing keys and values, and other types' records.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn scans_visit_records_in_key_order_from_any_start() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, MAX_BUDGET, SMALL_PAGES);
    let mut model = Model::new();
    let mut state = 5u64;
    // Leaves that share their cells with neighbours stay fuller, so the
    // tree needs more keys to be three levels deep.
    for step in 0..16000u64 {
        let block = 1 + (random(&mut state) % 3) as u32;
        let mut key = (random(&mut state) % 10000).to_be_bytes().to_vec();
        if step % 97 == 0 {
            key.extend(std::iter::repeat_n(b'k', 3000));
        }
        if random(&mut state).is_multiple_of(4) {
            heap.delete(&mut store, block, &key).unwrap();
            model.remove(&(block, key));
        } else {
            let len = if step % 89 == 0 {
                9000
            } else {
                (random(&mut state) % 200) as usize
            };
            let bytes = value(len, step);
            heap.put(&mut store, block, &key, &bytes).unwrap();
            model.insert((block, key), bytes);
        }
    }
    assert!(heap.height(1).unwrap() >= 3, "{:?}", heap.height(1));
    let records = |block: u32, from: Option<(&[u8], bool)>| -> Vec<(Vec<u8>, Vec<u8>)> {
        model
            .range((block, Vec::new())..(block + 1, Vec::new()))
            .filter(|((_, key), _)| match from {
                None => true,
                Some((from, true)) => key.as_slice() >= from,
                Some((from, false)) => key.as_slice() > from,
            })
            .map(|((_, key), value)| (key.clone(), value.clone()))
            .collect()
    };
    for round in 0..2 {
        for block in 1..=3u32 {
            assert_eq!(scan_all(&heap, &store, block, None), records(block, None));
            for probe in [0u64, 1, 777, 2500, 4999, 5000] {
                let start = probe.to_be_bytes();
                for inclusive in [true, false] {
                    let from = Some((&start[..], inclusive));
                    assert_eq!(
                        scan_all(&heap, &store, block, from),
                        records(block, from),
                        "round {round} block {block} from {probe} inclusive {inclusive}"
                    );
                }
            }
        }
        assert!(scan_all(&heap, &store, 9, None).is_empty());
        heap.publish(&mut store).unwrap();
        heap = KeyedHeap::open(&mut store, heap.meta, SMALL_PAGES).unwrap();
    }
    // A scan stops when its visitor says so.
    let cursor = heap.seek(&store, 1, None).unwrap().unwrap();
    let mut visited = 0;
    heap.scan(&store, cursor, &mut |_, _, _, _| {
        visited += 1;
        Ok(visited < 5)
    })
    .unwrap();
    assert_eq!(visited, 5);
}

/// A round is charged what it writes, not a page per change: putting keys in
/// order fills each leaf with many records before it is written, so 100 000
/// small puts (about 6 MB of pages) under a 1 MiB budget publish a handful
/// of rounds, not one per 256 puts.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn rounds_are_charged_the_pages_they_write() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, MIN_BUDGET, Tuning::DEFAULT);
    for key in 0..100_000u64 {
        heap.put(&mut store, 1, &key.to_be_bytes(), &value(44, key))
            .unwrap();
    }
    assert!((3..=20).contains(&heap.stats.rounds), "{:?}", heap.stats);
    heap.publish(&mut store).unwrap();
    assert_eq!(
        get(&heap, &store, 1, &77_777u64.to_be_bytes()),
        Some(value(44, 77_777))
    );
}

/// Keyed storage opened on a ring its metadata does not name (in a file
/// with a matrix, another ring than the matrix's) is refused, not read.
#[test]
fn keyed_storage_on_another_ring_is_refused() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    heap.put(&mut store, 1, b"k", b"v").unwrap();
    heap.publish(&mut store).unwrap();
    let head = store
        .append_zeroed(crate::matrix_tiles::RecordKind::Meta, &[], 8)
        .unwrap();
    let mut other = RingStore::create(&mut store, RING, head).unwrap();
    assert!(Heap::open_on(&mut store, &mut other, heap.meta, Tuning::DEFAULT).is_err());
    let mut own =
        RingStore::open(&mut store, (heap.ring.ring.base, heap.ring.ring.len), head).unwrap();
    assert!(Heap::open_on(&mut store, &mut own, heap.meta, Tuning::DEFAULT).is_ok());
}

/// Every overflow page in the store whose checksum holds: `(offset, page)`.
fn overflow_pages(store: &MemStore) -> Vec<(u64, Vec<u8>)> {
    let mut found = Vec::new();
    let mut at = 0u64;
    while at + 4096 <= store.len() {
        let mut page = vec![0u8; 4096];
        store.read_at(at, &mut page).unwrap();
        if &page[16..20] == super::tree::OVERFLOW_MAGIC
            && super::tree::check(&page, at, true).is_ok()
        {
            found.push((at, page));
        }
        at += 8;
    }
    found
}

/// A record whose overflow chain was made to loop, or to end early, is
/// refused when it is replaced or deleted: freeing its pages ends.
#[test]
fn freeing_an_overflow_chain_that_loops_or_ends_early_is_an_error() {
    for looped in [true, false] {
        let mut store = MemStore::new();
        let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
        let data = super::tree::OVERFLOW_DATA as usize;
        heap.put(&mut store, 1, b"long", &value(3 * data, 1))
            .unwrap();
        heap.publish(&mut store).unwrap();
        for round in 0..4u64 {
            heap.put(&mut store, 1, &round.to_be_bytes(), b"more")
                .unwrap();
            heap.publish(&mut store).unwrap();
        }
        let pages = overflow_pages(&store);
        assert!(pages.len() >= 3, "{}", pages.len());
        // The first page of the chain is the one no other page names.
        let next = |page: &[u8]| u64::from_le_bytes(page[24..32].try_into().unwrap());
        let (head, mut page) = pages
            .iter()
            .find(|(at, _)| pages.iter().all(|(_, other)| next(other) != *at))
            .cloned()
            .unwrap();
        let link = if looped { head } else { super::NO_PAGE };
        page[24..32].copy_from_slice(&link.to_le_bytes());
        super::tree::seal(&mut page, head, true);
        store.write_at(head, &page).unwrap();
        let mut heap = KeyedHeap::open(&mut store, heap.meta, Tuning::DEFAULT).unwrap();
        assert!(
            heap.delete(&mut store, 1, b"long").is_err(),
            "looped {looped}"
        );
    }
}

/// The fixed metadata carries the creation identity under its checksum, and
/// an intact record of another layout version is named as that, not as
/// damage.
#[test]
fn fixed_metadata_keeps_its_creation_identity_and_names_another_version() {
    let mut fixed = super::Fixed::new(50, MIN_BUDGET).unwrap();
    fixed.ring = (4096, crate::matrix_tiles::wal::MIN_RING);
    fixed.creation = [9; 16];
    let mut bytes = fixed.encode();
    assert_eq!(super::Fixed::decode(&bytes).unwrap(), fixed);
    // A record written before the identity existed has zeros there.
    fixed.creation = [0; 16];
    assert_eq!(super::Fixed::decode(&fixed.encode()).unwrap(), fixed);

    // A record that ends in a log region area carries the next version: the
    // same fixed part, and a record of either layout is refused by its
    // version where the format declares the other. Storage this build
    // creates carries the versions whose pages have an identity; a record
    // of the versions before them reads as one whose pages have none.
    assert_eq!(super::LOG_META_VERSION, super::META_VERSION + 1);
    assert_eq!(super::ID_META_VERSION, super::LOG_META_VERSION + 1);
    assert_eq!(super::ID_LOG_META_VERSION, super::ID_META_VERSION + 1);
    assert_eq!(super::LOG_META_LEN, super::META_LEN + 624);
    assert!(fixed.identity);
    assert_eq!(bytes[4..6], super::ID_META_VERSION.to_le_bytes());
    for identity in [true, false] {
        let mut plain = fixed;
        plain.identity = identity;
        let mut with_area = plain;
        with_area.log = true;
        let plain_version = if identity {
            super::ID_META_VERSION
        } else {
            super::META_VERSION
        };
        let area_version = if identity {
            super::ID_LOG_META_VERSION
        } else {
            super::LOG_META_VERSION
        };
        assert_eq!(plain.encode()[4..6], plain_version.to_le_bytes());
        assert_eq!(super::Fixed::decode(&plain.encode()).unwrap(), plain);
        let mut area_bytes = with_area.encode();
        assert_eq!(area_bytes[4..6], area_version.to_le_bytes());
        assert_eq!(super::Fixed::decode(&area_bytes).unwrap(), with_area);
        // The version is the only difference, and it is under the checksum.
        area_bytes[4..6].copy_from_slice(&plain_version.to_le_bytes());
        assert!(super::Fixed::decode(&area_bytes).is_err());
        assert_eq!(area_bytes[6..56], plain.encode()[6..56]);
        for (record, declared) in [(with_area, false), (plain, true)] {
            assert!(matches!(
                record.require_log(declared),
                Err(crate::Error::StorageVersionMismatch { storage: "keyed storage", expected, actual })
                    if expected == super::Fixed::version_for(declared, identity)
                        && actual == super::Fixed::version_for(record.log, identity)
            ));
            assert_eq!(record.require_log(record.log).unwrap(), record);
        }
    }

    let other = super::ID_LOG_META_VERSION + 1;
    bytes[4..6].copy_from_slice(&other.to_le_bytes());
    assert!(matches!(
        super::Fixed::decode(&bytes),
        Err(crate::Error::InvalidCanonicalEncoding(_))
    ));
    let crc = crc32fast::hash(&bytes[..56]);
    bytes[56..60].copy_from_slice(&crc.to_le_bytes());
    assert!(matches!(
        super::Fixed::decode(&bytes),
        Err(crate::Error::StorageVersionMismatch { storage: "keyed storage", actual, .. })
            if actual == other
    ));
}

/// The memory store with records framed as a file frames them (32 bytes
/// besides the payload), which a log region's chunks need.
struct Framed(MemStore);

impl TileSource for Framed {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> crate::Result<()> {
        self.0.read_at(offset, buf)
    }
    fn len(&self) -> crate::Result<u64> {
        TileSource::len(&self.0)
    }
}

impl TileStore for Framed {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> crate::Result<()> {
        self.0.write_at(offset, bytes)
    }
    fn append_zeroed(
        &mut self,
        kind: crate::matrix_tiles::RecordKind,
        prefix: &[u8],
        len: u64,
    ) -> crate::Result<u64> {
        self.0.append_zeroed(kind, prefix, len)
    }
    fn append_hole(
        &mut self,
        kind: crate::matrix_tiles::RecordKind,
        len: u64,
    ) -> crate::Result<(u64, u64)> {
        // The memory store's 16-byte header, then 16 more bytes of framing.
        let at = self.0.append_zeroed(kind, &[], len + 16)?;
        Ok((at + 16, 32))
    }
    fn record_limit(&self) -> u64 {
        1 << 20
    }
    fn sync(&mut self) -> crate::Result<()> {
        self.0.sync()
    }
}

/// Keyed storage that holds its file's log region area: the metadata record
/// is longer by the area and carries the next version, the region is laid
/// out with it, no round publishes by itself, and one publication of the
/// ring carries the region's tail entry and the keyed changes. A record of
/// either layout is refused where the other is declared.
#[test]
fn storage_with_a_log_region_area_publishes_with_the_region() {
    use crate::matrix_tiles::log_io::LogWriter;
    const WITH_AREA: Tuning = Tuning {
        log_region: true,
        ..Tuning::DEFAULT
    };
    let mut store = Framed(MemStore::new());
    let mut heap = KeyedHeap::create(&mut store, RING, 50, MIN_BUDGET, WITH_AREA).unwrap();
    let meta = heap.meta;
    let mut fixed = [0u8; 64];
    store.read_at(meta, &mut fixed).unwrap();
    assert_eq!(fixed[4..6], super::ID_LOG_META_VERSION.to_le_bytes());
    let area = meta + super::META_LOG_AREA_AT;
    let taken = [(meta - 16, meta + super::LOG_META_LEN)];
    let mut log = LogWriter::open(&heap.ring, &store, area, &taken).unwrap();
    assert_eq!(log.region().tail.records, 0);
    assert_ne!(log.region().chunk(0), 0, "chunk 0 is laid out at create");
    assert!(log.region().chunk(0) >= meta + super::LOG_META_LEN);

    // More keyed changes than the budget of a round, and a log record.
    let generation = heap.ring.published();
    for key in 0..40_000u64 {
        heap.put(&mut store, 1, &key.to_be_bytes(), &value(44, key))
            .unwrap();
    }
    assert_eq!(heap.stats.rounds, 0, "{:?}", heap.stats);
    assert_eq!(heap.ring.published(), generation);
    let record = [7u8; 100];
    log.write(&mut heap.ring, &mut store, 0, &record).unwrap();
    log.note_appended(100, 1, 0, 5).unwrap();
    log.stage_tail(&mut heap.ring, &mut store, 6).unwrap();
    heap.publish(&mut store).unwrap();
    assert_eq!(heap.ring.published(), generation + 1);

    // Both are there for the next writer and for a reader.
    let heap = KeyedHeap::open(&mut store, meta, WITH_AREA).unwrap();
    let log = LogWriter::open(&heap.ring, &store, area, &taken).unwrap();
    assert_eq!((log.region().tail.end, log.region().tail.records), (100, 1));
    assert_eq!(log.region().next_sequence, 6);
    assert_eq!(
        heap.find(&store, 1, &39_999u64.to_be_bytes())
            .unwrap()
            .map(|found| found.payload_len()),
        Some(value(44, 39_999).len() as u64)
    );
    let (reader, mut ring) = super::reader::KeyedReader::open(&store, meta, true).unwrap();
    assert_eq!(reader.state().keys, 40_000);
    let region = crate::matrix_tiles::log_region::read_log_region(
        area,
        &mut |at, buf| ring.read(&store, at, buf),
        &crate::matrix_tiles::log_region::LogBounds {
            file_len: TileSource::len(&store).unwrap(),
            taken: &taken,
        },
    )
    .unwrap();
    assert_eq!(region.tail, log.region().tail);

    // The record is refused where no area is declared, and a record
    // without one where it is.
    let mismatch = |result: crate::Result<()>, expected: u16, actual: u16| {
        assert!(
            matches!(
                result,
                Err(crate::Error::StorageVersionMismatch { storage: "keyed storage", expected: e, actual: a })
                    if e == expected && a == actual
            ),
            "{result:?}"
        );
    };
    mismatch(
        KeyedHeap::open(&mut store, meta, Tuning::DEFAULT).map(drop),
        super::ID_META_VERSION,
        super::ID_LOG_META_VERSION,
    );
    mismatch(
        super::reader::KeyedReader::open(&store, meta, false).map(drop),
        super::ID_META_VERSION,
        super::ID_LOG_META_VERSION,
    );
    let mut plain = MemStore::new();
    let without = create(&mut plain, BUDGET, Tuning::DEFAULT).meta;
    mismatch(
        KeyedHeap::open(&mut plain, without, WITH_AREA).map(drop),
        super::ID_LOG_META_VERSION,
        super::ID_META_VERSION,
    );
    mismatch(
        super::reader::KeyedReader::open(&plain, without, true).map(drop),
        super::ID_LOG_META_VERSION,
        super::ID_META_VERSION,
    );
}

/// Keyed storage with a free list of several pages, every publication in
/// place: the store, the metadata offset and the state as it is stored.
fn settled_with_free_pages() -> (MemStore, u64, State) {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, super::MAX_BUDGET, SMALL_PAGES);
    for key in 0..2_000u64 {
        heap.put(&mut store, 1, &key.to_be_bytes(), &value(20, key))
            .unwrap();
    }
    heap.publish(&mut store).unwrap();
    for key in 0..2_000u64 {
        if key % 50 != 0 {
            assert!(heap.delete(&mut store, 1, &key.to_be_bytes()).unwrap());
        }
    }
    heap.publish(&mut store).unwrap();
    heap.ring.checkpoint_all(&mut store).unwrap();
    let state = stored_state(&store, heap.meta);
    assert_eq!(state, *heap.state());
    assert!(state.free >= 4, "{state:?}");
    (store, heap.meta, state)
}

fn stored_state(store: &MemStore, meta: u64) -> State {
    let mut raw = [0u8; State::FIELDS * 8];
    store
        .read_at(meta + super::META_STATE_AT, &mut raw)
        .unwrap();
    State::decode(&raw).unwrap()
}

/// Writes `fields` over the state in place, without decoding them.
fn store_state(store: &MemStore, meta: u64, fields: &State) {
    let at = (meta + super::META_STATE_AT) as usize;
    let encoded = fields.encode();
    store.0.borrow_mut().bytes[at..at + encoded.len()].copy_from_slice(&encoded);
}

fn stored_roots(store: &MemStore, meta: u64) -> super::Roots {
    let mut raw = [0u8; super::META_ROOTS_LEN as usize];
    store
        .read_at(meta + super::META_ROOTS_AT, &mut raw)
        .unwrap();
    super::Roots::decode(&raw).unwrap()
}

fn store_roots(store: &MemStore, meta: u64, roots: &super::Roots) {
    let at = (meta + super::META_ROOTS_AT) as usize;
    let encoded = roots.encode();
    store.0.borrow_mut().bytes[at..at + encoded.len()].copy_from_slice(&encoded);
}

fn is_corrupt<T>(result: crate::Result<T>) -> bool {
    matches!(result, Err(crate::Error::InvalidCanonicalEncoding(_)))
}

/// Page counts that add up past a `u64` are refused as damage: they are
/// not added up into a number that wraps to the pages carved.
#[test]
fn page_counts_that_overflow_are_refused() {
    let state = State {
        leaves: u64::MAX,
        interiors: 1,
        ..State::default()
    };
    assert!(is_corrupt(State::decode(&state.encode())));
    let state = State {
        leaves: u64::MAX - 1,
        overflow: 1,
        free: 1,
        free_head: PAGE_BYTES,
        free_tail: PAGE_BYTES,
        pages: 0,
        ..State::default()
    };
    assert!(is_corrupt(State::decode(&state.encode())));
}

/// A state whose pages are not on page boundaries is refused.
#[test]
fn state_pages_off_a_page_boundary_are_refused() {
    let good = State {
        pages: 3,
        leaves: 2,
        free: 1,
        free_head: 2 * PAGE_BYTES,
        free_tail: 2 * PAGE_BYTES,
        block_at: 4 * PAGE_BYTES,
        block_pages: 16,
        block_used: 3,
        ..State::default()
    };
    assert_eq!(State::decode(&good.encode()).unwrap(), good);
    for damaged in [
        State {
            free_head: 2 * PAGE_BYTES + 8,
            ..good
        },
        State {
            free_tail: 2 * PAGE_BYTES - 1,
            ..good
        },
        State {
            block_at: 4 * PAGE_BYTES + 512,
            ..good
        },
    ] {
        assert!(is_corrupt(State::decode(&damaged.encode())), "{damaged:?}");
    }
}

/// Roots off a page boundary, and two block types sharing a root page, are
/// refused.
#[test]
fn roots_off_a_page_boundary_or_shared_are_refused() {
    let mut roots = super::Roots::default();
    roots.slots[0] = super::TypeRoot {
        block_id: 1,
        height: 1,
        page: 2 * PAGE_BYTES,
    };
    roots.slots[1] = super::TypeRoot {
        block_id: 2,
        height: 2,
        page: 5 * PAGE_BYTES,
    };
    assert_eq!(super::Roots::decode(&roots.encode()).unwrap(), roots);
    let mut shared = roots;
    shared.slots[1].page = 2 * PAGE_BYTES;
    assert!(is_corrupt(super::Roots::decode(&shared.encode())));
    let mut unaligned = roots;
    unaligned.slots[1].page = 5 * PAGE_BYTES + 16;
    assert!(is_corrupt(super::Roots::decode(&unaligned.encode())));
}

/// A free list that holds more pages than the state counts ends in an
/// error when the pages are taken, not in a count below zero.
#[test]
fn a_free_list_longer_than_its_count_is_an_error() {
    let (store, meta, state) = settled_with_free_pages();
    let short = State {
        free: 1,
        pages: state.pages - (state.free - 1),
        ..state
    };
    store_state(&store, meta, &short);
    let mut store = store;
    let mut heap = KeyedHeap::open(&mut store, meta, SMALL_PAGES).unwrap();
    let mut refused = false;
    for key in 10_000..14_000u64 {
        match heap.put(&mut store, 1, &key.to_be_bytes(), &value(20, key)) {
            Ok(()) => {}
            Err(error) => {
                assert!(is_corrupt::<()>(Err(error)));
                refused = true;
                break;
            }
        }
    }
    assert!(refused, "the pages past the count were taken");
}

/// Counts at the top of a `u64` end a change in an error.
#[test]
fn counts_at_the_top_of_their_range_are_an_error() {
    let (store, meta, state) = settled_with_free_pages();
    // Every page a leaf but the free ones, as many as a `u64` holds.
    let full = State {
        leaves: u64::MAX - state.free,
        interiors: 0,
        overflow: 0,
        pages: u64::MAX,
        ..state
    };
    store_state(&store, meta, &full);
    let mut store = store;
    let mut heap = KeyedHeap::open(&mut store, meta, SMALL_PAGES).unwrap();
    let mut refused = false;
    for key in 10_000..30_000u64 {
        if let Err(error) = heap.put(&mut store, 1, &key.to_be_bytes(), &value(20, key)) {
            assert!(is_corrupt::<()>(Err(error)));
            refused = true;
            break;
        }
    }
    assert!(refused);

    // Record bytes below what a removed record held.
    let (store, meta, state) = settled_with_free_pages();
    store_state(
        &store,
        meta,
        &State {
            record_bytes: 3,
            ..state
        },
    );
    let mut store = store;
    let mut heap = KeyedHeap::open(&mut store, meta, SMALL_PAGES).unwrap();
    assert!(is_corrupt(heap.delete(&mut store, 1, &0u64.to_be_bytes())));
    let mut heap = KeyedHeap::open(&mut store, meta, SMALL_PAGES).unwrap();
    assert!(is_corrupt(heap.put(
        &mut store,
        1,
        &50u64.to_be_bytes(),
        &value(20, 1)
    )));
}

/// Roots, free pages and the open block have to lie inside the file: a
/// writer and a reader refuse, when they open, a state that names pages
/// past its end.
#[test]
fn pages_past_the_end_of_the_file_are_refused_at_open() {
    let (store, meta, state) = settled_with_free_pages();
    let past = store.len().next_multiple_of(PAGE_BYTES);
    let opens = |store: &MemStore| {
        let mut copy = store.truncated(store.len());
        (
            KeyedHeap::open(&mut copy, meta, SMALL_PAGES).map(drop),
            KeyedReader::open(store, meta).map(drop),
        )
    };
    let (writer, reader) = opens(&store);
    writer.unwrap();
    reader.unwrap();

    let roots = stored_roots(&store, meta);
    let mut moved = roots;
    moved.slots[0].page = past;
    store_roots(&store, meta, &moved);
    let (writer, reader) = opens(&store);
    assert!(is_corrupt(writer));
    assert!(is_corrupt(reader));
    // The last page that fits is not refused for where it is.
    moved.slots[0].page = past - 2 * PAGE_BYTES;
    assert!(moved.slots[0].page + PAGE_BYTES <= store.len());
    store_roots(&store, meta, &roots);

    for damaged in [
        State {
            free_head: past,
            ..state
        },
        State {
            free_tail: past,
            ..state
        },
        State {
            block_at: past - PAGE_BYTES,
            block_pages: state.block_pages.max(2),
            ..state
        },
        State {
            block_at: u64::MAX - PAGE_BYTES + 1,
            ..state
        },
    ] {
        store_state(&store, meta, &damaged);
        let (writer, reader) = opens(&store);
        assert!(is_corrupt(writer), "{damaged:?}");
        assert!(is_corrupt(reader), "{damaged:?}");
    }
    store_state(&store, meta, &state);
    let (writer, reader) = opens(&store);
    writer.unwrap();
    reader.unwrap();
}

/// An overflow page named at the top of the offset range is an error where
/// it is followed, in a read and in a removal.
#[test]
fn an_overflow_page_at_the_top_of_the_offset_range_is_an_error() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    let data = super::tree::OVERFLOW_DATA as usize;
    heap.put(&mut store, 1, b"long", &value(3 * data, 1))
        .unwrap();
    heap.publish(&mut store).unwrap();
    heap.ring.checkpoint_all(&mut store).unwrap();
    let pages = overflow_pages(&store);
    let next = |page: &[u8]| u64::from_le_bytes(page[24..32].try_into().unwrap());
    let (head, mut page) = pages
        .iter()
        .find(|(at, _)| pages.iter().all(|(_, other)| next(other) != *at))
        .cloned()
        .unwrap();
    page[24..32].copy_from_slice(&(u64::MAX - 7).to_le_bytes());
    super::tree::seal(&mut page, head, true);
    store.write_at(head, &page).unwrap();
    let mut heap = KeyedHeap::open(&mut store, heap.meta, Tuning::DEFAULT).unwrap();
    let found = heap.find(&store, 1, b"long").unwrap().unwrap();
    let mut out = vec![0u8; found.payload_len() as usize];
    assert!(heap.read_payload(&store, &found, &mut out).is_err());
    assert!(heap.delete(&mut store, 1, b"long").is_err());
}

/// Keyed storage created on another engine's ring appends its metadata after
/// the ring exists. What is staged into it before the first publication goes
/// through the ring: written in place, a crash would show it without the
/// rest of its publication.
#[test]
fn staging_after_a_shared_creation_leaves_the_created_metadata_in_place() {
    let mut store = MemStore::new();
    let mut ring = RingStore::create(&mut store, RING, 0).unwrap();
    let mut heap = Heap::create_on(&mut store, &mut ring, 50, MIN_BUDGET, SMALL_PAGES).unwrap();
    let meta = heap.meta as usize..(heap.meta + crate::keyed_heap::META_LEN) as usize;
    let created = store.0.borrow().bytes[meta.clone()].to_vec();
    for key in 0..200u32 {
        heap.put(&mut store, &mut ring, 1, &key.to_be_bytes(), &[7; 40])
            .unwrap();
    }
    // What a `sync` does before the ring's commit frame.
    heap.stage_publication(&mut store, &mut ring).unwrap();
    assert!(
        store.0.borrow().bytes[meta] == created[..],
        "the open generation's state is in place before its publication"
    );
    ring.publish(&mut store).unwrap();
}

/// A checkpoint the heap starts after a publication costs no barrier of its
/// own: it puts in place only what both header slots already name, and
/// settles on the barriers of the publications that follow. A history of
/// small publications therefore pays one barrier each, however many
/// checkpoints it takes.
#[test]
#[cfg_attr(miri, ignore = "hundreds of ring writes; run natively")]
fn checkpoints_between_small_publications_cost_no_barrier() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, SMALL_PAGES);
    // The first publication also lays out what the heap was created with.
    heap.put(&mut store, 1, &0u64.to_le_bytes(), &value(300, 0))
        .unwrap();
    heap.publish(&mut store).unwrap();
    let before = (heap.ring.stats.barriers, heap.ring.stats.checkpoints);
    const PUBLICATIONS: u64 = 400;
    for generation in 0..PUBLICATIONS {
        for key in 0..4u64 {
            let key = (generation * 4 + key) % 64;
            heap.put(&mut store, 1, &key.to_le_bytes(), &value(300, generation))
                .unwrap();
        }
        heap.publish(&mut store).unwrap();
    }
    let checkpoints = heap.ring.stats.checkpoints - before.1;
    assert!(checkpoints >= 3, "too few checkpoints: {checkpoints}");
    assert_eq!(
        heap.ring.stats.barriers - before.0,
        PUBLICATIONS,
        "{checkpoints} checkpoints"
    );
    for key in 0..64u64 {
        let last = (0..PUBLICATIONS)
            .rev()
            .find(|generation| (0..4).any(|k| (generation * 4 + k) % 64 == key))
            .unwrap();
        assert_eq!(
            get(&heap, &store, 1, &key.to_le_bytes()),
            Some(value(300, last))
        );
    }
}

/// A record whose overflow chain goes on into the chain of another record,
/// or into a tree page, is refused when it is deleted or replaced; the
/// other record stays whole.
#[test]
fn freeing_an_overflow_chain_that_runs_into_other_pages_is_an_error() {
    for into_tree in [false, true] {
        let mut store = MemStore::new();
        let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
        let data = super::tree::OVERFLOW_DATA as usize;
        let other = value(2 * data, 2);
        heap.put(&mut store, 1, b"long", &value(3 * data, 1))
            .unwrap();
        heap.put(&mut store, 1, b"other", &other).unwrap();
        heap.publish(&mut store).unwrap();
        heap.ring.checkpoint_all(&mut store).unwrap();
        let pages = overflow_pages(&store);
        let next = |page: &[u8]| u64::from_le_bytes(page[24..32].try_into().unwrap());
        let chain = |head: u64| {
            let mut chain = vec![head];
            loop {
                let last = *chain.last().unwrap();
                let (_, page) = pages.iter().find(|(at, _)| *at == last).unwrap();
                if next(page) == super::NO_PAGE {
                    return chain;
                }
                chain.push(next(page));
            }
        };
        let chains: Vec<Vec<u64>> = pages
            .iter()
            .filter(|(at, _)| pages.iter().all(|(_, other)| next(other) != *at))
            .map(|(at, _)| chain(*at))
            .collect();
        let long = chains.iter().find(|chain| chain.len() == 3).unwrap();
        let short = chains.iter().find(|chain| chain.len() == 2).unwrap();
        // The last page of the long record's chain names a page more.
        let leaf = pages_by_kind(&store)[super::node::LEAF_MAGIC][0];
        let (edited, link) = if into_tree {
            (long[0], leaf)
        } else {
            (long[2], short[0])
        };
        let (_, mut page) = pages.iter().find(|(at, _)| *at == edited).cloned().unwrap();
        page[24..32].copy_from_slice(&link.to_le_bytes());
        super::tree::seal(&mut page, edited, true);
        store.write_at(edited, &page).unwrap();

        let meta = heap.meta;
        let mut heap = KeyedHeap::open(&mut store, meta, Tuning::DEFAULT).unwrap();
        assert!(
            is_corrupt(heap.delete(&mut store, 1, b"long")),
            "into a tree page: {into_tree}"
        );
        drop(heap);
        let mut heap = KeyedHeap::open(&mut store, meta, Tuning::DEFAULT).unwrap();
        assert!(
            is_corrupt(heap.put(&mut store, 1, b"long", b"short")),
            "into a tree page: {into_tree}"
        );
        drop(heap);
        let heap = KeyedHeap::open(&mut store, meta, Tuning::DEFAULT).unwrap();
        assert_eq!(
            get(&heap, &store, 1, b"other"),
            Some(other.clone()),
            "into a tree page: {into_tree}"
        );
    }
}

/// A reader of one ring does not open keyed storage whose metadata names
/// another ring; a reader of the ring it names does, and reads it.
#[test]
fn a_reader_of_another_ring_does_not_open_the_keyed_storage() {
    let mut store = MemStore::new();
    let mut heap = create(&mut store, BUDGET, Tuning::DEFAULT);
    heap.put(&mut store, 1, b"k", b"v").unwrap();
    heap.publish(&mut store).unwrap();
    let head = store
        .append_zeroed(crate::matrix_tiles::RecordKind::Meta, &[], 8)
        .unwrap();
    let other = RingStore::create(&mut store, RING, head).unwrap();
    let mut wrong = RingReader::open(&store, (other.ring.base, other.ring.len)).unwrap();
    assert!(matches!(
        super::reader::KeyedReader::open_on(&store, &mut wrong, heap.meta),
        Err(crate::Error::InvalidCanonicalEncoding(
            "keyed storage names another ring than the matrix"
        ))
    ));
    let mut own = RingReader::open(&store, (heap.ring.ring.base, heap.ring.ring.len)).unwrap();
    let keyed = super::reader::KeyedReader::open_on(&store, &mut own, heap.meta).unwrap();
    let mut reader = KeyedReader { keyed, ring: own };
    assert_eq!(
        read(&mut reader, &store, b"k").unwrap(),
        Some(b"v".to_vec())
    );
}
