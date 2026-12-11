//! The single writer of keyed storage: a B-tree of 4 KiB pages.
//!
//! Memory is fixed when the writer is opened: the ring's buffers, 64 page
//! buffers and a scratch page. Records are read and written through stack
//! buffers; puts, deletes, splits and merges allocate nothing.
//!
//! **Records live in the leaves.** A leaf cell holds a record (key then
//! value) whole when it is short, else its first bytes and an overflow
//! chain for the rest, sized so the overflow pages are full. A put finds
//! its key, writes the new cell over the old one (or inserts it), and
//! splits a leaf that no longer holds its cells: the upper half moves to a
//! new page, and the shortest prefix between the two halves goes to the
//! parent. A delete removes the cell; a leaf left under a quarter full
//! merges with a neighbour when they fit one page, and an emptied page
//! leaves the tree.
//!
//! **Pages change through the ring.** A changed page is staged whole,
//! through the page buffers, so a publication is atomic and readers keep
//! their snapshots; nothing is written in place but pages of a block
//! appended in the open generation.
//!
//! **Pages come from the free list, then from blocks.** A freed page is
//! linked to the end of the free list with the generation that freed it,
//! and taken again once the ring's mark reaches that generation: no reader
//! and no recovery can show a generation that used it. When the free list
//! has none to give, pages are carved from the last block; when it is
//! used up, a new block (twice the last, up to 1 MiB) is appended. Pages
//! freed by deleting most keys stay in the file, for new keys to take; a
//! file that shrank for good is rebuilt.

use super::lookup::{Ctx, View};
use super::node;
use super::nodes::{HeapView, Nodes};
use super::tree::{self, Body, KeyLoc, KeySrc, Path};
use super::{
    Fixed, MAX_TYPES, META_FIXED_LEN, META_LEN, META_OVERFLOW_HEAD_AT, META_ROOTS_AT,
    META_STATE_AT, NO_PAGE, PAGE_BYTES, RESERVED_BLOCK, Roots, State, TypeRoot, corrupt,
    next_block_pages,
};
use crate::matrix_tiles::RecordKind;
use crate::matrix_tiles::ring_store::RingStore;
use crate::matrix_tiles::store::{TileSource, TileStore};
use crate::{Error, Result};

const PAGE: usize = node::NODE_BYTES;
/// The most a leaf cell takes: flags, two lengths, the local bytes and an
/// overflow page.
const CELL_MAX: usize = 1 + 10 + 10 + crate::width::small(tree::MAX_LOCAL) + 8;
/// The most a separator takes (without its child).
const SEP_MAX: usize = 1 + 10 + crate::width::small(tree::SEP_LOCAL) + 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeapStats {
    pub splits: u64,
    /// Full leaves that made room by moving cells to a neighbour instead
    /// of splitting.
    pub shifts: u64,
    pub merges: u64,
    /// Pages carved from blocks, taken from the free list, and blocks
    /// appended.
    pub pages_carved: u64,
    pub pages_reused: u64,
    pub blocks: u64,
    /// Times the writer raised the mark so freed pages could be taken.
    pub marks: u64,
    /// Rounds the writer published by itself: the change budget was spent.
    pub rounds: u64,
    /// Checkpoints of every publication, run when they filled half the ring.
    pub checkpoints: u64,
}

/// Knobs of the writer, chosen at open. Tests shrink the bytes a page may
/// use to grow deep trees from few keys.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tuning {
    pub node_bytes: usize,
    /// Whether pages read from the file have their checksum checked (off
    /// for a trusted file: `ReadValidation::data_crc`).
    pub verify: bool,
}

impl Tuning {
    pub(crate) const DEFAULT: Self = Self {
        node_bytes: node::CAPACITY,
        verify: true,
    };
}

/// What a page holds, as the state counts pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Leaf,
    Interior,
    Overflow,
}

