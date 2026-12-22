//! Keyed records stored once per key, in a B-tree of 4 KiB pages kept
//! inside the file (see `docs/design/bounded-keyed-storage.md`).
//!
//! Every page lives in keyed storage blocks, internal records of the
//! primary file, and changes through the write-ahead ring of a
//! [`RingStore`](crate::matrix_tiles::ring_store::RingStore), as matrix
//! tiles do, so a publication is atomic and a reader keeps its snapshot
//! until the ring moves past it.
//!
//! - **Metadata** (one record): the ring's place, the free-space ratio, the
//!   change budget and the mutable state: the tree's root, counters, the
//!   free page list and the block pages are being carved from.
//! - **Blocks**: records of whole 4 KiB pages, appended when the free page
//!   list has nothing to give; each new block is twice the last, up to
//!   16 MiB.
//! - **Tree pages** ([`node`]): leaves hold records (key then value) in key
//!   order; interior pages hold a child and a separator per entry. A record
//!   or separator too long for its page continues in a chain of overflow
//!   pages.
//! - **Free pages**: a list, oldest first, each page's first 16 bytes naming
//!   the next and the generation that freed it. A page is taken again once
//!   no reader or recovery can show a generation that used it.
//! - **Page identity** ([`identity`]): in storage created by this build, a
//!   tree page's first 16 bytes say in which generation it was last written
//!   and in which it was taken, and every page's checksum covers its file
//!   offset, so a page that is not the one its parent named is refused.

mod cache;
pub(crate) mod heap;
#[cfg(kani)]
#[path = "../verification/keyed_heap.rs"]
mod heap_proofs;
pub(crate) mod identity;
pub(crate) mod lookup;
pub(crate) mod node;
pub(crate) mod nodes;
pub(crate) mod reader;
#[cfg(test)]
mod tests;
pub(crate) mod tree;

use crate::{Error, Result};

pub(crate) const META_MAGIC: &[u8; 4] = b"VKMT";
pub(crate) const META_VERSION: u16 = 7;
/// The version of a metadata record that ends in a log region area
/// ([`META_LOG_AREA_AT`]): what a file with keyed storage, no matrix and
/// `log_storage: region` carries, so that a build that reads only
/// [`META_VERSION`] refuses it. Every other file keeps [`META_VERSION`],
/// bit for bit.
pub(crate) const LOG_META_VERSION: u16 = 8;
/// The versions of the two layouts above whose pages carry an identity
/// ([`identity`]): what every keyed storage this build creates carries, so
/// that a build that does not check identities refuses it by its version
/// instead of writing pages without one. A file of [`META_VERSION`] or
/// [`LOG_META_VERSION`] keeps its version and its pages' layout.
pub(crate) const ID_META_VERSION: u16 = 9;
pub(crate) const ID_LOG_META_VERSION: u16 = 10;
/// The fixed, checksummed part of the metadata record.
pub(crate) const META_FIXED_LEN: u64 = 64;
/// Where the ring keeps its overflow list head: the first mutable field.
pub(crate) const META_OVERFLOW_HEAD_AT: u64 = META_FIXED_LEN;
/// The mutable state, changed through the ring.
pub(crate) const META_STATE_AT: u64 = META_OVERFLOW_HEAD_AT + 8;
pub(crate) const META_STATE_LEN: u64 = State::FIELDS as u64 * 8;
/// The first branch: one root per keyed block type, changed through the
/// ring.
pub(crate) const META_ROOTS_AT: u64 = META_STATE_AT + META_STATE_LEN;
pub(crate) const META_ROOTS_LEN: u64 = MAX_TYPES as u64 * ROOT_BYTES as u64;
pub(crate) const META_LEN: u64 = META_ROOTS_AT + META_ROOTS_LEN;
/// Where a metadata record of [`LOG_META_VERSION`] keeps the file's log
/// region area (`matrix_tiles/log_region.rs`): after everything a record of
/// [`META_VERSION`] holds, so every other offset is the same in both.
pub(crate) const META_LOG_AREA_AT: u64 = META_LEN;
/// The length of a metadata record of [`LOG_META_VERSION`]: longer by the
/// most bytes a log region area takes, as the matrix's metadata record
/// reserves, so a tail entry with a hash chain head fits without another
/// version of the record.
pub(crate) const LOG_META_LEN: u64 =
    META_LOG_AREA_AT + crate::matrix_tiles::log_region::LOG_AREA_MAX_LEN;
