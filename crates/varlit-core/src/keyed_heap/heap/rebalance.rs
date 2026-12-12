//! The shape of [`KeyedHeap`]'s trees: setting leaf cells, splitting full
//! pages and choosing separators, removing emptied pages and merging
//! under-full leaves.

use super::*;

impl KeyedHeap {
    // ---- the tree ----

    /// Sets the leaf cell at `path` (a new or a replaced record).
    pub(super) fn leaf_set(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &Path,
        cell: &[u8],
        replace: bool,
    ) -> Result<()> {
        let index = path.index[0];
        let slot = self.nodes.load(ring, store, path.pages[0], &[])?;
        let limit = self.tuning.node_bytes;
        let fitted = {
            let (page, scratch) = self.nodes.with_scratch(slot);
            let old = if replace {
                node::entry(page, index)?.1
            } else {
                0
            };
            let cost = if replace {
                cell.len()
            } else {
                node::cost(cell.len())
            };
            if used(page) - old + cost > limit {
                false
            } else if replace {
                node::replace(page, index, cell, scratch)?
            } else {
                node::insert(page, index, cell, scratch)?
            }
        };
        if fitted {
            return Ok(());
        }
        // The cell does not fit: cells move to another leaf.
        self.reshaped();
        if replace {
            node::remove(self.nodes.page_mut(slot), index)?;
        }
        if self.shift_leaf(store, ring, path, index, cell)? {
            return Ok(());
        }
        self.split_leaf(store, ring, path, index, cell)
    }

