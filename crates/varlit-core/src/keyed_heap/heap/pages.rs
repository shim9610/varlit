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
        // Every page of the chain is taken in this generation: what a page
        // written whole carries as its stamp (`super::super::identity`).
        let generation = ring.published() + 1;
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
            if self.fixed.identity {
                identity::set_link(&mut page[..identity::LINK_BYTES], 0, generation);
            }
            let bytes = crate::width::index(n)?;
            self.rec_read(
                &*store,
                ring,
                src,
                at,
                &mut page[tree::OVERFLOW_AT..tree::OVERFLOW_AT + bytes],
            )?;
            tree::seal(&mut page, page_at, self.fixed.identity);
            // A page carved, or freed by a generation in place, is one no
            // generation from the mark on uses and nothing staged covers
            // past its link: its bytes past the link go straight to the
            // file. The link, which the published free list may still
            // follow, is left as it is: its stamp is then the generation
            // that freed the page (zero for a page carved), no later than
            // this one.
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

    /// Frees every page of the overflow chain of the cell `body`: as many
    /// pages as its bytes past the cell take, and a chain of any other
    /// length (one that loops, or ends early) is refused, as is a page
    /// stamped after the cell's page was written (`identity::check_stamp`):
    /// a page the cell no longer owns is never freed through it.
    pub(super) fn free_chain(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        body: &tree::Body,
    ) -> Result<()> {
        let bad = || corrupt("keyed overflow chain");
        let bytes = body
            .key
            .len
            .checked_add(body.value_len)
            .and_then(|total| total.checked_sub(body.key.local))
            .ok_or_else(bad)?;
        let mut left = tree::chain_pages(bytes);
        let mut page = body.key.overflow;
        while left > 0 {
            if page == NO_PAGE {
                return Err(bad());
            }
            left -= 1;
            // The link and the header, in one read.
            let mut header = [0u8; 32];
            self.read(store, ring, page, &mut header)?;
            identity::check_stamp(&header, body.key.bound)?;
            if &header[16..20] != tree::OVERFLOW_MAGIC {
                return Err(corrupt("keyed overflow page"));
            }
            let next = u64::from_le_bytes(header[24..32].try_into().expect("eight"));
            self.free_page(store, ring, page, Use::Overflow)?;
            page = next;
        }
        if page != NO_PAGE {
            return Err(bad());
        }
        Ok(())
    }

    // ---- pages ----

    /// A page for the tree or an overflow chain: the free list's oldest once
    /// the mark has reached the generation that freed it, else one carved
    /// from the last block, else from a new block.
    pub(super) fn alloc_page(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        use_: Use,
    ) -> Result<u64> {
        Ok(self.alloc_page_placed(store, ring, use_)?.0)
    }

    /// [`Self::alloc_page`], and whether the page's bytes past its link may
    /// be written in place: it was carved, or freed by a generation already
    /// in place (so nothing the ring holds covers it but links).
    pub(super) fn alloc_page_placed(
        &mut self,
        store: &mut dyn TileStore,
        ring: &mut RingStore,
        use_: Use,
    ) -> Result<(u64, bool)> {
        let (page, in_place) = match self.take_free(store, ring)? {
            // A checkpoint durably past the generation that freed it also
            // confirmed that generation: a recovery never checks its writes.
            Some((page, freed_by)) => (page, freed_by <= ring.checkpointed()),
            None => (self.carve(store, ring)?, true),
        };
        let count = match use_ {
            Use::Leaf => &mut self.state.leaves,
            Use::Interior => &mut self.state.interiors,
            Use::Overflow => &mut self.state.overflow,
        };
        *count = count.checked_add(1).ok_or(corrupt("keyed page counts"))?;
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
        // No wait for the mark: until a checkpoint puts it in place, the
        // page's new bytes are in the ring, which no older snapshot reads,
        // and a checkpoint raises the mark, expiring older readers, before
        // it writes anything in place. A crash shows the last publication,
        // whose free list still holds the page. Only bytes written straight
        // to the file wait, for the checkpoint (`alloc_page_placed`).
        // The count and the link were read from the file: a list longer
        // than its count, or a link off a page boundary, is damage.
        let free = self
            .state
            .free
            .checked_sub(1)
            .filter(|_| super::super::on_page_boundary(next))
            .ok_or(corrupt("keyed free list"))?;
        self.state.free_head = next;
        if next == NO_PAGE {
            self.state.free_tail = NO_PAGE;
        }
        self.state.free = free;
        self.stats.pages_reused += 1;
        Ok(Some((head, freed_by)))
    }

    /// A page carved from the last block, or from a new one.
    pub(super) fn carve(&mut self, store: &mut dyn TileStore, ring: &mut RingStore) -> Result<u64> {
        if self.state.block_used == self.state.block_pages {
            // Within the record payload limit: a declared limit bounds the
            // block, never whether storage grows.
            let pages = next_block_pages(self.state.block_pages, self.state.pages, self.wanted)
                .min(super::super::block_pages_within(store.record_limit()))
                .max(1);
            self.wanted = 0;
            let at = ring.place_record(store, RecordKind::Heap, pages * PAGE_BYTES)?;
            self.state.block_at = at;
            self.state.block_pages = pages;
            self.state.block_used = 0;
            self.stats.blocks += 1;
        }
        // `block_used` is below `block_pages`, at most the largest block;
        // the block's place and the page count were read from the file.
        let bad = || corrupt("keyed page counts");
        let page = self
            .state
            .block_at
            .checked_add(self.state.block_used * PAGE_BYTES)
            .ok_or_else(bad)?;
        let pages = self.state.pages.checked_add(1).ok_or_else(bad)?;
        self.state.block_used += 1;
        self.state.pages = pages;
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
        let count = match use_ {
            Use::Leaf => &mut self.state.leaves,
            Use::Interior => &mut self.state.interiors,
            Use::Overflow => &mut self.state.overflow,
        };
        *count = count.checked_sub(1).ok_or(corrupt("keyed page counts"))?;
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
        self.state.free = self
            .state
            .free
            .checked_add(1)
            .ok_or(corrupt("keyed page counts"))?;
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
        let at = self.alloc_page(store, ring, use_)?;
        let slot = self.nodes.create(ring, store, at, keep)?;
        node::init(self.nodes.page_mut(slot), kind);
        Ok((at, slot))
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