/// Keyed block types one file holds, and the bytes of each one's root.
pub(crate) const MAX_TYPES: usize = 64;
const ROOT_BYTES: usize = 16;

/// Every page of keyed storage: tree, overflow and free pages.
pub(crate) const PAGE_BYTES: u64 = node::NODE_BYTES as u64;
/// The first block, in pages. Each later block doubles the one before,
/// up to the larger of [`NEW_BLOCK_PAGES`] (1 MiB) and an eighth of the
/// pages the file already holds, so the pages a file carries unused stay
/// a bounded share of it; a batch may ask for more, up to
/// [`MAX_BLOCK_PAGES`], the largest block a file may hold. Blocks are
/// appended as holes, so pages not used yet take no disk space.
pub(crate) const FIRST_BLOCK_PAGES: u64 = 16;
pub(crate) const NEW_BLOCK_PAGES: u64 = 256;
pub(crate) const MAX_BLOCK_PAGES: u64 = 4096;

/// The pages of the next block: twice the last, within the share above,
/// and at least `wanted` (what a batch asked for), never more than
/// [`MAX_BLOCK_PAGES`].
pub(crate) fn next_block_pages(last: u64, pages: u64, wanted: u64) -> u64 {
    if last == 0 {
        return FIRST_BLOCK_PAGES.max(wanted).min(MAX_BLOCK_PAGES);
    }
    let share = NEW_BLOCK_PAGES.max(pages / 8);
    last.saturating_mul(2)
        .min(share)
        .max(wanted)
        .clamp(FIRST_BLOCK_PAGES, MAX_BLOCK_PAGES)
}
/// The most pages a block may hold under a record payload limit of
/// `record_limit` bytes. A block is one record, which keeps room to start
/// its first page on a page boundary wherever the record's header puts it
/// (`RingStore::place_record`), so a block within this many pages is never
/// refused for the limit, and storage keeps growing in blocks of it.
pub(crate) const fn block_pages_within(record_limit: u64) -> u64 {
    record_limit.saturating_sub(crate::matrix_tiles::ring_store::PAGE_ALIGN - 1) / PAGE_BYTES
}
/// The change budget's bounds and default.
/// The write-ahead ring of a new file's keyed storage when the format
/// declares none. The ring is a fixed part of the file; the writer ends a
/// round before a publication outgrows it, so a small ring costs more
/// publications during bulk loads, not file space.
pub(crate) const DEFAULT_RING_BYTES: u64 = 2 << 20;
pub(crate) const MIN_BUDGET: u64 = 1 << 20;
pub(crate) const MAX_BUDGET: u64 = 1 << 40;
pub(crate) const DEFAULT_BUDGET: u64 = 64 << 20;

/// No page.
pub(crate) const NO_PAGE: u64 = 0;

/// A block id no record may use.
pub(crate) const RESERVED_BLOCK: u32 = u32::MAX;

// ---- metadata ----

/// The fixed part of the metadata record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Fixed {
    /// Free-space ratio in thousandths of live bytes.
    pub ratio_permille: u16,
    pub ring: (u64, u64),
    /// Bytes one round may allocate before the writer publishes it.
    pub budget: u64,
    /// What tells this keyed storage from any other created in the same
    /// file object: written once at create, all zero when the storage
    /// shares a matrix's ring (the matrix's metadata carries the identity).
    pub creation: [u8; 16],
    /// Whether the record ends in a log region area: it then carries
    /// [`LOG_META_VERSION`] (or [`ID_LOG_META_VERSION`]) and is
    /// [`LOG_META_LEN`] bytes long.
    pub log: bool,
    /// Whether the pages carry an identity ([`identity`]): the record then
    /// carries [`ID_META_VERSION`] or [`ID_LOG_META_VERSION`]. Fixed when the
    /// storage is created: a writer keeps the layout of the file it opened.
    pub identity: bool,
}

