//! Pages whose checksums hold but that are not the pages their parents
//! named: a stale parent left by a lost write, a page written at another
//! offset, a stale leaf whose overflow chain was taken again, and a page
//! handed out twice. Each is built from pages the writer itself wrote (a
//! lost write is an older copy of a page put back in place), so every
//! checksum holds; a lookup through it ends in an error, never in another
//! record's bytes, and the writer refuses to change the tree through it.

use super::*;
use crate::matrix_tiles::store::memory::MemStore;

const RING: u64 = 1 << 20;
/// Small tree pages: a tree three pages deep from a few thousand keys.
const DEEP: Tuning = Tuning {
    node_bytes: 2400,
    ..Tuning::DEFAULT
};
const BLOCK: u32 = 1;

struct Fixture {
    store: MemStore,
    heap: KeyedHeap,
    ring: RingStore,
    tuning: Tuning,
    model: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
}

fn key(n: u64) -> Vec<u8> {
    n.to_be_bytes().to_vec()
}

fn value(n: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u64 ^ n.wrapping_mul(31)) as u8)
        .collect()
}

/// What lookups of every key of the model found: `(errors, wrong)`, the
/// lookups that failed and those that returned a value other than the
/// model's (a missing key included).
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    errors: usize,
    wrong: usize,
}

impl Fixture {
    fn new(tuning: Tuning) -> Self {
        let mut store = MemStore::new();
        let (heap, ring) = KeyedHeap::create(
            &mut store,
            RING,
            50,
            super::super::DEFAULT_BUDGET,
            [5; 16],
            tuning,
        )
        .unwrap();
        Self {
            store,
            heap,
            ring,
            tuning,
            model: std::collections::BTreeMap::new(),
        }
    }

    fn put(&mut self, n: u64, len: usize) {
        let (key, value) = (key(n), value(n, len));
        self.heap
            .put(&mut self.store, &mut self.ring, BLOCK, &key, &value)
            .unwrap();
        self.model.insert(key, value);
    }

    fn delete(&mut self, n: u64) {
        let key = key(n);
        assert!(
            self.heap
                .delete(&mut self.store, &mut self.ring, BLOCK, &key)
                .unwrap()
        );
        self.model.remove(&key);
    }

    /// Publishes and puts every publication in place, so the file alone
    /// holds the tree and a page put back over it is what everyone reads.
    fn settle(&mut self) {
        self.heap.publish(&mut self.store, &mut self.ring).unwrap();
        self.ring.checkpoint_all(&mut self.store).unwrap();
    }

    fn page(&self, at: u64) -> [u8; PAGE] {
        let mut page = [0u8; PAGE];
        self.store.read_at(at, &mut page).unwrap();
        page
    }

    /// The path to the key `n`, as the writer finds it.
    fn path(&mut self, n: u64) -> Path {
        assert!(
            self.heap
                .enter(&mut self.store, &mut self.ring, BLOCK, false)
                .unwrap()
        );
        let key = key(n);
        self.heap
            .find_path(&mut self.store, &mut self.ring, &KeySrc::Parts(&key))
            .unwrap()
            .0
    }

    /// Reopens the writer over the file as it is, and looks every key of
    /// the model up through it and through a reader.
    fn lookups(&mut self) -> (Outcome, Outcome) {
        let (heap, ring) = KeyedHeap::open(&mut self.store, self.heap.meta, self.tuning).unwrap();
        let mut writer = Outcome {
            errors: 0,
            wrong: 0,
        };
        for (key, expected) in &self.model {
            let found = heap.find(&self.store, &ring, BLOCK, key).and_then(|found| {
                found
                    .map(|found| {
                        let mut out = vec![0u8; found.payload_len() as usize];
                        heap.read_payload(&self.store, &ring, &found, &mut out)
                            .map(|()| out)
                    })
                    .transpose()
            });
            match found {
                Err(_) => writer.errors += 1,
                Ok(found) if found.as_ref() != Some(expected) => writer.wrong += 1,
                Ok(_) => {}
            }
        }
        let (mut keyed, mut ring) =
            super::super::reader::KeyedReader::open(&self.store, self.heap.meta, false).unwrap();
        let mut reader = Outcome {
            errors: 0,
            wrong: 0,
        };
        for (key, expected) in &self.model {
            let mut buf = Vec::new();
            let found = keyed.get(
                &self.store,
                &mut ring,
                super::super::reader::Lookup {
                    block_id: BLOCK,
                    key_at: 0,
                    max_payload: u64::MAX,
                },
                &mut buf,
                &mut |buf| {
                    buf.clear();
                    buf.extend_from_slice(key);
                    Ok(())
                },
            );
            match found {
                Err(_) => reader.errors += 1,
                Ok(true) if buf == *expected => {}
                Ok(_) => reader.wrong += 1,
            }
        }
        (writer, reader)
    }