    /// Makes room for `cell` at `index` of the full leaf of `path` by moving
    /// cells into a neighbour under the same parent, as SQLite's
    /// `balance_nonroot` spreads cells over siblings before it adds a page:
    /// the two pages end about even, and no page is added. The neighbour
    /// with more free space is tried first, then the other. Returns `false`,
    /// having changed nothing, when neither has room.
    fn shift_leaf(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &Path,
        index: usize,
        cell: &[u8],
    ) -> Result<bool> {
        if path.height < 2 {
            return Ok(false);
        }
        let limit = self.tuning.node_bytes;
        let at = path.index[1];
        let count = path.counts[1];
        let parent = self.nodes.load(ring, store, path.pages[1], &[])?;
        let bound = identity::bound(self.nodes.page(parent));
        let left_at = match at {
            0 => None,
            _ => Some(self.interior_cell(parent, at - 1)?.child),
        };
        let right_at = match at + 1 < count {
            true => Some(self.interior_cell(parent, at + 1)?.child),
            false => None,
        };
        let page = self.nodes.load(ring, store, path.pages[0], &[])?;
        let need = (used(self.nodes.page(page)) + node::cost(cell.len())).saturating_sub(limit);
        let mut sides = [(left_at, true), (right_at, false)];
        let mut free = [0usize; 2];
        for (n, (side, _)) in sides.iter().enumerate() {
            if let Some(side) = *side {
                let page = self.nodes.load(ring, store, path.pages[0], &[])?;
                let slot = self.load_leaf(store, ring, side, bound, &[page])?;
                free[n] = limit.saturating_sub(used(self.nodes.page(slot)));
            }
        }
        if free[1] > free[0] {
            sides.swap(0, 1);
            free.swap(0, 1);
        }
        for ((side, to_left), room) in sides.into_iter().zip(free) {
            let Some(side) = side else { continue };
            // Room for what must leave the page, and some to spare: a
            // neighbour that would be full again at once is not worth it.
            if room < need + node::cost(cell.len()) {
                continue;
            }
            let page = self.nodes.load(ring, store, path.pages[0], &[])?;
            let other = self.load_leaf(store, ring, side, bound, &[page])?;
            if !self.shift_cells(page, other, to_left, index, cell, limit)? {
                continue;
            }
            let (low, high, entry) = if to_left {
                let n = node::count(self.nodes.page(other));
                (
                    self.key_loc(other, n - 1, false)?,
                    self.key_loc(page, 0, false)?,
                    at,
                )
            } else {
                let n = node::count(self.nodes.page(page));
                (
                    self.key_loc(page, n - 1, false)?,
                    self.key_loc(other, 0, false)?,
                    at + 1,
                )
            };
            let sep = self.separator(store, ring, &KeySrc::Loc(low), &KeySrc::Loc(high))?;
            self.stats.shifts += 1;
            self.set_separator(store, ring, path, 1, entry, &sep)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Moves cells from the leaf in `page` to its neighbour `other` (on its
    /// left when `to_left`) until `cell` fits at `index` and the two pages
    /// are about even, then stores `cell`: in `page`, or in `other` when
    /// its place is at the edge that moved. Plans on sizes first and
    /// returns `false`, changing nothing, when `other` cannot take enough.
    fn shift_cells(
        &mut self,
        page: usize,
        other: usize,
        to_left: bool,
        index: usize,
        cell: &[u8],
        limit: usize,
    ) -> Result<bool> {
        let cost = node::cost(cell.len());
        let Some((moves, cell_moves)) = plan_shift(
            self.nodes.page(page),
            self.nodes.page(other),
            to_left,
            index,
            cost,
            limit,
        )?
        else {
            return Ok(false);
        };
        let (from, to, scratch) = self.nodes.pair_with_scratch(page, other);
        let mut index = index;
        for _ in 0..moves {
            let n = node::count(from);
            let (at, place) = if to_left {
                (0, node::count(to))
            } else {
                (n - 1, 0)
            };
            let (offset, len) = node::entry(from, at)?;
            if !node::insert(to, place, &from[offset..offset + len], scratch)? {
                return Err(corrupt("keyed leaf shift"));
            }
            node::remove(from, at)?;
            if to_left {
                index -= 1;
            }
        }
        let fitted = if cell_moves {
            let place = if to_left { node::count(to) } else { 0 };
            node::insert(to, place, cell, scratch)?
        } else {
            node::insert(from, index, cell, scratch)?
        };
        if !fitted {
            return Err(corrupt("keyed leaf shift"));
        }
        Ok(true)
    }

    /// Where cell `index` of the buffered page `slot` keeps its key.
    pub(super) fn key_loc(&self, slot: usize, index: usize, interior: bool) -> Result<KeyLoc> {
        Ok(tree::held_body(self.nodes.page(slot), self.nodes.at(slot), index, interior)?.key)
    }

    /// Splits the full leaf of `path`, then inserts `cell` at `index`.
    pub(super) fn split_leaf(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &Path,
        index: usize,
        cell: &[u8],
    ) -> Result<()> {
        let left_slot = self.nodes.load(ring, store, path.pages[0], &[])?;
        let (right, right_slot) = self.new_node(store, ring, node::Kind::Leaf, &[left_slot])?;
        let n = node::count(self.nodes.page(left_slot));
        // A key past every key of the leaf starts the new page alone: keys
        // put in order fill their pages.
        let m = if index >= n {
            n
        } else {
            split_point(self.nodes.page(left_slot))
        };
        {
            let (left, right_page, scratch) = self.nodes.pair_with_scratch(left_slot, right_slot);
            for moved in m..n {
                let (offset, len) = node::entry(left, moved)?;
                // Half a page fits a page; a cell that does not is a damaged
                // page, never a cell to drop.
                if !node::insert(right_page, moved - m, &left[offset..offset + len], scratch)? {
                    return Err(corrupt("keyed leaf split"));
                }
            }
            for moved in (m..n).rev() {
                node::remove(left, moved)?;
            }
            let fitted = if m < n && index <= m {
                node::insert(left, index, cell, scratch)?
            } else {
                node::insert(right_page, index - m, cell, scratch)?
            };
            if !fitted {
                return Err(corrupt("keyed leaf split"));
            }
        }
        let left_count = node::count(self.nodes.page(left_slot));
        if left_count == 0 {
            // A full leaf keeps at least one cell on the left.
            return Err(corrupt("keyed leaf split"));
        }
        let low = self.key_loc(left_slot, left_count - 1, false)?;
        let high = self.key_loc(right_slot, 0, false)?;
        let sep = self.separator(store, ring, &KeySrc::Loc(low), &KeySrc::Loc(high))?;
        self.stats.splits += 1;
        self.insert_entry(store, ring, path, 1, path.index[1] + 1, (right, &sep))
    }

    /// The separator (without its child) for two neighbouring keys: the
    /// shortest prefix of `high` greater than `low`, its bytes past
    /// [`tree::SEP_LOCAL`] in an overflow chain.
    pub(super) fn separator(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        low: &KeySrc<'_>,
        high: &KeySrc<'_>,
    ) -> Result<SepBody> {
        let common = {
            let mut view = self.view(ring);
            let mut ctx = self.ctx(&mut view, &*store);
            tree::common_prefix(&mut ctx, low, high)?
        };
        let len = (common + 1).min(high.len());
        let local = tree::sep_local_len(len);
        let mut sep = SepBody::default();
        let mut at = 1;
        at += node::write_varint(&mut sep.bytes[at..], len);
        let local_bytes = crate::width::index(local)?;
        self.rec_read(
            &*store,
            ring,
            &RecSrc::Key(*high),
            0,
            &mut sep.bytes[at..at + local_bytes],
        )?;
        at += local_bytes;
        if local < len {
            sep.bytes[0] = tree::FLAG_OVERFLOW;
            let head = self.write_chain(store, ring, &RecSrc::Key(*high), local, len)?;
            sep.bytes[at..at + 8].copy_from_slice(&head.to_le_bytes());
            at += 8;
        }
        sep.len = at;
        Ok(sep)
    }

    /// Inserts the entry `child | sep` at `index` of the interior page at
    /// `level` of `path` (a new root past the top), splitting as needed.
    pub(super) fn insert_entry(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &Path,
        level: usize,
        index: usize,
        (child, sep): (u64, &SepBody),
    ) -> Result<()> {
        let mut cell = [0u8; 8 + SEP_MAX];
        cell[..8].copy_from_slice(&child.to_le_bytes());
        cell[8..8 + sep.len].copy_from_slice(&sep.bytes[..sep.len]);
        let cell = &cell[..8 + sep.len];
        if level == path.height {
            if path.height == tree::MAX_HEIGHT {
                return Err(corrupt("keyed tree height"));
            }
            let (root, slot) = self.new_node(store, ring, node::Kind::Interior, &[])?;
            let mut first = [0u8; 10];
            first[..8].copy_from_slice(&self.root().0.to_le_bytes());
            let (page, scratch) = self.nodes.with_scratch(slot);
            if !(node::insert(page, 0, &first, scratch)? && node::insert(page, 1, cell, scratch)?) {
                return Err(corrupt("keyed tree root"));
            }
            let height = self.root().1 + 1;
            self.set_root((root, height))?;
            return Ok(());
        }
        let slot = self.nodes.load(ring, store, path.pages[level], &[])?;
        let limit = self.tuning.node_bytes;
        let (page, scratch) = self.nodes.with_scratch(slot);
        if used(page) + node::cost(cell.len()) <= limit && node::insert(page, index, cell, scratch)?
        {
            return Ok(());
        }
        self.split_interior(store, ring, path, level, index, cell)
    }

    /// Splits the full interior page at `level` of `path` and inserts `cell`
    /// at `index`: the separator of the first entry moved right goes up, and
    /// that entry keeps only its child.
    pub(super) fn split_interior(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &Path,
        level: usize,
        index: usize,
        cell: &[u8],
    ) -> Result<()> {
        let left_slot = self.nodes.load(ring, store, path.pages[level], &[])?;
        let (right, right_slot) = self.new_node(store, ring, node::Kind::Interior, &[left_slot])?;
        let n = node::count(self.nodes.page(left_slot));
        let m = split_point(self.nodes.page(left_slot)).max(1);
        let mut up = SepBody::default();
        {
            let (left, right_page, scratch) = self.nodes.pair_with_scratch(left_slot, right_slot);
            for moved in m..n {
                let (offset, len) = node::entry(left, moved)?;
                let entry = &left[offset..offset + len];
                let ok = if moved == m {
                    up.len = len - 8;
                    up.bytes[..up.len].copy_from_slice(&entry[8..]);
                    let mut first = [0u8; 10];
                    first[..8].copy_from_slice(&entry[..8]);
                    node::insert(right_page, 0, &first, scratch)?
                } else {
                    node::insert(right_page, moved - m, entry, scratch)?
                };
                if !ok {
                    return Err(corrupt("keyed interior split"));
                }
            }
            for moved in (m..n).rev() {
                node::remove(left, moved)?;
            }
            let fitted = if index <= m {
                node::insert(left, index, cell, scratch)?
            } else {
                node::insert(right_page, index - m, cell, scratch)?
            };
            if !fitted {
                return Err(corrupt("keyed interior split"));
            }
        }
        self.stats.splits += 1;
        self.insert_entry(
            store,
            ring,
            path,
            level + 1,
            path.index[level + 1] + 1,
            (right, &up),
        )
    }

    /// The interior cell `index` of the buffered page `slot`, parsed.
    pub(super) fn interior_cell(&self, slot: usize, index: usize) -> Result<Body> {
        tree::held_body(self.nodes.page(slot), self.nodes.at(slot), index, true)
    }

    /// The separator bytes (without the child) of interior cell `index` of
    /// the buffered page `slot`.
    pub(super) fn raw_separator(&self, slot: usize, index: usize) -> Result<SepBody> {
        let page = self.nodes.page(slot);
        let (offset, len) = node::entry(page, index)?;
        let mut bytes = [0u8; SEP_MAX];
        let sep = len.checked_sub(8).ok_or(corrupt("keyed tree cell"))?;
        bytes
            .get_mut(..sep)
            .ok_or(corrupt("keyed tree cell"))?
            .copy_from_slice(&page[offset + 8..offset + len]);
        Ok(SepBody { bytes, len: sep })
    }

    /// Removes the entry pointing at the page at `level` of `path` from its
    /// parent and frees the page, which holds nothing. A parent left empty
    /// goes too; a root left with one child is replaced by it.
    pub(super) fn remove_child(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &Path,
        level: usize,
    ) -> Result<()> {
        let kind = if level == 0 {
            node::Kind::Leaf
        } else {
            node::Kind::Interior
        };
        self.free_node(store, ring, path.pages[level], kind)?;
        let parent = level + 1;
        let index = path.index[parent];
        let slot = self.nodes.load(ring, store, path.pages[parent], &[])?;
        let old = self.interior_cell(slot, index)?;
        if old.overflowed() {
            self.free_chain(store, ring, &old)?;
        }
        let slot = self.nodes.load(ring, store, path.pages[parent], &[])?;
        if index == 0 && node::count(self.nodes.page(slot)) > 1 {
            // The next child becomes the first: its separator becomes the
            // lower bound of the whole page, which lives in the lowest
            // ancestor where the path does not take the first child. Keys
            // the removed child held went to the page before it (merges) or
            // are gone (deletes), so that bound may rise to it.
            let ancestor = (parent + 1..path.height).find(|&level| path.index[level] > 0);
            let next = self.interior_cell(slot, 1)?;
            let raw = self.raw_separator(slot, 1)?;
            let mut first = [0u8; 10];
            first[..8].copy_from_slice(&next.child.to_le_bytes());
            {
                let (page, scratch) = self.nodes.with_scratch(slot);
                node::replace(page, 1, &first, scratch)?;
                node::remove(page, index)?;
            }
            match ancestor {
                Some(level) => {
                    self.set_separator(store, ring, path, level, path.index[level], &raw)?;
                }
                // The leftmost page of the tree: no lower bound.
                None if next.overflowed() => self.free_chain(store, ring, &next)?,
                None => {}
            }
        } else {
            node::remove(self.nodes.page_mut(slot), index)?;
        }
        let slot = self.nodes.load(ring, store, path.pages[parent], &[])?;
        let left = node::count(self.nodes.page(slot));
        if parent + 1 == path.height {
            if left == 1 && path.height > 1 {
                self.collapse_root(store, ring)?;
            }
            return Ok(());
        }
        if left == 0 {
            return self.remove_child(store, ring, path, parent);
        }
        Ok(())
    }

    /// The buffer holding the leaf at `at`, a child of an interior page
    /// whose bound is `bound` reached outside a search (a neighbour a merge
    /// or a shift takes cells from or gives them to): checked to be a leaf
    /// whose identity that bound holds, as a search checks the pages it
    /// enters, before the writer changes or frees it.
    fn load_leaf(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        at: u64,
        bound: u64,
        keep: &[usize],
    ) -> Result<usize> {
        let slot = self.nodes.load(ring, store, at, keep)?;
        let page = self.nodes.page(slot);
        if node::kind(page)? != node::Kind::Leaf {
            return Err(corrupt("keyed tree page"));
        }
        identity::check_tree(page, bound, self.fixed.identity)?;
        Ok(slot)
    }

    /// Replaces a root with one child by that child, while there is one.
    pub(super) fn collapse_root(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
    ) -> Result<()> {
        while self.root().1 > 1 {
            let (root, height) = self.root();
            let slot = self.nodes.load(ring, store, root, &[])?;
            if node::count(self.nodes.page(slot)) != 1 {
                return Ok(());
            }
            let child = self.interior_cell(slot, 0)?.child;
            self.free_node(store, ring, root, node::Kind::Interior)?;
            self.set_root((child, height - 1))?;
        }
        Ok(())
    }

    /// Replaces the separator of entry `index` of the interior page at
    /// `level` of `path` (its child stays), splitting as needed.
    pub(super) fn set_separator(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &Path,
        level: usize,
        index: usize,
        sep: &SepBody,
    ) -> Result<()> {
        let slot = self.nodes.load(ring, store, path.pages[level], &[])?;
        let old = self.interior_cell(slot, index)?;
        if old.overflowed() {
            self.free_chain(store, ring, &old)?;
        }
        let slot = self.nodes.load(ring, store, path.pages[level], &[])?;
        node::remove(self.nodes.page_mut(slot), index)?;
        self.insert_entry(store, ring, path, level, index, (old.child, sep))
    }

    /// Merges the leaf of `path`, under a quarter full, with a neighbour
    /// under the same parent when the two fit one page (the right one
    /// first, then the left one): the right page's cells move into the left
    /// page, and the right page leaves the tree.
    pub(super) fn merge_leaf(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &Path,
    ) -> Result<()> {
        let index = path.index[1];
        let count = path.counts[1];
        let mut pairs = [None, None];
        if index + 1 < count {
            pairs[0] = Some((index, index + 1));
        }
        if index > 0 {
            pairs[1] = Some((index - 1, index));
        }
        for (left_index, right_index) in pairs.into_iter().flatten() {
            let parent = self.nodes.load(ring, store, path.pages[1], &[])?;
            let bound = identity::bound(self.nodes.page(parent));
            let left_at = self.interior_cell(parent, left_index)?.child;
            let right_at = self.interior_cell(parent, right_index)?.child;
            let left = self.load_leaf(store, ring, left_at, bound, &[])?;
            let right = self.load_leaf(store, ring, right_at, bound, &[left])?;
            if used(self.nodes.page(left)) + used(self.nodes.page(right)) > self.tuning.node_bytes {
                continue;
            }
            {
                let (left_page, right_page, scratch) = self.nodes.pair_with_scratch(left, right);
                for moved in 0..node::count(right_page) {
                    let (offset, len) = node::entry(right_page, moved)?;
                    let end = node::count(left_page);
                    if !node::insert(left_page, end, &right_page[offset..offset + len], scratch)? {
                        return Err(corrupt("keyed leaf merge"));
                    }
                }
                while node::count(right_page) > 0 {
                    node::remove(right_page, 0)?;
                }
            }
            let mut right_path = *path;
            right_path.pages[0] = right_at;
            right_path.index[1] = right_index;
            self.stats.merges += 1;
            return self.remove_child(store, ring, &right_path, 0);
        }
        Ok(())
    }
}

/// A separator without its child: flags, length, the bytes its cell keeps
/// and an overflow page.
#[derive(Clone, Copy, Debug)]
pub(super) struct SepBody {
    bytes: [u8; SEP_MAX],
    len: usize,
}

impl Default for SepBody {
    fn default() -> Self {
        Self {
            bytes: [0; SEP_MAX],
            len: 0,
        }
    }
}

/// How many cells a full leaf `from` moves to its neighbour `to` (on its
/// left when `to_left`) so that a cell costing `cost` fits at `index`, and
/// whether that cell itself goes to `to`: cells move from the edge next to
/// `to` while the leaf is over `limit` or more than two moved cells
/// heavier than `to`. `None` when `to` would go over `limit` first.
fn plan_shift(
    from: &[u8],
    to: &[u8],
    to_left: bool,
    index: usize,
    cost: usize,
    limit: usize,
) -> Result<Option<(usize, bool)>> {
    let n = node::count(from);
    let mut from_used = used(from) + cost;
    let mut to_used = used(to);
    let mut moves = 0;
    // Cells left in `from`, as the range of its original entries.
    let (mut first, mut end) = (0, n);
    loop {
        let fits = from_used <= limit;
        let edge = if to_left { first } else { end };
        let at_edge = index == edge;
        let moving = if at_edge {
            cost
        } else {
            let at = if to_left { first } else { end - 1 };
            node::cost(node::entry(from, at)?.1)
        };
        if fits && from_used <= to_used + 2 * moving {
            return Ok(Some((moves, false)));
        }
        if to_used + moving > limit {
            return Ok(fits.then_some((moves, false)));
        }
        if at_edge {
            // `cell` goes to `to`; what stays must fit, which it does: it
            // held all of it before.
            return Ok((from_used - cost <= limit).then_some((moves, true)));
        }
        from_used -= moving;
        to_used += moving;
        moves += 1;
        if to_left {
            first += 1;
        } else {
            end -= 1;
        }
    }
}

/// The entry to split a full page at: the first whose entries and cells
/// before it take half the page's used bytes, and at least one.
fn split_point(page: &[u8]) -> usize {
    let n = node::count(page);
    let used = used(page);
    let mut seen = 0usize;
    for index in 0..n {
        if seen * 2 >= used {
            return index.max(1);
        }
        let len = node::entry(page, index).map_or(0, |(_, len)| len);
        seen += node::cost(len);
    }
    n.saturating_sub(1).max(1)
}