/// Where in the metadata record the creation identity is.
pub(crate) const META_CREATION_AT: u64 = 8;

impl Fixed {
    /// A fixed part for a new keyed storage, its ring not yet known. Its
    /// pages carry an identity.
    pub(crate) fn new(ratio_permille: u16, budget: u64) -> crate::Result<Self> {
        if !(10..=50).contains(&ratio_permille) {
            return Err(crate::Error::InvalidFormatSpec(
                "keyed storage free-space ratio must be 1 to 5 %",
            ));
        }
        if !(MIN_BUDGET..=MAX_BUDGET).contains(&budget) {
            return Err(crate::Error::InvalidFormatSpec(
                "keyed storage change budget must be 1 MiB to 1 TiB",
            ));
        }
        Ok(Self {
            ratio_permille,
            ring: (0, 0),
            budget,
            creation: [0; 16],
            log: false,
            identity: true,
        })
    }

    /// The layout version a metadata record carries: one that says whether
    /// it ends in a log region area and whether its pages carry an identity.
    pub(crate) const fn version_for(log: bool, identity: bool) -> u16 {
        match (log, identity) {
            (false, false) => META_VERSION,
            (true, false) => LOG_META_VERSION,
            (false, true) => ID_META_VERSION,
            (true, true) => ID_LOG_META_VERSION,
        }
    }

    /// The layout of a metadata record of `version`: `(log, identity)`,
    /// `None` for a version this build does not read.
    pub(crate) const fn layout_of(version: u16) -> Option<(bool, bool)> {
        match version {
            META_VERSION => Some((false, false)),
            LOG_META_VERSION => Some((true, false)),
            ID_META_VERSION => Some((false, true)),
            ID_LOG_META_VERSION => Some((true, true)),
            _ => None,
        }
    }

    /// The payload length of a metadata record with (`log`) or without a
    /// log region area.
    pub(crate) const fn len_for(log: bool) -> u64 {
        if log { LOG_META_LEN } else { META_LEN }
    }

    /// Refuses a record whose layout is not the one the format declares:
    /// with a log region area exactly when `log`. Both are intact records,
    /// so the answer is the version mismatch, not damage; the version
    /// expected is the declared layout with the record's page identity.
    pub(crate) fn require_log(self, log: bool) -> Result<Self> {
        if self.log != log {
            return Err(crate::Error::StorageVersionMismatch {
                storage: "keyed storage",
                expected: Self::version_for(log, self.identity),
                actual: Self::version_for(self.log, self.identity),
            });
        }
        Ok(self)
    }

    pub(crate) fn encode(&self) -> [u8; crate::width::small(META_FIXED_LEN)] {
        let mut out = [0u8; crate::width::small(META_FIXED_LEN)];
        out[0..4].copy_from_slice(META_MAGIC);
        out[4..6].copy_from_slice(&Self::version_for(self.log, self.identity).to_le_bytes());
        out[6..8].copy_from_slice(&self.ratio_permille.to_le_bytes());
        out[8..24].copy_from_slice(&self.creation);
        out[24..32].copy_from_slice(&self.ring.0.to_le_bytes());
        out[32..40].copy_from_slice(&self.ring.1.to_le_bytes());
        out[40..48].copy_from_slice(&self.budget.to_le_bytes());
        let crc = crc32fast::hash(&out[..56]);
        out[56..60].copy_from_slice(&crc.to_le_bytes());
        out
    }