    /// Reopens the writer and tries to change the record `n`: what a
    /// delete through the damaged tree answers.
    fn delete_after_reopen(&mut self, n: u64) -> Result<bool> {
        let (mut heap, mut ring) =
            KeyedHeap::open(&mut self.store, self.heap.meta, self.tuning).unwrap();
        heap.delete(&mut self.store, &mut ring, BLOCK, &key(n))
    }
}

/// Lookups through the damage find an error, and never a wrong record.
fn refused(outcome: &Outcome) -> bool {
    outcome.errors > 0 && outcome.wrong == 0
}

/// The children an interior page names.
fn children(page: &[u8], at: u64) -> Vec<u64> {
    (0..node::count(page))
        .map(|index| tree::held_body(page, at, index, true).unwrap().child)
        .collect()
}

/// The keys of a leaf.
fn keys_of(page: &[u8], at: u64) -> Vec<u64> {
    (0..node::count(page))
        .map(|index| {
            let body = tree::held_body(page, at, index, false).unwrap();
            let start = (body.key.at - at) as usize;
            u64::from_be_bytes(page[start..start + 8].try_into().unwrap())
        })
        .collect()
}

/// A lost write of an interior page: the page shows the children it named
/// before a leaf under it was emptied and left the tree (merges free a
/// neighbour too), and the pages freed have since been taken again for
/// other keys. Its checksum holds; those pages were taken after the stale
/// parent was written, so a lookup that enters one through it is refused.
#[test]
fn a_stale_interior_page_whose_child_was_taken_again_is_refused() {
    let mut f = Fixture::new(DEEP);
    for n in 0..6000 {
        f.put(n * 2, 100);
    }
    f.settle();
    let path = f.path(6000);
    assert!(path.height >= 3, "height {}", path.height);
    let (interior, leaf) = (path.pages[1], path.pages[0]);
    let stale = f.page(interior);
    let held: Vec<(u64, Vec<u64>)> = children(&stale, interior)
        .into_iter()
        .map(|child| (child, keys_of(&f.page(child), child)))
        .collect();
    // Empty the leaf: it, or the neighbour it merges with, leaves the tree
    // and its parent is written again.
    for n in keys_of(&f.page(leaf), leaf) {
        f.delete(n);
    }
    f.settle();
    // New keys past every other take the freed pages again.
    let mut n = 1_000_000;
    while f.heap.state.free > 0 {
        f.put(n, 100);
        n += 1;
    }
    f.settle();
    let now = children(&f.page(interior), interior);
    let freed: Vec<&(u64, Vec<u64>)> = held
        .iter()
        .filter(|(child, _)| !now.contains(child))
        .collect();
    assert!(!freed.is_empty());
    // The interior page's write is lost.
    f.store.write_at(interior, &stale).unwrap();
    // Lookups of the keys the stale page routes to the pages taken again.
    f.model.clear();
    for (_, keys) in &freed {
        for n in keys {
            f.model.insert(key(*n), value(*n, 100));
        }
    }
    let (writer, reader) = f.lookups();
    assert!(refused(&writer), "writer {writer:?}");
    assert!(refused(&reader), "reader {reader:?}");
    assert_eq!(writer.errors, f.model.len());
    // The writer does not change the tree through the stale page.
    assert!(f.delete_after_reopen(freed[0].1[0]).is_err());
}

/// A page written at another page's offset: the copy's checksum holds for
/// the bytes, but not for the offset it is read at.
#[test]
fn a_page_written_at_another_offset_is_refused() {
    let mut f = Fixture::new(DEEP);
    for n in 0..3000 {
        f.put(n, 100);
    }
    f.settle();
    let (one, other) = (f.path(10).pages[0], f.path(2900).pages[0]);
    assert_ne!(one, other);
    let page = f.page(one);
    f.store.write_at(other, &page).unwrap();
    let (writer, reader) = f.lookups();
    assert!(refused(&writer), "writer {writer:?}");
    assert!(refused(&reader), "reader {reader:?}");
    assert!(f.delete_after_reopen(2900).is_err());
}

/// A lost write of a leaf whose record's overflow chain was freed (the
/// record was deleted) and taken again by another record's chain: the stale
/// leaf still names the chain, whose pages now hold the other record. The
/// pages were stamped after the stale leaf was written, so reading the
/// record through it is refused, and so is freeing the chain through it.
#[test]
fn an_overflow_chain_taken_again_under_a_stale_leaf_is_refused() {
    let mut f = Fixture::new(Tuning::DEFAULT);
    let data = tree::OVERFLOW_DATA as usize;
    for n in 0..50 {
        f.put(n, 40);
    }
    f.put(25_000, 3 * data);
    f.settle();
    let leaf = f.path(25_000).pages[0];
    let stale = f.page(leaf);
    f.delete(25_000);
    f.settle();
    // Records of the same length take the freed chain again, page for page.
    let mut n = 1_000;
    while f.heap.state.free > 0 {
        f.put(n, 3 * data);
        n += 1;
    }
    f.settle();
    f.store.write_at(leaf, &stale).unwrap();
    // Only the record the stale leaf still names is asked for.
    f.model.clear();
    f.model.insert(key(25_000), value(25_000, 3 * data));
    let (writer, reader) = f.lookups();
    assert!(refused(&writer), "writer {writer:?}");
    assert!(refused(&reader), "reader {reader:?}");
    assert!(f.delete_after_reopen(25_000).is_err());
}

