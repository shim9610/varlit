//! The writer's tree pages: 64 page buffers and a scratch page, allocated
//! once when the writer is opened (the 256 KiB the bucket page buffers took
//! before), through which every tree page is read and changed.
//!
//! A changed page is staged whole through the ring when it is written back
//! (when its buffer is needed for another page, or at publication): a
//! reader lays one range over a page, whatever changed in it. A page is
//! marked changed only through the calls that change it.
//!
//! In storage whose pages carry an identity ([`super::identity`]) each of
//! those calls also stamps the page with the generation being built, as
//! its `written`, and a new page with it as its `birth` too: a page names a
//! child only in a write stamped no earlier than the child was taken.

use super::lookup::View;
use super::node::NODE_BYTES;
use crate::matrix_tiles::ring_store::RingStore;
use crate::matrix_tiles::store::{TileSource, TileStore};
use crate::{Error, Result};
use core::sync::atomic::{AtomicU64, Ordering};

/// Page buffers.
pub(crate) const SLOTS: usize = 64;
const HINTS: usize = 256;
const _: () = assert!(SLOTS <= u8::MAX as usize + 1);

#[derive(Clone, Copy, Debug, Default)]
struct Tag {
    dirty: bool,
    /// Used since the clock hand last passed: the buffer gets a second
    /// chance before it is taken for another page.
    used: bool,
}

pub(crate) struct Nodes {
    bytes: Box<[u8]>,
    scratch: Box<[u8]>,
    tags: [Tag; SLOTS],
    /// The offset of the page each buffer holds; `0` for an empty one. Kept
    /// apart from the tags so a search reads one short array.
    ats: [u64; SLOTS],
    /// The buffer a page was last found in, by a hash of its offset: a
    /// guess `slot_of` checks before searching every buffer.
    hint: [u8; HINTS],
    /// The buffer the clock looks at next for one to take.
    hand: usize,
    /// Page bytes written back since [`Self::take_written`] last ran.
    written: u64,
    /// Whether a page read from the file has its checksum checked.
    verify: bool,
    /// Whether pages carry an identity, and the generation the open round
    /// builds: what a page changed now is stamped with. Taken from the ring
    /// whenever a page is loaded or created, which every change follows.
    identity: bool,
    generation: u64,
    /// Cumulative counts for the storage statistics; atomic because lookups
    /// read through `&self`.
    pub(crate) counters: Counters,
}

/// Cumulative counts of the writer's tree lookups and of the whole pages
/// they and its changes visited: found in a buffer (`hits`) or read from
/// the file (`loads`).
#[derive(Debug, Default)]
pub(crate) struct Counters {
    pub(crate) lookups: AtomicU64,
    pub(crate) hits: AtomicU64,
    pub(crate) loads: AtomicU64,
}

impl Counters {
    pub(crate) fn bump(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// `(lookups, hits, loads)`.
    pub(crate) fn get(&self) -> (u64, u64, u64) {
        (
            self.lookups.load(Ordering::Relaxed),
            self.hits.load(Ordering::Relaxed),
            self.loads.load(Ordering::Relaxed),
        )
    }
}

impl Nodes {
    pub(crate) fn new(verify: bool, identity: bool) -> Result<Self> {
        let buffer = |len: usize| -> Result<Box<[u8]>> {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(len)
                .map_err(|_| Error::AllocationFailed {
                    resource: "keyed tree page buffers",
                    requested: len as u64,
                })?;
            bytes.resize(len, 0);
            Ok(bytes.into_boxed_slice())
        };
        Ok(Self {
            bytes: buffer(SLOTS * NODE_BYTES)?,
            scratch: buffer(NODE_BYTES)?,
            tags: [Tag::default(); SLOTS],
            ats: [0; SLOTS],
            hint: [0; HINTS],
            hand: 0,
            written: 0,
            verify,
            identity,
            generation: 0,
            counters: Counters::default(),
        })
    }

    fn range(slot: usize) -> core::ops::Range<usize> {
        slot * NODE_BYTES..(slot + 1) * NODE_BYTES
    }