    pub(crate) fn decode(bytes: &[u8; crate::width::small(META_FIXED_LEN)]) -> Result<Self> {
        let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight"));
        if &bytes[0..4] != META_MAGIC
            || crc32fast::hash(&bytes[..56])
                != u32::from_le_bytes(bytes[56..60].try_into().expect("four"))
        {
            return Err(corrupt("keyed storage metadata"));
        }
        // An intact record of another layout version is not damage.
        // Every version this build reads has the same fixed part; whether
        // the record ends in a log region area is its format's declaration
        // ([`Self::require_log`]), and whether its pages carry an identity
        // is the file's.
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        let Some((log, identity)) = Self::layout_of(version) else {
            return Err(crate::Error::StorageVersionMismatch {
                storage: "keyed storage",
                expected: ID_META_VERSION,
                actual: version,
            });
        };
        let ratio_permille = u16::from_le_bytes([bytes[6], bytes[7]]);
        let ring = (word(24), word(32));
        let budget = word(40);
        if !(10..=50).contains(&ratio_permille)
            || !(MIN_BUDGET..=MAX_BUDGET).contains(&budget)
            || !(crate::matrix_tiles::wal::MIN_RING..=crate::matrix_tiles::wal::MAX_RING_BYTES)
                .contains(&ring.1)
        {
            return Err(corrupt("keyed storage metadata"));
        }
        Ok(Self {
            ratio_permille,
            ring,
            budget,
            creation: bytes[8..24].try_into().expect("sixteen"),
            log,
            identity,
        })
    }
}

/// The ring an intact metadata record names, from its first bytes.
pub(crate) fn ring_of_metadata(bytes: &[u8]) -> Option<(u64, u64)> {
    let fixed = bytes.get(..crate::width::small(META_FIXED_LEN))?;
    Some(Fixed::decode(fixed.try_into().ok()?).ok()?.ring)
}

/// The mutable state in the metadata record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct State {
    /// Live keys, and the bytes of their keys and values.
    pub keys: u64,
    pub record_bytes: u64,
    /// Pages carved from blocks so far: every page the storage has.
    pub pages: u64,
    /// The free page list, oldest first, and its length.
    pub free_head: u64,
    pub free_tail: u64,
    pub free: u64,
    /// The block pages are being carved from: its first page, its pages and
    /// how many are carved.
    pub block_at: u64,
    pub block_pages: u64,
    pub block_used: u64,
    /// Leaf, interior and overflow pages.
    pub leaves: u64,
    pub interiors: u64,
    pub overflow: u64,
}

impl State {
    pub(crate) const FIELDS: usize = 16;

    const fn fields(&self) -> [u64; Self::FIELDS] {
        [
            0,
            0,
            self.keys,
            self.record_bytes,
            self.pages,
            self.free_head,
            self.free_tail,
            self.free,
            self.block_at,
            self.block_pages,
            self.block_used,
            self.leaves,
            self.interiors,
            self.overflow,
            0,
            0,
        ]
    }

    pub(crate) fn encode(&self) -> [u8; Self::FIELDS * 8] {
        let mut out = [0u8; Self::FIELDS * 8];
        for (index, field) in self.fields().into_iter().enumerate() {
            out[index * 8..index * 8 + 8].copy_from_slice(&field.to_le_bytes());
        }
        out
    }

    pub(crate) fn decode(bytes: &[u8; Self::FIELDS * 8]) -> Result<Self> {
        let word = |index: usize| {
            u64::from_le_bytes(bytes[index * 8..index * 8 + 8].try_into().expect("eight"))
        };
        let state = Self {
            keys: word(2),
            record_bytes: word(3),
            pages: word(4),
            free_head: word(5),
            free_tail: word(6),
            free: word(7),
            block_at: word(8),
            block_pages: word(9),
            block_used: word(10),
            leaves: word(11),
            interiors: word(12),
            overflow: word(13),
        };
        // The counts come from the file: added up checked, so counts that
        // pass a `u64` are damage and not a sum that wraps.
        let counted = state
            .leaves
            .checked_add(state.interiors)
            .and_then(|pages| pages.checked_add(state.overflow))
            .and_then(|pages| pages.checked_add(state.free));
        if word(0) != 0
            || word(1) != 0
            || state.block_used > state.block_pages
            || state.block_pages > MAX_BLOCK_PAGES
            || counted != Some(state.pages)
            || (state.free == 0) != (state.free_head == NO_PAGE)
            || !on_page_boundary(state.free_head)
            || !on_page_boundary(state.free_tail)
            || !on_page_boundary(state.block_at)
            || word(14) != 0
            || word(15) != 0
        {
            return Err(corrupt("keyed storage state"));
        }
        Ok(state)
    }

