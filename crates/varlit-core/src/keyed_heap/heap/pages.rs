//! Record bytes and pages of [`KeyedHeap`]: reading a record or a
//! separator, writing and freeing overflow chains, and taking pages from the
//! free list or carving them from blocks.

use super::*;

impl KeyedHeap {
    // ---- record bytes ----

    /// Reads bytes `[at, at + buf.len())` of a record or a separator.
    pub(super) fn rec_read(
        &self,
        store: &dyn TileSource,
        ring: &RingStore,
        src: &RecSrc<'_>,
        at: u64,
        buf: &mut [u8],
    ) -> Result<()> {
        match src {
            RecSrc::Record(key, payload) => {
                let key_len = key.len() as u64;
                let mut done = 0usize;
                if at < key_len {
                    let n = crate::width::bounded(key_len - at, buf.len());
                    let mut view = self.view(ring);
                    let mut ctx = self.ctx(&mut view, store);
                    KeySrc::Parts(key).read(&mut ctx, at, &mut buf[..n])?;
                    done = n;
                }
                if done < buf.len() {
                    let start = crate::width::index(at + done as u64 - key_len)?;
                    let n = buf.len() - done;
                    buf[done..].copy_from_slice(&payload[start..start + n]);
                }
                Ok(())
            }
            RecSrc::Key(key) => {
                let mut view = self.view(ring);
                let mut ctx = self.ctx(&mut view, store);
                key.read(&mut ctx, at, buf)
            }
        }
    }

    /// Writes bytes `[from, to)` of `src` to a chain of overflow pages and
    /// returns its first page. Every page but the last is full.
    pub(super) fn write_chain(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        src: &RecSrc<'_>,
        from: u64,
        to: u64,
    ) -> Result<u64> {
        let (head, mut in_place) = self.alloc_page_placed(store, ring, Use::Overflow)?;
        let mut page_at = head;
        let mut at = from;
        loop {
            let n = (to - at).min(tree::OVERFLOW_DATA);
            let (next, next_in_place) = if at + n < to {
                self.alloc_page_placed(store, ring, Use::Overflow)?
            } else {
                (NO_PAGE, false)
            };
            let mut page = [0u8; PAGE];
            page[16..20].copy_from_slice(tree::OVERFLOW_MAGIC);
            #[allow(clippy::cast_possible_truncation, reason = "at most a page")]
            page[20..22].copy_from_slice(&(n as u16).to_le_bytes());
            page[24..32].copy_from_slice(&next.to_le_bytes());
            let bytes = crate::width::index(n)?;
            self.rec_read(
                &*store,
                ring,
                src,
                at,
                &mut page[tree::OVERFLOW_AT..tree::OVERFLOW_AT + bytes],
            )?;
            // A page carved, or freed by a generation in place, is one no
            // generation from the mark on uses and nothing staged covers
            // past its link: its bytes past the link go straight to the
            // file. The link, which the published free list may still
            // follow, is left as it is.
            if !(in_place && ring.write_unreferenced(store, page_at + 16, &page[16..])?) {
                ring.stage(store, page_at, &page)?;
            }
            self.round_bytes += PAGE_BYTES;
            at += n;
            if next == NO_PAGE {
                return Ok(head);
            }
            page_at = next;
            in_place = next_in_place;
        }
    }

    /// Frees every page of the overflow chain from `head`.
    pub(super) fn free_chain(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        head: u64,
    ) -> Result<()> {
        let mut page = head;
        // The chain is as long as its record: bounded.
        while page != NO_PAGE {
            let mut header = [0u8; 16];
            self.read(store, ring, page + 16, &mut header)?;
            if &header[..4] != tree::OVERFLOW_MAGIC {
                return Err(corrupt("keyed overflow page"));
            }
            let next = u64::from_le_bytes(header[8..16].try_into().expect("eight"));
            self.free_page(store, ring, page, Use::Overflow)?;
            page = next;
        }
        Ok(())
    }

    // ---- pages ----

    /// A page for the tree or an overflow chain: the free list's oldest once
    /// the mark has reached the generation that freed it, else one carved
    /// from the last block, else from a new block. Also whether the page's
    /// bytes past its link may be written in place: it was carved, or freed
    /// by a generation already in place (so nothing the ring holds covers it
    /// but links).
    pub(super) fn alloc_page_placed(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        use_: Use,
    ) -> Result<(u64, bool)> {
        let (page, in_place) = match self.take_free(store, ring)? {
            Some((page, freed_by)) => (page, freed_by <= ring.checkpointed()),
            None => (self.carve(store, ring)?, true),
        };
        match use_ {
            Use::Leaf => self.state.leaves += 1,
            Use::Interior => self.state.interiors += 1,
            Use::Overflow => self.state.overflow += 1,
        }
        Ok((page, in_place))
    }

    pub(super) fn take_free(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
    ) -> Result<Option<(u64, u64)>> {
        let head = self.state.free_head;
        if head == NO_PAGE {
            return Ok(None);
        }
        let mut link = [0u8; 16];
        self.read(store, ring, head, &mut link)?;
        let next = u64::from_le_bytes(link[..8].try_into().expect("eight"));
        let freed_by = u64::from_le_bytes(link[8..].try_into().expect("eight"));
        if freed_by > ring.mark() {
            // Waiting for the mark: raise it when the free pages are worth
            // more than the patience and their generation is published.
            if freed_by <= ring.published() && self.state.free * PAGE_BYTES > self.patience() {
                self.raise(store, ring)?;
            } else {
                return Ok(None);
            }
        }
        self.state.free_head = next;
        if next == NO_PAGE {
            self.state.free_tail = NO_PAGE;
        }
        self.state.free -= 1;
        self.stats.pages_reused += 1;
        Ok(Some((head, freed_by)))
    }