    fn hint_of(at: u64) -> usize {
        ((at / NODE_BYTES as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize % HINTS
    }

    fn slot_of(&mut self, at: u64) -> Option<usize> {
        if at == 0 {
            return None;
        }
        let hint = Self::hint_of(at);
        let guess = usize::from(self.hint[hint]);
        if self.ats[guess] == at {
            return Some(guess);
        }
        let slot = self.ats.iter().position(|&held| held == at)?;
        self.hint[hint] = u8::try_from(slot).unwrap_or(0);
        Some(slot)
    }

    fn slot_containing(&self, offset: u64) -> Option<usize> {
        self.ats
            .iter()
            .position(|&at| at != 0 && at <= offset && offset - at < NODE_BYTES as u64)
    }

    /// Reads as the writer sees the file: buffered pages over `ring`.
    pub(crate) fn read(
        &self,
        ring: &RingStore,
        store: &dyn TileSource,
        at: u64,
        buf: &mut [u8],
    ) -> Result<()> {
        super::check_offset(at, buf.len())?;
        let whole = buf.len() == NODE_BYTES;
        if let Some(slot) = self.slot_containing(at) {
            if whole {
                Counters::bump(&self.counters.hits);
            }
            let start = crate::width::index(at - self.ats[slot])?;
            let bytes = self.bytes[Self::range(slot)]
                .get(start..start + buf.len())
                .ok_or(Error::InvalidCanonicalEncoding(
                    "a read crosses a keyed tree page",
                ))?;
            buf.copy_from_slice(bytes);
            return Ok(());
        }
        if whole {
            Counters::bump(&self.counters.loads);
        }
        ring.read(store, at, buf)?;
        if self.verify && whole {
            super::tree::check(buf, at, self.identity)?;
        }
        Ok(())
    }

    /// The generation the open round builds, as the ring says now.
    fn refresh(&mut self, ring: &RingStore) {
        self.generation = ring.published() + 1;
    }

    /// Notes that the page in `slot` changes: it is written back, and in
    /// storage with page identities stamped as written in this generation.
    fn touch(&mut self, slot: usize) {
        self.tags[slot].dirty = true;
        if self.identity {
            let link = &mut self.bytes[Self::range(slot)][..super::identity::LINK_BYTES];
            super::identity::set_written(link, self.generation);
        }
    }

    /// A buffer for the page at `at`, not one of `keep`: the one holding
    /// it, else, by a clock over the buffers, an empty one or one not used
    /// since the hand last passed (written back first).
    fn take(
        &mut self,
        ring: &mut RingStore,
        store: &mut dyn TileStore,
        at: u64,
        keep: &[usize],
    ) -> Result<(usize, bool)> {
        if let Some(slot) = self.slot_of(at) {
            self.tags[slot].used = true;
            return Ok((slot, true));
        }
        // Two turns clear every mark, so a third finds a buffer unless
        // `keep` names them all.
        let mut found = None;
        for _ in 0..3 * SLOTS {
            let slot = self.hand;
            self.hand = (self.hand + 1) % SLOTS;
            if keep.contains(&slot) {
                continue;
            }
            if self.ats[slot] == 0 || !self.tags[slot].used {
                found = Some(slot);
                break;
            }
            self.tags[slot].used = false;
        }
        let slot = found.ok_or(Error::InvalidCanonicalEncoding("keyed tree page buffers"))?;
        self.write_back(ring, store, slot)?;
        self.hint[Self::hint_of(at)] = u8::try_from(slot).unwrap_or(0);
        self.ats[slot] = at;
        self.tags[slot] = Tag {
            dirty: false,
            used: true,
        };
        Ok((slot, false))
    }

    /// The buffer holding the page at `at`, read when not held, never one of
    /// `keep`.
    pub(crate) fn load(
        &mut self,
        ring: &mut RingStore,
        store: &mut dyn TileStore,
        at: u64,
        keep: &[usize],
    ) -> Result<usize> {
        super::check_offset(at, NODE_BYTES)?;
        self.refresh(ring);
        let (slot, held) = self.take(ring, store, at, keep)?;
        Counters::bump(match held {
            true => &self.counters.hits,
            false => &self.counters.loads,
        });
        if !held {
            let page = &mut self.bytes[Self::range(slot)];
            let read = ring
                .read(&*store, at, page)
                .and_then(|()| match self.verify {
                    true => super::tree::check(page, at, self.identity),
                    false => Ok(()),
                });
            if let Err(error) = read {
                self.tags[slot] = Tag::default();
                self.ats[slot] = 0;
                return Err(error);
            }
        }
        Ok(slot)
    }

    /// A buffer for a new page, zeroed: with page identities, born and
    /// written in this generation.
    pub(crate) fn create(
        &mut self,
        ring: &mut RingStore,
        store: &mut dyn TileStore,
        at: u64,
        keep: &[usize],
    ) -> Result<usize> {
        self.refresh(ring);
        let (slot, _) = self.take(ring, store, at, keep)?;
        let page = &mut self.bytes[Self::range(slot)];
        page.fill(0);
        if self.identity {
            let link = &mut page[..super::identity::LINK_BYTES];
            super::identity::set_link(link, self.generation, self.generation);
        }
        self.tags[slot].dirty = true;
        Ok(slot)
    }

    pub(crate) fn page(&self, slot: usize) -> &[u8] {
        &self.bytes[Self::range(slot)]
    }

    pub(crate) fn page_mut(&mut self, slot: usize) -> &mut [u8] {
        self.touch(slot);
        &mut self.bytes[Self::range(slot)]
    }

    pub(crate) fn at(&self, slot: usize) -> u64 {
        self.ats[slot]
    }

    /// A buffer to change, and the scratch page.
    pub(crate) fn with_scratch(&mut self, slot: usize) -> (&mut [u8], &mut [u8]) {
        self.touch(slot);
        (&mut self.bytes[Self::range(slot)], &mut self.scratch)
    }

    /// Two buffers to change, and the scratch page.
    pub(crate) fn pair_with_scratch(
        &mut self,
        a: usize,
        b: usize,
    ) -> (&mut [u8], &mut [u8], &mut [u8]) {
        assert!(a != b && a < SLOTS && b < SLOTS);
        self.touch(a);
        self.touch(b);
        let (low, high, swap) = if a < b { (a, b, false) } else { (b, a, true) };
        let (first, second) = self.bytes.split_at_mut(high * NODE_BYTES);
        let low_page = &mut first[low * NODE_BYTES..(low + 1) * NODE_BYTES];
        let high_page = &mut second[..NODE_BYTES];
        let scratch = &mut self.scratch[..];
        if swap {
            (high_page, low_page, scratch)
        } else {
            (low_page, high_page, scratch)
        }
    }

    /// Forgets the page at `at` without writing it back: it was freed.
    pub(crate) fn forget(&mut self, at: u64) {
        if let Some(slot) = self.slot_of(at) {
            self.tags[slot] = Tag::default();
            self.ats[slot] = 0;
        }
    }

    /// Stages a changed buffer whole.
    fn write_back(
        &mut self,
        ring: &mut RingStore,
        store: &mut dyn TileStore,
        slot: usize,
    ) -> Result<()> {
        let at = self.ats[slot];
        if at == 0 || !self.tags[slot].dirty {
            return Ok(());
        }
        let page = &mut self.bytes[Self::range(slot)];
        super::tree::seal(page, at, self.identity);
        ring.stage(store, at, page)?;
        self.written += NODE_BYTES as u64;
        self.tags[slot].dirty = false;
        Ok(())
    }

    /// Page bytes written back since the last call, and starts counting
    /// again.
    pub(crate) fn take_written(&mut self) -> u64 {
        core::mem::take(&mut self.written)
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.tags.iter().any(|tag| tag.dirty)
    }

    /// Writes back every changed buffer.
    pub(crate) fn flush(&mut self, ring: &mut RingStore, store: &mut dyn TileStore) -> Result<()> {
        for slot in 0..SLOTS {
            self.write_back(ring, store, slot)?;
        }
        Ok(())
    }
}

/// The writer's view of the file for lookups: its pages over its ring.
pub(crate) struct HeapView<'a> {
    pub(crate) ring: &'a RingStore,
    pub(crate) nodes: &'a Nodes,
}

impl View for HeapView<'_> {
    fn read(&mut self, source: &dyn TileSource, at: u64, buf: &mut [u8]) -> Result<()> {
        self.nodes.read(self.ring, source, at, buf)
    }
}