pub(crate) struct KeyedHeap {
    pub(crate) meta: u64,
    fixed: Fixed,
    /// Whether the ring is another engine's (the matrix's): then only the
    /// file's `sync` publishes, never a round.
    shared: bool,
    state: State,
    /// The state as the last publication staged it.
    staged: State,
    /// The first branch: a root per block type, and as last staged.
    roots: Roots,
    staged_roots: Roots,
    /// The slot of the type the open put or delete changes.
    slot: usize,
    nodes: Nodes,
    tuning: Tuning,
    /// Bytes the open round wrote, against the change budget: what it wrote
    /// back, not what each change might touch.
    round_bytes: u64,
    /// Pages a batch asked the next block to hold at least (see
    /// [`Self::reserve_pages`]); zero when none.
    wanted: u64,
    pub(crate) stats: HeapStats,
}

impl KeyedHeap {
    /// Lays out empty keyed storage: the metadata record and a ring of
    /// `ring_len` bytes, published. A block type gets its tree when it
    /// stores its first key. `creation` tells this storage from any other
    /// created in the same file object. Returns the storage and its ring.
    pub(crate) fn create(
        store: &mut dyn TileStore,
        ring_len: u64,
        ratio_permille: u16,
        budget: u64,
        creation: [u8; 16],
        tuning: Tuning,
    ) -> Result<(Self, RingStore)> {
        let mut fixed = Fixed::new(ratio_permille, budget)?;
        fixed.creation = creation;
        let meta = store.append_zeroed(RecordKind::KeyedMeta, &fixed.encode(), META_LEN)?;
        let mut ring = RingStore::create(store, ring_len, meta + META_OVERFLOW_HEAD_AT)?;
        let heap = Self::lay_out(store, &mut ring, meta, fixed, tuning)?;
        Ok((heap, ring))
    }

    /// Lays out empty keyed storage on `ring`, a ring another engine of the
    /// file (the matrix) owns: the metadata record names that ring and keeps
    /// no overflow list of its own (the ring's owner keeps it). Published.
    pub(crate) fn create_on(
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        ratio_permille: u16,
        budget: u64,
        tuning: Tuning,
    ) -> Result<Self> {
        let fixed = Fixed::new(ratio_permille, budget)?;
        let meta = store.append_zeroed(RecordKind::KeyedMeta, &fixed.encode(), META_LEN)?;
        let mut heap = Self::lay_out(store, ring, meta, fixed, tuning)?;
        heap.shared = true;
        Ok(heap)
    }

    fn lay_out(
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        meta: u64,
        mut fixed: Fixed,
        tuning: Tuning,
    ) -> Result<Self> {
        fixed.ring = (ring.ring.base, ring.ring.len);
        store.write_at(meta, &fixed.encode())?;
        let mut heap = Self::with_parts(meta, fixed, State::default(), tuning)?;
        heap.staged_roots = Roots::default();
        ring.stage(store, meta + META_STATE_AT, &heap.state.encode())?;
        heap.publish(store, ring)?;
        Ok(heap)
    }

    /// Opens keyed storage whose metadata payload is at `meta`, and its ring.
    pub(crate) fn open(
        store: &mut dyn TileStore,
        meta: u64,
        tuning: Tuning,
    ) -> Result<(Self, RingStore)> {
        let fixed = Self::read_fixed(store, meta)?;
        let mut ring = RingStore::open(store, fixed.ring, meta + META_OVERFLOW_HEAD_AT)?;
        let heap = Self::open_parts(store, &mut ring, meta, fixed, tuning)?;
        Ok((heap, ring))
    }

    /// Opens keyed storage whose metadata payload is at `meta` on `ring`,
    /// the ring another engine of the file owns; its metadata must name that
    /// ring.
    pub(crate) fn open_on(
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        meta: u64,
        tuning: Tuning,
    ) -> Result<Self> {
        let fixed = Self::read_fixed(store, meta)?;
        if fixed.ring != (ring.ring.base, ring.ring.len) {
            return Err(corrupt("keyed storage names another ring than the matrix"));
        }
        let mut heap = Self::open_parts(store, ring, meta, fixed, tuning)?;
        heap.shared = true;
        Ok(heap)
    }