/// An allocator that hands a page out twice: the last page carved is
/// carved again (the state's place in its block went back by one), for a
/// leaf at the other end of the tree. The page's first parent, written
/// before, still names it; a lookup through that parent is refused.
#[test]
fn a_page_handed_out_twice_is_refused_through_its_first_parent() {
    let mut f = Fixture::new(DEEP);
    let mut n = 1_000_000;
    // Keys in order, until the last page carved is a leaf.
    loop {
        f.put(n, 100);
        n += 1;
        if n >= 1_006_000 {
            let state = f.heap.state;
            let last = state.block_at + (state.block_used - 1) * PAGE_BYTES;
            let page = f.page_after_settle(last);
            if state.block_used > 0 && node::kind(&page) == Ok(node::Kind::Leaf) {
                break;
            }
        }
    }
    f.settle();
    let state = f.heap.state;
    let last = state.block_at + (state.block_used - 1) * PAGE_BYTES;
    assert_eq!(
        f.path(n - 1).pages[0],
        last,
        "the last key's leaf is the last page carved"
    );
    let before = keys_of(&f.page(last), last)[0];
    // The allocator goes back by one page.
    f.heap.state.block_used -= 1;
    f.heap.state.pages -= 1;
    f.heap.state.leaves -= 1;
    // Keys before every other, until a leaf there splits and carves.
    let carved = f.heap.stats.pages_carved;
    let mut low = 0;
    while f.heap.stats.pages_carved == carved {
        f.put(low, 100);
        low += 1;
    }
    f.settle();
    // A leaf at the start of the tree split into the page: it holds keys
    // from there now.
    let first = keys_of(&f.page(last), last)[0];
    assert!(first < before, "a leaf at the start took the page");
    let (writer, reader) = f.lookups();
    assert!(refused(&writer), "writer {writer:?}");
    assert!(refused(&reader), "reader {reader:?}");
    assert!(f.delete_after_reopen(n - 1).is_err());
}

impl Fixture {
    fn page_after_settle(&mut self, at: u64) -> [u8; PAGE] {
        self.settle();
        self.page(at)
    }
}

/// Storage laid out before identities (metadata version 7) keeps that
/// version and its pages' layout when this build writes to it: tree pages
/// keep zero links and every page's checksum is the one a build before
/// identities checks, so such a build still reads it. Nothing in it is
/// checked for identity.
#[test]
fn storage_without_identities_keeps_its_layout_when_written() {
    let legacy = Tuning {
        without_identity: true,
        ..DEEP
    };
    let mut f = Fixture::new(legacy);
    let data = tree::OVERFLOW_DATA as usize;
    for n in 0..3000 {
        f.put(n, if n % 97 == 0 { 2 * data + 5 } else { 100 });
    }
    f.settle();
    for n in (0..3000).step_by(3) {
        f.delete(n);
    }
    f.settle();
    // Reopened, as a later build opens a file an earlier one wrote.
    let (heap, ring) = KeyedHeap::open(&mut f.store, f.heap.meta, legacy).unwrap();
    f.heap = heap;
    f.ring = ring;
    assert!(!f.heap.fixed.identity);
    for n in 3000..5000 {
        f.put(n, if n % 89 == 0 { 3 * data } else { 100 });
    }
    f.settle();
    let mut version = [0u8; 2];
    f.store.read_at(f.heap.meta + 4, &mut version).unwrap();
    assert_eq!(u16::from_le_bytes(version), super::super::META_VERSION);
    let root = f.heap.roots.slots[0].root();
    let (mut tree_pages, mut overflow_pages) = (0, 0);
    let mut stack = vec![(root.0, root.1 - 1)];
    while let Some((at, level)) = stack.pop() {
        let page = f.page(at);
        tree_pages += 1;
        assert_eq!(page[..16], [0u8; 16], "tree page {at} has a link");
        tree::check(&page, at, false).unwrap();
        for index in 0..node::count(&page) {
            let body = tree::held_body(&page, at, index, level > 0).unwrap();
            assert_eq!(body.key.bound, super::super::identity::UNCHECKED);
            let mut chain = body.key.overflow;
            while chain != NO_PAGE {
                let overflow = f.page(chain);
                tree::check(&overflow, chain, false).unwrap();
                overflow_pages += 1;
                chain = u64::from_le_bytes(overflow[24..32].try_into().unwrap());
            }
            if level > 0 {
                stack.push((body.child, level - 1));
            }
        }
    }
    assert!(
        tree_pages > 100 && overflow_pages > 50,
        "{tree_pages} {overflow_pages}"
    );
    let (writer, reader) = f.lookups();
    assert_eq!((writer.errors, writer.wrong), (0, 0));
    assert_eq!((reader.errors, reader.wrong), (0, 0));
}