    /// Refuses a state whose free list or open block is not inside a file
    /// of `file_len` bytes: checked where the state is read with the file's
    /// length at hand, when keyed storage is opened.
    pub(crate) fn check_within(&self, file_len: u64) -> Result<()> {
        let block_end = self
            .block_pages
            .checked_mul(PAGE_BYTES)
            .and_then(|bytes| self.block_at.checked_add(bytes));
        if !page_within(self.free_head, file_len)
            || !page_within(self.free_tail, file_len)
            || block_end.is_none_or(|end| end > file_len)
        {
            return Err(corrupt("keyed storage state names pages past the file"));
        }
        Ok(())
    }
}

/// One keyed block type's tree: its block id, root page and height
/// (1: the root is a leaf). An unused slot is all zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TypeRoot {
    pub block_id: u32,
    pub height: u32,
    pub page: u64,
}

impl TypeRoot {
    pub(crate) const fn root(&self) -> (u64, u64) {
        (self.page, self.height as u64)
    }
}

/// The first branch of keyed storage: the slots of the block types, in the
/// order each first stored a key. A key is stored without its block id;
/// the slot says which type's tree holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Roots {
    pub slots: [TypeRoot; MAX_TYPES],
}

impl Default for Roots {
    fn default() -> Self {
        Self {
            slots: [TypeRoot::default(); MAX_TYPES],
        }
    }
}

impl Roots {
    /// The slot of `block_id`, when it has stored a key.
    pub(crate) fn find(&self, block_id: u32) -> Option<usize> {
        self.slots
            .iter()
            .take_while(|slot| slot.height != 0)
            .position(|slot| slot.block_id == block_id)
    }

    /// The height of the tallest tree, 0 when no slot is in use.
    pub(crate) fn tallest(&self) -> u64 {
        self.slots[..self.used()]
            .iter()
            .map(|slot| u64::from(slot.height))
            .max()
            .unwrap_or(0)
    }

    /// Slots in use: they come first.
    pub(crate) fn used(&self) -> usize {
        self.slots
            .iter()
            .take_while(|slot| slot.height != 0)
            .count()
    }

    pub(crate) fn encode(&self) -> [u8; crate::width::small(META_ROOTS_LEN)] {
        let mut out = [0u8; crate::width::small(META_ROOTS_LEN)];
        for (slot, bytes) in self.slots.iter().zip(out.as_chunks_mut::<ROOT_BYTES>().0) {
            bytes[0..4].copy_from_slice(&slot.block_id.to_le_bytes());
            bytes[4..8].copy_from_slice(&slot.height.to_le_bytes());
            bytes[8..16].copy_from_slice(&slot.page.to_le_bytes());
        }
        out
    }

    pub(crate) fn decode(bytes: &[u8; crate::width::small(META_ROOTS_LEN)]) -> Result<Self> {
        let mut roots = Self::default();
        for (slot, raw) in roots
            .slots
            .iter_mut()
            .zip(bytes.as_chunks::<ROOT_BYTES>().0)
        {
            *slot = TypeRoot {
                block_id: u32::from_le_bytes(raw[0..4].try_into().expect("four")),
                height: u32::from_le_bytes(raw[4..8].try_into().expect("four")),
                page: u64::from_le_bytes(raw[8..16].try_into().expect("eight")),
            };
        }
        let used = roots.used();
        for (index, slot) in roots.slots.iter().enumerate() {
            // Used slots hold distinct block ids, and distinct root pages on
            // page boundaries: two trees never share a page.
            let valid = if index < used {
                slot.page != NO_PAGE
                    && on_page_boundary(slot.page)
                    && slot.height as usize <= tree::MAX_HEIGHT
                    && slot.block_id != RESERVED_BLOCK
                    && roots.slots[..index]
                        .iter()
                        .all(|other| other.block_id != slot.block_id && other.page != slot.page)
            } else {
                *slot == TypeRoot::default()
            };
            if !valid {
                return Err(corrupt("keyed storage roots"));
            }
        }
        Ok(roots)
    }