    fn read_fixed(store: &dyn TileSource, meta: u64) -> Result<Fixed> {
        let mut bytes = [0u8; crate::width::small(META_FIXED_LEN)];
        store.read_at(meta, &mut bytes)?;
        Fixed::decode(&bytes)
    }

    fn open_parts(
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        meta: u64,
        fixed: Fixed,
        tuning: Tuning,
    ) -> Result<Self> {
        let mut raw = [0u8; State::FIELDS * 8];
        ring.read(store, meta + META_STATE_AT, &mut raw)?;
        let state = State::decode(&raw)?;
        let mut raw = [0u8; crate::width::small(super::META_ROOTS_LEN)];
        ring.read(store, meta + META_ROOTS_AT, &mut raw)?;
        let roots = Roots::decode(&raw)?;
        // Every page the metadata names is inside the file.
        let file_len = store.len()?;
        state.check_within(file_len)?;
        roots.check_within(file_len)?;
        let mut heap = Self::with_parts(meta, fixed, state, tuning)?;
        heap.staged = state;
        heap.roots = roots;
        heap.staged_roots = roots;
        // What generations before the last publication freed may be taken
        // once no reader keeps one.
        heap.raise(store, ring)?;
        Ok(heap)
    }

    fn with_parts(meta: u64, fixed: Fixed, state: State, tuning: Tuning) -> Result<Self> {
        Ok(Self {
            meta,
            fixed,
            shared: false,
            state,
            staged: State::default(),
            roots: Roots::default(),
            staged_roots: Roots::default(),
            slot: 0,
            nodes: Nodes::new(tuning.verify)?,
            tuning,
            round_bytes: 0,
            wanted: 0,
            stats: HeapStats::default(),
        })
    }

    pub(crate) const fn state(&self) -> &State {
        &self.state
    }

    /// Whether anything changed since the last publication, here or (for
    /// a shared ring) by the ring's other engine.
    pub(crate) fn is_dirty(&self, ring: &RingStore) -> bool {
        ring.is_dirty()
            || self.nodes.is_dirty()
            || self.state != self.staged
            || self.roots != self.staged_roots
    }

    /// The root of the type the open change is on.
    fn root(&self) -> (u64, u64) {
        self.roots.slots[self.slot].root()
    }

    fn set_root(&mut self, (page, height): (u64, u64)) -> Result<()> {
        let slot = &mut self.roots.slots[self.slot];
        slot.page = page;
        slot.height = u32::try_from(height).map_err(|_| corrupt("keyed tree height"))?;
        Ok(())
    }

    /// Makes `block_id`'s tree the one changes go to; a type storing its
    /// first key gets the next slot and an empty leaf as its root.
    fn enter(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        block_id: u32,
        create: bool,
    ) -> Result<bool> {
        if let Some(slot) = self.roots.find(block_id) {
            self.slot = slot;
            return Ok(true);
        }
        if !create {
            return Ok(false);
        }
        let slot = self.roots.used();
        if slot == MAX_TYPES {
            return Err(Error::LimitExceeded {
                resource: "keyed block types",
                actual: MAX_TYPES as u64 + 1,
                limit: MAX_TYPES as u64,
            });
        }
        let (page, _) = self.new_node(store, ring, node::Kind::Leaf, &[])?;
        self.roots.slots[slot] = TypeRoot {
            block_id,
            height: 1,
            page,
        };
        self.slot = slot;
        Ok(true)
    }

    /// The height of `block_id`'s tree, when it has one.
    #[cfg(test)]
    pub(crate) fn height(&self, block_id: u32) -> Option<u64> {
        self.roots
            .find(block_id)
            .map(|slot| self.roots.slots[slot].root().1)
    }

    /// Publishes the open changes on `ring`: stages them, publishes the
    /// ring, and checkpoints it when publications fill half of it.
    pub(crate) fn publish(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
    ) -> Result<u64> {
        self.stage_publication(store, ring)?;
        let generation = ring.publish(store)?;
        self.after_publication(store, ring)?;
        Ok(generation)
    }