    /// A page carved from the last block, or from a new one.
    pub(super) fn carve(&mut self, store: &mut dyn TileStore, ring: &mut RingStore) -> Result<u64> {
        if self.state.block_used == self.state.block_pages {
            let pages = if self.state.block_pages == 0 {
                FIRST_BLOCK_PAGES
            } else {
                (self.state.block_pages * 2).min(NEW_BLOCK_PAGES)
            };
            let at = ring.place_record(store, RecordKind::Heap, pages * PAGE_BYTES)?;
            self.state.block_at = at;
            self.state.block_pages = pages;
            self.state.block_used = 0;
            self.stats.blocks += 1;
        }
        let page = self.state.block_at + self.state.block_used * PAGE_BYTES;
        self.state.block_used += 1;
        self.state.pages += 1;
        self.stats.pages_carved += 1;
        Ok(page)
    }

    /// Puts `page`, which nothing uses any more, at the end of the free
    /// list. Its first sixteen bytes become its link, through the ring: a
    /// published generation may still read the page.
    pub(super) fn free_page(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        page: u64,
        use_: Use,
    ) -> Result<()> {
        self.nodes.forget(page);
        match use_ {
            Use::Leaf => self.state.leaves -= 1,
            Use::Interior => self.state.interiors -= 1,
            Use::Overflow => self.state.overflow -= 1,
        }
        let freeing = ring.published() + 1;
        let mut link = [0u8; 16];
        link[8..].copy_from_slice(&freeing.to_le_bytes());
        ring.stage(store, page, &link)?;
        self.round_bytes += 32;
        let tail = self.state.free_tail;
        if tail == NO_PAGE {
            self.state.free_head = page;
        } else {
            // The old tail's link changes too, and now waits for this
            // generation as well.
            let mut old = [0u8; 16];
            old[..8].copy_from_slice(&page.to_le_bytes());
            old[8..].copy_from_slice(&freeing.to_le_bytes());
            ring.stage(store, tail, &old)?;
        }
        self.state.free_tail = page;
        self.state.free += 1;
        self.freed_open += 1;
        Ok(())
    }

    /// A new tree page, buffered and laid out empty.
    pub(super) fn new_node(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        kind: node::Kind,
        keep: &[usize],
    ) -> Result<(u64, usize)> {
        let use_ = match kind {
            node::Kind::Leaf => Use::Leaf,
            node::Kind::Interior => Use::Interior,
        };
        let (at, direct) = self.alloc_page_placed(store, ring, use_)?;
        let slot = self.nodes.create(ring, store, at, keep, direct)?;
        node::init(self.nodes.page_mut(slot), kind);
        Ok((at, slot))
    }

    /// Moves the leaf of `path`, about to change, to a page no published
    /// generation points at, so its new bytes are written once, straight to
    /// the file, instead of through the ring and then in place again; only
    /// the parent's pointer (or the root) changes through the ring. The page
    /// it leaves is freed: a later change fills it once no reader can need
    /// it. Nothing moves when the leaf was already placed in this
    /// generation, or when no freed page is ready and the pages waiting
    /// already take the free-space allowance: moves never grow the file past
    /// what the format allows for free space.
    pub(super) fn move_leaf(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        path: &mut Path,
    ) -> Result<()> {
        let from = path.pages[0];
        let slot = self.nodes.load(ring, store, from, &[])?;
        if self.nodes.placed(slot) {
            return Ok(());
        }
        // A freed page the mark and a checkpoint have both passed (see
        // `RingStore::writable_through`), else (within the free-space
        // allowance) one carved.
        let head = self.state.free_head;
        let mut ready = false;
        if head != NO_PAGE {
            let mut link = [0u8; 16];
            self.read(store, ring, head, &mut link)?;
            let freed_by = u64::from_le_bytes(link[8..].try_into().expect("eight"));
            ready = freed_by <= ring.mark() && freed_by <= ring.writable_through();
        }
        let to = if ready {
            self.take_free(store, ring)?
                .ok_or(corrupt("keyed free list"))?
                .0
        } else if self.state.free * PAGE_BYTES < self.patience() {
            self.carve(store, ring)?
        } else {
            return Ok(());
        };
        self.state.leaves += 1;
        // Taking the page may have reused the leaf's buffer.
        let slot = self.nodes.load(ring, store, from, &[])?;
        self.nodes.move_to(slot, to, true);
        if path.height == 1 {
            self.set_root((to, 1))?;
        } else {
            let parent = self.nodes.load(ring, store, path.pages[1], &[slot])?;
            let (offset, len) = node::entry(self.nodes.page(parent), path.index[1])?;
            if len < 8 || self.nodes.page(parent)[offset..offset + 8] != from.to_le_bytes() {
                return Err(corrupt("keyed tree cell"));
            }
            self.nodes.page_mut(parent)[offset..offset + 8].copy_from_slice(&to.to_le_bytes());
        }
        self.free_page(store, ring, from, Use::Leaf)?;
        path.pages[0] = to;
        self.stats.leaves_moved += 1;
        Ok(())
    }

    pub(super) fn free_node(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        at: u64,
        kind: node::Kind,
    ) -> Result<()> {
        let use_ = match kind {
            node::Kind::Leaf => Use::Leaf,
            node::Kind::Interior => Use::Interior,
        };
        self.free_page(store, ring, at, use_)
    }
}
