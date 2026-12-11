//! Write-side measurements of the keyed heap: per publication, the page
//! bytes the writer wrote (tree pages written back, overflow pages, free
//! links), the bytes written inside the ring and outside it, and the
//! barriers. Run with `--ignored --nocapture`; prints one line per workload.

use super::*;
use crate::matrix_tiles::store::memory::MemStore;

struct Counting {
    inner: MemStore,
    ring: (u64, u64),
    ring_bytes: u64,
    other_bytes: u64,
    syncs: u64,
}

impl TileSource for Counting {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn len(&self) -> Result<u64> {
        TileSource::len(&self.inner)
    }
}

impl TileStore for Counting {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        if offset >= self.ring.0 && offset < self.ring.0 + self.ring.1 {
            self.ring_bytes += bytes.len() as u64;
        } else {
            self.other_bytes += bytes.len() as u64;
        }
        self.inner.write_at(offset, bytes)
    }
    fn append_zeroed(&mut self, kind: RecordKind, prefix: &[u8], len: u64) -> Result<u64> {
        self.other_bytes += prefix.len() as u64;
        self.inner.append_zeroed(kind, prefix, len)
    }
    fn append_hole(&mut self, kind: RecordKind, len: u64) -> Result<(u64, u64)> {
        self.inner.append_hole(kind, len)
    }
    fn record_limit(&self) -> u64 {
        self.inner.record_limit()
    }
    fn sync(&mut self) -> Result<()> {
        self.syncs += 1;
        self.inner.sync()
    }
}

#[derive(Default, Clone, Copy)]
struct Totals {
    publications: u64,
    page_bytes: u64,
    ring_bytes: u64,
    other_bytes: u64,
    syncs: u64,
    barriers: u64,
}

fn rng(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn key(n: u64) -> [u8; 16] {
    let mut k = [0u8; 16];
    k[..8].copy_from_slice(&n.to_be_bytes());
    k[8..].copy_from_slice(&n.wrapping_mul(0x2545_f491_4f6c_dd1d).to_be_bytes());
    k
}

struct Bench {
    store: Counting,
    heap: KeyedHeap,
    ring: RingStore,
}

impl Bench {
    fn new() -> Self {
        let mut store = Counting {
            inner: MemStore::new(),
            ring: (0, 0),
            ring_bytes: 0,
            other_bytes: 0,
            syncs: 0,
        };
        let (heap, ring) = KeyedHeap::create(
            &mut store,
            super::super::DEFAULT_RING_BYTES,
            50,
            super::super::DEFAULT_BUDGET,
            [1; 16],
            Tuning::DEFAULT,
        )
        .unwrap();
        store.ring = (ring.ring.base, ring.ring.len);
        Self { store, heap, ring }
    }

    /// Publishes, returning what this publication wrote.
    fn publish(&mut self) -> Totals {
        let (ring0, other0, sync0, bar0) = (
            self.store.ring_bytes,
            self.store.other_bytes,
            self.store.syncs,
            self.ring.stats.barriers,
        );
        self.heap
            .nodes
            .flush(&mut self.ring, &mut self.store)
            .unwrap();
        let page_bytes = self.heap.round_bytes + self.heap.nodes.take_written();
        self.heap.publish(&mut self.store, &mut self.ring).unwrap();
        Totals {
            publications: 1,
            page_bytes,
            ring_bytes: self.store.ring_bytes - ring0,
            other_bytes: self.store.other_bytes - other0,
            syncs: self.store.syncs - sync0,
            barriers: self.ring.stats.barriers - bar0,
        }
    }

    fn put(&mut self, n: u64, len: usize) {
        let value = vec![(n % 251) as u8; len];
        self.heap
            .put(&mut self.store, &mut self.ring, 1, &key(n), &value)
            .unwrap();
    }
}

fn add(a: &mut Totals, b: Totals) {
    a.publications += b.publications;
    a.page_bytes += b.page_bytes;
    a.ring_bytes += b.ring_bytes;
    a.other_bytes += b.other_bytes;
    a.syncs += b.syncs;
    a.barriers += b.barriers;
}

fn report(name: &str, t: Totals, bench: &Bench) {
    let p = t.publications as f64;
    println!(
        "MEASURE {name}: publications {} pages/pub {:.3} page_bytes/pub {:.1} ring_bytes/pub {:.1} \
         in_place_bytes/pub {:.1} syncs/pub {:.3} barriers/pub {:.3} height {} leaves {} interiors {} overflow {}",
        t.publications,
        t.page_bytes as f64 / p / 4096.0,
        t.page_bytes as f64 / p,
        t.ring_bytes as f64 / p,
        t.other_bytes as f64 / p,
        t.syncs as f64 / p,
        t.barriers as f64 / p,
        bench.heap.tallest(),
        bench.heap.state().leaves,
        bench.heap.state().interiors,
        bench.heap.state().overflow,
    );
}

const KEYS: u64 = 300_000;

#[test]
#[ignore = "measurement; run with --ignored --nocapture"]
fn measure_publication_writes() {
    // (a) single-key updates on a deep tree.
    let mut bench = Bench::new();
    for n in 0..KEYS {
        bench.put(n * 7 % KEYS, 100);
        if n % 5000 == 4999 {
            bench.publish();
        }
    }
    bench.publish();
    let mut state = 7u64;
    let mut totals = Totals::default();
    for _ in 0..2000 {
        let n = rng(&mut state) % KEYS;
        bench.put(n, 100);
        add(&mut totals, bench.publish());
    }
    report("a_single_key_update", totals, &bench);
    // (a') the same with a value in overflow pages.
    let mut totals = Totals::default();
    for _ in 0..500 {
        let n = rng(&mut state) % KEYS;
        bench.put(n, 6000);
        add(&mut totals, bench.publish());
    }
    report("a2_single_key_overflow_update", totals, &bench);
    // (c) deletes causing merges: random deletes, 100 per publication.
    let mut totals = Totals::default();
    let mut deleted = 0u64;
    let mut n = 0u64;
    while deleted < 200_000 {
        let k = n * 7 % KEYS;
        n += 1;
        if bench
            .heap
            .delete(&mut bench.store, &mut bench.ring, 1, &key(k))
            .unwrap()
        {
            deleted += 1;
            if deleted.is_multiple_of(100) {
                add(&mut totals, bench.publish());
            }
        }
    }
    report("c_deletes_100_per_pub", totals, &bench);
    let merges = bench.heap.stats.merges;
    println!("MEASURE c merges {merges}");

    // (b) sequential inserts causing splits, 100 per publication.
    let mut bench = Bench::new();
    let mut totals = Totals::default();
    for n in 0..200_000u64 {
        bench.put(n, 100);
        if n % 100 == 99 {
            add(&mut totals, bench.publish());
        }
    }
    report("b_sequential_inserts_100_per_pub", totals, &bench);
    println!("MEASURE b splits {}", bench.heap.stats.splits);
    // (b') single sequential insert per publication.
    let mut totals = Totals::default();
    for n in 200_000..202_000u64 {
        bench.put(n, 100);
        add(&mut totals, bench.publish());
    }
    report("b2_sequential_insert_1_per_pub", totals, &bench);
}