    /// Stages what a publication of the open changes needs: tree pages
    /// still buffered, the state and the roots. On a shared ring the ring's
    /// owner then publishes it, and calls [`Self::after_publication`].
    pub(crate) fn stage_publication(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
    ) -> Result<()> {
        self.nodes.flush(ring, store)?;
        if self.state != self.staged {
            ring.stage(store, self.meta + META_STATE_AT, &self.state.encode())?;
            self.staged = self.state;
        }
        if self.roots != self.staged_roots {
            ring.stage(store, self.meta + META_ROOTS_AT, &self.roots.encode())?;
            self.staged_roots = self.roots;
        }
        Ok(())
    }

    /// Accounts a publication of the ring that included this storage's
    /// staged changes.
    pub(crate) fn after_publication(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
    ) -> Result<()> {
        self.round_bytes = 0;
        self.nodes.take_written();
        // Once publications fill half of what the ring may grow to, put all
        // of them in place in one pass, before a frame finds no room and
        // checkpoints a few of them: one read of the ring per half ring, and
        // a page changed by several publications copied once. The checkpoint settles on the
        // next publications' barriers instead of two of its own.
        if ring.published_ring_bytes() >= ring.checkpoint_after() {
            ring.checkpoint_lazily(store, 0)?;
            self.stats.checkpoints += 1;
            self.raise(store, ring)?;
        }
        Ok(())
    }

    /// Raises the ring's mark to the last publication: pages it freed may
    /// be taken.
    fn raise(&mut self, store: &mut dyn TileStore, ring: &mut RingStore) -> Result<()> {
        if ring.mark() < ring.published() {
            ring.raise_mark(store)?;
            self.stats.marks += 1;
        }
        Ok(())
    }

    /// Publishes the open round and raises the mark to it.
    fn end_round(&mut self, store: &mut dyn TileStore, ring: &mut RingStore) -> Result<()> {
        if self.is_dirty(ring) {
            self.publish(store, ring)?;
            self.stats.rounds += 1;
        }
        self.raise(store, ring)
    }

    /// Ring room a round keeps for what it has not staged yet: the page
    /// buffers, written back at publication. A round that would need more
    /// ends first, so publications stay in the ring instead of streaming
    /// into indexes appended to the file (which would grow it).
    fn ring_reserve(ring: &RingStore) -> u64 {
        let buffers = (super::nodes::SLOTS as u64 + 2) * (PAGE_BYTES + 64);
        buffers.min(ring.ring_area() / 4)
    }

    /// Ends the round when it has written the budget's worth (tree pages
    /// written back, overflow pages, free-list links) or filled the ring but
    /// the reserve. On a shared ring no round ends here: a publication
    /// would publish the other engine's open changes too, so changes are
    /// published by `sync` alone and a large one streams past the ring.
    fn after_change(&mut self, store: &mut dyn TileStore, ring: &mut RingStore) -> Result<()> {
        self.round_bytes += self.nodes.take_written();
        if !self.shared
            && (self.round_bytes >= self.fixed.budget
                || ring.ring_room() < Self::ring_reserve(ring))
        {
            return self.end_round(store, ring);
        }
        Ok(())
    }

    // ---- lookups ----

    fn view<'a>(&'a self, ring: &'a RingStore) -> HeapView<'a> {
        HeapView {
            ring,
            nodes: &self.nodes,
        }
    }

    fn read(
        &self,
        store: &dyn TileSource,
        ring: &RingStore,
        at: u64,
        buf: &mut [u8],
    ) -> Result<()> {
        self.nodes.read(ring, store, at, buf)
    }

