//! Page identity: what tells a page from another page with a valid
//! checksum that is not the one its parent named (see `docs/spec.md`,
//! "Page identity").
//!
//! A page's first 16 bytes are its link. A free page's link names the next
//! free page and the generation that freed it (`next u64 | freeing u64`).
//! In storage whose pages carry an identity (metadata version 9 or 10):
//!
//! - a **tree page**'s link is `written u64 | birth u64`: the generation in
//!   which its bytes last changed, and the one in which it was taken from
//!   the free list or carved (unchanged by later writes). Its checksum
//!   covers the link and the page's file offset.
//! - an **overflow page**'s link is left as the page was found when it is
//!   written in place (the published free list may still follow it), so
//!   only its second word, the page's *stamp*, means anything: the
//!   generation that took it when it is written whole through the ring, the
//!   generation that last freed it when it is written in place over a freed
//!   page, zero when it was carved from a block. Its checksum covers its
//!   file offset but not the link.
//!
//! Every stamp is a generation no later than the one in which the page was
//! taken, and a tree page names a child or an overflow chain only after the
//! page was taken, in a write stamped with that generation or a later one.
//! So in every tree the writer leaves, for each page `P` and each page `C`
//! it names (a child, or a page of an overflow chain a cell of `P` heads),
//! `stamp(C) <= written(P)`. A page that a parent names but that was freed
//! after the parent was written (a lost or misplaced write left the parent
//! older than the tree around it) carries the generation that freed it, or
//! a later one that took it again, and fails that check.
//!
//! Pages of storage created before identities (versions 7 and 8) have zero
//! links while in use: they are not checked, and every bound read from them
//! is [`UNCHECKED`].

use super::node::{PageError, PageResult};

/// The bound of a page that carries no identity: every stamp passes it.
pub(crate) const UNCHECKED: u64 = u64::MAX;

/// Bytes of a page's link.
pub(crate) const LINK_BYTES: usize = 16;

/// A link's first word: a tree page's `written` generation (a free page's
/// next page).
pub(crate) fn written(link: &[u8]) -> u64 {
    word(link, 0)
}

/// A link's second word: a page's stamp, a tree page's birth (a free page's
/// freeing generation).
pub(crate) fn stamp(link: &[u8]) -> u64 {
    word(link, 8)
}

fn word(link: &[u8], at: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&link[at..at + 8]);
    u64::from_le_bytes(bytes)
}

/// Writes a tree page's link: `written | birth`.
pub(crate) fn set_link(link: &mut [u8], written: u64, birth: u64) {
    link[0..8].copy_from_slice(&written.to_le_bytes());
    link[8..16].copy_from_slice(&birth.to_le_bytes());
}

/// Sets a tree page's `written` generation, keeping its birth.
pub(crate) fn set_written(link: &mut [u8], written: u64) {
    link[0..8].copy_from_slice(&written.to_le_bytes());
}

/// The bound the children and overflow chains of the tree page with this
/// link are held to: its `written` generation, or [`UNCHECKED`] for a page
/// that carries none (a page of storage created before identities, whose
/// link is zero).
pub(crate) fn bound(link: &[u8]) -> u64 {
    match written(link) {
        0 => UNCHECKED,
        written => written,
    }
}

/// Checks the link of a tree page reached from a parent whose bound is
/// `bound` ([`UNCHECKED`] for a root), and returns the bound of the page's
/// own children. In storage whose pages carry an identity (`identity`) a
/// tree page was written and taken in some generation (both at least 1),
/// taken no later than written, and taken no later than its parent was
/// written; elsewhere nothing is checked.
pub(crate) fn check_tree(link: &[u8], bound: u64, identity: bool) -> PageResult<u64> {
    if !identity {
        return Ok(UNCHECKED);
    }
    let written = written(link);
    let birth = stamp(link);
    if birth == 0 || written < birth {
        return Err(PageError("keyed page identity"));
    }
    if birth > bound {
        return Err(PageError("keyed page reached through a stale parent"));
    }
    Ok(written)
}

/// Checks the stamp of an overflow page of a chain a cell of a page with
/// bound `bound` heads: no later than that page was written.
pub(crate) fn check_stamp(link: &[u8], bound: u64) -> PageResult<()> {
    if stamp(link) > bound {
        return Err(PageError(
            "keyed overflow page reached through a stale cell",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(written: u64, birth: u64) -> [u8; 16] {
        let mut link = [0u8; 16];
        set_link(&mut link, written, birth);
        link
    }

    #[test]
    fn a_child_taken_after_its_parent_was_written_is_refused() {
        // A root: anything taken and written.
        assert_eq!(check_tree(&link(9, 3), UNCHECKED, true), Ok(9));
        // A child taken before or in the generation its parent was written.
        assert_eq!(check_tree(&link(12, 5), 5, true), Ok(12));
        assert_eq!(check_tree(&link(5, 5), 7, true), Ok(5));
        // Taken after: the parent is older than the tree around it.
        assert!(check_tree(&link(12, 8), 7, true).is_err());
        // No identity where the storage has them, or one taken after it was
        // written: damage.
        assert!(check_tree(&link(0, 0), UNCHECKED, true).is_err());
        assert!(check_tree(&link(3, 4), UNCHECKED, true).is_err());
        // Storage without identities checks nothing.
        assert_eq!(check_tree(&link(0, 0), 1, false), Ok(UNCHECKED));
        assert_eq!(check_tree(&link(12, 8), 7, false), Ok(UNCHECKED));
    }

    #[test]
    fn a_page_without_an_identity_bounds_nothing() {
        assert_eq!(bound(&[0; 16]), UNCHECKED);
        assert_eq!(bound(&link(4, 1)), 4);
        let mut page = link(4, 1);
        set_written(&mut page, 6);
        assert_eq!((written(&page), stamp(&page)), (6, 1));
    }

    #[test]
    fn an_overflow_page_stamped_after_its_cell_was_written_is_refused() {
        assert!(check_stamp(&link(0, 4), 4).is_ok());
        assert!(check_stamp(&link(77, 0), 1).is_ok());
        assert!(check_stamp(&link(0, 5), 4).is_err());
        assert!(check_stamp(&link(0, 5), UNCHECKED).is_ok());
    }
}