    /// Refuses roots that are not inside a file of `file_len` bytes; see
    /// [`State::check_within`].
    pub(crate) fn check_within(&self, file_len: u64) -> Result<()> {
        if self.slots[..self.used()]
            .iter()
            .any(|slot| !page_within(slot.page, file_len))
        {
            return Err(corrupt("keyed storage roots name pages past the file"));
        }
        Ok(())
    }
}

/// Whether `page` is where a page may start: every page of keyed storage
/// starts on a [`PAGE_BYTES`] boundary of the file ([`NO_PAGE`] is one).
pub(crate) const fn on_page_boundary(page: u64) -> bool {
    page.is_multiple_of(PAGE_BYTES)
}

/// Whether `page` names no page, or a page that ends inside a file of
/// `file_len` bytes.
const fn page_within(page: u64, file_len: u64) -> bool {
    match page.checked_add(PAGE_BYTES) {
        Some(end) => page == NO_PAGE || end <= file_len,
        None => false,
    }
}

/// Refuses a read of `len` bytes at `at` that ends past the largest file
/// offset: page offsets come from the file, and one near the top of a
/// `u64` is damage, never an offset to add to.
pub(crate) fn check_offset(at: u64, len: usize) -> Result<()> {
    match at.checked_add(len as u64) {
        Some(end) if end <= i64::MAX as u64 => Ok(()),
        _ => Err(corrupt("keyed page offset")),
    }
}

pub(crate) const fn corrupt(what: &'static str) -> Error {
    Error::InvalidCanonicalEncoding(what)
}

#[cfg(test)]
mod block_growth {
    use super::*;

    #[test]
    fn blocks_double_within_a_share_of_the_file_and_grow_for_a_batch() {
        assert_eq!(next_block_pages(0, 0, 0), FIRST_BLOCK_PAGES);
        assert_eq!(next_block_pages(16, 16, 0), 32);
        // A small file carries at most 1 MiB of pages it does not use.
        assert_eq!(next_block_pages(256, 600, 0), NEW_BLOCK_PAGES);
        // A large one an eighth of what it holds, up to the largest block.
        assert_eq!(next_block_pages(256, 8 * 1000, 0), 512);
        assert_eq!(next_block_pages(4096, 1 << 30, 0), MAX_BLOCK_PAGES);
        // A batch asks for what it needs, still within the largest block.
        assert_eq!(next_block_pages(16, 16, 3000), 3000);
        assert_eq!(next_block_pages(0, 0, 1 << 20), MAX_BLOCK_PAGES);
    }

    #[test]
    fn a_block_fits_the_record_payload_limit() {
        let room =
            |pages: u64| pages * PAGE_BYTES + (crate::matrix_tiles::ring_store::PAGE_ALIGN - 1);
        for limit in [8191, 1 << 20, (1 << 20) + 4095, 64 << 20, u64::MAX] {
            let pages = block_pages_within(limit);
            assert!(pages >= 1);
            assert!(room(pages) <= limit, "{limit}");
            assert!(
                pages == u64::MAX / PAGE_BYTES || room(pages + 1) > limit,
                "{limit}"
            );
        }
        // 1 MiB holds 255 pages and the alignment room, not 256.
        assert_eq!(block_pages_within(1 << 20), 255);
        assert_eq!(block_pages_within(8190), 0);
    }
}