    fn ctx<'a>(&'a self, view: &'a mut dyn View, store: &'a dyn TileSource) -> Ctx<'a> {
        Ctx::new(view, store)
    }

    /// Finds `key` of `block_id` as this writer sees it.
    pub(crate) fn find(
        &self,
        store: &dyn TileSource,
        ring: &RingStore,
        block_id: u32,
        key: &[u8],
    ) -> Result<Option<Found>> {
        let Some(slot) = self.roots.find(block_id) else {
            return Ok(None);
        };
        let mut page = [0u8; PAGE];
        let mut view = self.view(ring);
        let mut ctx = self.ctx(&mut view, store);
        let key = KeySrc::Parts(key);
        let (_, body) = tree::find(&mut ctx, self.roots.slots[slot].root(), &key, &mut page)?;
        Ok(body.map(|body| Found { body }))
    }

    /// Positions a scan of `block_id`'s records at the first key at or past
    /// `from` (past it when not inclusive), or at the first key; `None`
    /// when the type has no records.
    pub(crate) fn seek(
        &self,
        store: &dyn TileSource,
        ring: &RingStore,
        block_id: u32,
        from: Option<(&[u8], bool)>,
    ) -> Result<Option<tree::Cursor>> {
        let Some(slot) = self.roots.find(block_id) else {
            return Ok(None);
        };
        let mut page = [0u8; PAGE];
        let mut view = self.view(ring);
        let mut ctx = self.ctx(&mut view, store);
        tree::seek(&mut ctx, self.roots.slots[slot].root(), from, &mut page).map(Some)
    }

    /// Visits records in key order from `cursor` (see [`tree::scan`]).
    pub(crate) fn scan(
        &self,
        store: &dyn TileSource,
        ring: &RingStore,
        cursor: tree::Cursor,
        visit: &mut tree::Visit<'_>,
    ) -> Result<()> {
        let mut page = [0u8; PAGE];
        let mut view = self.view(ring);
        let mut ctx = self.ctx(&mut view, store);
        tree::scan(&mut ctx, cursor, &mut page, visit)
    }

    /// Reads a found record's payload into `out`, which must be its length.
    pub(crate) fn read_payload(
        &self,
        store: &dyn TileSource,
        ring: &RingStore,
        found: &Found,
        out: &mut [u8],
    ) -> Result<()> {
        if out.len() as u64 != found.payload_len() {
            return Err(Error::BufferTooSmall {
                resource: "keyed record payload",
                required: crate::width::index(found.payload_len())?,
                provided: out.len(),
            });
        }
        let mut view = self.view(ring);
        let mut ctx = self.ctx(&mut view, store);
        tree::read_value(&mut ctx, &found.body, out)
    }

    /// Finds `key` through the page buffers. Returns the path and the leaf
    /// cell when found.
    fn find_path(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        key: &KeySrc<'_>,
    ) -> Result<(Path, Option<Body>)> {
        let (mut at, height) = self.root();
        let height = crate::width::index(height)?;
        let mut path = Path::new(height);
        for level in (0..height).rev() {
            let slot = self.nodes.load(ring, store, at, &[])?;
            let mut view = self.view(ring);
            let mut ctx = self.ctx(&mut view, &*store);
            let found = tree::step(&mut ctx, self.nodes.page(slot), at, key, level, &mut path)?;
            if level == 0 {
                return Ok((path, found));
            }
            at = path.pages[level - 1];
        }
        Ok((path, None))
    }

    // ---- puts and deletes ----

    /// Asks that the next block appended hold at least the pages a batch
    /// of `puts` records of `bytes` key and value bytes in all may carve
    /// beyond what the current block has left: its overflow pages and the
    /// leaves its new cells may split into. Only the size of a block that
    /// is needed anyway changes; nothing is appended here.
    pub(crate) fn reserve_for(&mut self, puts: u64, bytes: u64) {
        let overflow = bytes.div_ceil(tree::OVERFLOW_DATA);
        let cells = puts.saturating_mul(tree::MAX_LOCAL.min(bytes / puts.max(1)) + 32);
        let leaves = cells.saturating_mul(2).div_ceil(PAGE_BYTES);
        let need = overflow.saturating_add(leaves);
        let left = self.state.block_pages - self.state.block_used;
        self.wanted = need.saturating_sub(left);
    }

    /// Stores `payload` as the record of `key` of `block_id`, replacing the
    /// one there is.
    pub(crate) fn put(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        block_id: u32,
        key: &[u8],
        payload: &[u8],
    ) -> Result<()> {
        if block_id == RESERVED_BLOCK {
            return Err(corrupt("reserved keyed block id"));
        }
        self.enter(store, ring, block_id, true)?;
        let key_len = key.len() as u64;
        let value_len = payload.len() as u64;
        let total = key_len + value_len;
        let (path, old) = self.find_path(store, ring, &KeySrc::Parts(key))?;
        // The counters were read from the file and so were the lengths of
        // the record replaced: arithmetic that leaves a `u64` is damage.
        let bad = || corrupt("keyed storage counts");
        if let Some(old) = old {
            if old.overflowed() {
                self.free_chain(store, ring, &old)?;
            }
            self.state.record_bytes = old
                .key
                .len
                .checked_add(old.value_len)
                .and_then(|bytes| self.state.record_bytes.checked_sub(bytes))
                .ok_or_else(bad)?;
        } else {
            self.state.keys = self.state.keys.checked_add(1).ok_or_else(bad)?;
        }
        self.state.record_bytes = self.state.record_bytes.checked_add(total).ok_or_else(bad)?;
        let record = RecSrc::Record(key, payload);
        let local = tree::local_len(total);
        let mut cell = [0u8; CELL_MAX];
        let mut at = 1;
        at += node::write_varint(&mut cell[at..], key_len);
        at += node::write_varint(&mut cell[at..], value_len);
        let local_bytes = crate::width::index(local)?;
        self.rec_read(&*store, ring, &record, 0, &mut cell[at..at + local_bytes])?;
        at += local_bytes;
        if local < total {
            cell[0] = tree::FLAG_OVERFLOW;
            let head = self.write_chain(store, ring, &record, local, total)?;
            cell[at..at + 8].copy_from_slice(&head.to_le_bytes());
            at += 8;
        }
        self.leaf_set(store, ring, &path, &cell[..at], old.is_some())?;
        self.after_change(store, ring)
    }

    /// Removes `key` of `block_id`; `false` when there is none.
    pub(crate) fn delete(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        block_id: u32,
        key: &[u8],
    ) -> Result<bool> {
        if !self.enter(store, ring, block_id, false)? {
            return Ok(false);
        }
        let (path, old) = self.find_path(store, ring, &KeySrc::Parts(key))?;
        let Some(old) = old else {
            return Ok(false);
        };
        if old.overflowed() {
            self.free_chain(store, ring, &old)?;
        }
        let bad = || corrupt("keyed storage counts");
        self.state.record_bytes = old
            .key
            .len
            .checked_add(old.value_len)
            .and_then(|bytes| self.state.record_bytes.checked_sub(bytes))
            .ok_or_else(bad)?;
        self.state.keys = self.state.keys.checked_sub(1).ok_or_else(bad)?;
        let slot = self.nodes.load(ring, store, path.pages[0], &[])?;
        node::remove(self.nodes.page_mut(slot), path.index[0])?;
        if path.height > 1 {
            if node::count(self.nodes.page(slot)) == 0 {
                self.remove_child(store, ring, &path, 0)?;
            } else if used(self.nodes.page(slot)) < self.tuning.node_bytes / 4 {
                self.merge_leaf(store, ring, &path)?;
            }
        }
        self.after_change(store, ring)?;
        Ok(true)
    }
}

#[cfg(test)]
mod consistency;
mod pages;
mod rebalance;

/// Where a key's record is: its leaf cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub body: Body,
}

impl Found {
    pub(crate) const fn payload_len(&self) -> u64 {
        self.body.value_len
    }
}

/// Where record bytes come from.
enum RecSrc<'a> {
    /// A record: the key, then the value.
    Record(&'a [u8], &'a [u8]),
    /// A key, as a separator's source.
    Key(KeySrc<'a>),
}

/// Bytes a tree page's entries and cells use.
fn used(page: &[u8]) -> usize {
    node::CAPACITY - node::free(page)
}
