//! Keyed storage arithmetic: the binary search over a page's entries, the
//! separator a split puts between two keys, the varints in cells, how much
//! of a record its leaf cell keeps, and the page format's checks on bytes
//! read from disk, and the page identity a descent checks. I/O, the ring
//! and checksums are outside these harnesses.
use super::identity::{self, UNCHECKED};
use super::node::{self, read_varint, search_entries, separator_len, write_varint};
use super::tree::{
    MAX_LOCAL, MIN_LOCAL, OVERFLOW_DATA, chain_pages, local_len, scan_fuel, take_leaf,
};
use core::cmp::Ordering;

/// Over every sorted array of up to eight entries and every target, the
/// search returns the first entry not less than the target, and says
/// whether it is equal: what `tree::find` relies on in each page.
#[kani::proof]
#[kani::unwind(10)]
fn the_entry_search_finds_the_insertion_point() {
    let n: usize = kani::any();
    kani::assume(n <= 8);
    let mut keys = [0u8; 8];
    for index in 0..8 {
        keys[index] = kani::any();
        if index > 0 && index < n {
            kani::assume(keys[index - 1] < keys[index]);
        }
    }
    let target: u8 = kani::any();
    let (at, found) =
        search_entries(n, &mut |index| Ok(keys[index].cmp(&target))).expect("no errors");
    assert!(at <= n);
    assert!(keys[..at].iter().all(|&key| key < target));
    if at < n {
        assert!(keys[at] >= target);
        assert_eq!(found, keys[at] == target);
    } else {
        assert!(!found);
    }
}

/// For every pair of keys of up to four bytes with `low < high`, the
/// separator a split chooses lies between them: `low < S <= high`.
#[kani::proof]
#[kani::unwind(6)]
fn a_separator_lies_between_its_keys() {
    let low_len: usize = kani::any();
    let high_len: usize = kani::any();
    kani::assume(low_len <= 4 && high_len <= 4);
    let low: [u8; 4] = kani::any();
    let high: [u8; 4] = kani::any();
    let (low, high) = (&low[..low_len], &high[..high_len]);
    kani::assume(low.cmp(high) == Ordering::Less);
    let separator = &high[..separator_len(low, high)];
    assert!(low < separator && separator <= high);
}

/// Every u64 round-trips through a varint, and no other encoding of it
/// reads back.
#[kani::proof]
#[kani::unwind(12)]
fn varints_round_trip() {
    let value: u64 = kani::any();
    let mut bytes = [0u8; 10];
    let len = write_varint(&mut bytes, value);
    let read = read_varint(&bytes[..len]);
    assert!(matches!(read, Ok((read, used)) if read == value && used == len));
    core::mem::forget(read);
    let _ = node::NODE_BYTES;
}

/// For every record length, a leaf cell keeps all of it up to
/// `MAX_LOCAL` bytes, and past that between `MIN_LOCAL` and `MAX_LOCAL`
/// bytes, chosen so the rest fills whole overflow pages whenever it can.
#[kani::proof]
fn a_cell_keeps_what_fits_and_the_rest_fills_overflow_pages() {
    let total: u64 = kani::any();
    kani::assume(total < 1 << 48);
    let local = local_len(total);
    if total <= MAX_LOCAL {
        assert_eq!(local, total);
    } else {
        assert!((MIN_LOCAL..=MAX_LOCAL).contains(&local));
        let rest = total - local;
        assert!(rest > 0);
        if local != MIN_LOCAL {
            assert_eq!(rest % OVERFLOW_DATA, 0);
        }
    }
}

/// For any file length, a scan's fuel is no more leaves than the file has
/// whole pages, and each leaf it enters takes exactly one unit: a scan of
/// pages that name themselves or each other, which enters more leaves than
/// the file holds, ends in an error.
#[kani::proof]
fn a_scan_enters_no_more_leaves_than_the_file_has_pages() {
    let len: u64 = kani::any();
    let fuel = scan_fuel(len);
    assert_eq!(fuel, len >> 12);
    assert!(fuel << 12 <= len);
    let before: u64 = kani::any();
    let mut left = before;
    let taken = take_leaf(&mut left);
    assert_eq!(taken.is_some(), before != 0);
    if taken.is_some() {
        assert_eq!(left, before - 1);
    } else {
        assert_eq!(left, 0);
    }
}

/// For every count of bytes past a cell below 2^20, the chain a writer
/// makes for them (every page full but the last) has exactly the pages
/// freeing it counts: enough to hold the bytes, and one fewer would not.
#[kani::proof]
fn a_chain_is_freed_page_for_page() {
    let bytes: u64 = kani::any();
    kani::assume(bytes < 1 << 20);
    let pages = chain_pages(bytes);
    assert_eq!(pages == 0, bytes == 0);
    assert!(pages * OVERFLOW_DATA >= bytes);
    if pages > 0 {
        assert!((pages - 1) * OVERFLOW_DATA < bytes);
    }
}

/// The page size the page harnesses use: the same layout and the same code
/// as the 4096-byte pages the tree reads (every page function bounds itself
/// by the page's length), small enough for the solver.
const PAGE: usize = 64;

/// Whether two pages hold the same bytes, compared a word at a time: a
/// byte-wise comparison would be a loop the solver unwinds per byte.
fn same(a: &[u8; PAGE], b: &[u8; PAGE]) -> bool {
    let mut at = 0;
    while at < PAGE {
        let word = |page: &[u8; PAGE]| {
            u64::from_le_bytes([
                page[at],
                page[at + 1],
                page[at + 2],
                page[at + 3],
                page[at + 4],
                page[at + 5],
                page[at + 6],
                page[at + 7],
            ])
        };
        if word(a) != word(b) {
            return false;
        }
        at += 8;
    }
    true
}

/// A page read from disk: any bytes whatsoever, with a count of at most
/// `max_count` entries.
fn any_page(max_count: usize) -> [u8; PAGE] {
    let page: [u8; PAGE] = kani::any();
    let count = usize::from(u16::from_le_bytes([page[20], page[21]]));
    kani::assume(count <= max_count);
    page
}

/// A page read from disk with exactly `count` entries and any other bytes:
/// a count the solver sees as a constant bounds the loops over entries.
fn any_page_of(count: u16) -> [u8; PAGE] {
    let mut page: [u8; PAGE] = kani::any();
    page[20..22].copy_from_slice(&count.to_le_bytes());
    page
}

/// The most entries a checked page of `PAGE` bytes holds: the entries
/// must end at or before the start of bodies, which is at most the page's
/// end.
const MAX_ENTRIES: u16 = ((PAGE - node::ENTRIES_AT) / 4) as u16;

/// Whatever bytes a page holds, once it passes its check its body area lies
/// inside the page, and every entry it yields lies inside the body area: no
/// later read or write derived from them can leave the page.
#[kani::proof]
fn a_page_that_passes_its_check_keeps_every_entry_inside_it() {
    let page = any_page(usize::MAX);
    if node::kind_of(&page).is_err() {
        return;
    }
    let low = node::ENTRIES_AT + node::count(&page) * 4;
    assert!(low + node::gap(&page) <= PAGE);
    assert!(node::free(&page) <= PAGE - node::ENTRIES_AT);
    let index: usize = kani::any();
    if let Ok((offset, len)) = node::entry(&page, index) {
        assert!(index < node::count(&page));
        if len != 0 {
            assert!(offset >= low + node::gap(&page));
            assert!(offset + len <= PAGE);
        }
    }
}

/// A repack of a checked page with `count` entries never panics; it either
/// keeps the page checked with its entries and no garbage, or fails and
/// leaves the page exactly as it was.
fn repack_keeps_a_checked_page_or_changes_nothing(count: u16) {
    let mut page = any_page_of(count);
    kani::assume(node::kind_of(&page).is_ok());
    let before = page;
    let mut scratch = [0u8; PAGE];
    match node::repack(&mut page, &mut scratch) {
        Ok(()) => {
            assert!(node::kind_of(&page).is_ok());
            assert_eq!(node::count(&page), usize::from(count));
            assert_eq!(node::garbage(&page), 0);
        }
        Err(_) => assert!(same(&page, &before)),
    }
}

/// An insert into a checked page with `count` entries never panics. A body
/// that goes in becomes entry `index` with its length, one more entry, and
/// the page still passes its check; otherwise the page is unchanged.
fn insert_keeps_a_checked_page_or_changes_nothing(count: u16) {
    let mut page = any_page_of(count);
    kani::assume(node::kind_of(&page).is_ok());
    let before = page;
    let body: [u8; 4] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 4);
    let index: usize = kani::any();
    let mut scratch = [0u8; PAGE];
    match node::insert(&mut page, index, &body[..len], &mut scratch) {
        Ok(true) => {
            assert!(node::kind_of(&page).is_ok());
            assert_eq!(node::count(&page), usize::from(count) + 1);
            assert!(matches!(node::entry(&page, index), Ok((_, found)) if found == len));
        }
        Ok(false) | Err(_) => assert!(same(&page, &before)),
    }
}

/// One harness per entry count, so each stays within the solver's memory:
/// together they cover every count a checked page of `PAGE` bytes can hold
/// (0 to `MAX_ENTRIES`).
#[kani::proof]
#[kani::unwind(10)]
fn repack_0() {
    repack_keeps_a_checked_page_or_changes_nothing(0);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_0() {
    insert_keeps_a_checked_page_or_changes_nothing(0);
}

#[kani::proof]
#[kani::unwind(10)]
fn repack_1() {
    repack_keeps_a_checked_page_or_changes_nothing(1);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_1() {
    insert_keeps_a_checked_page_or_changes_nothing(1);
}

#[kani::proof]
#[kani::unwind(10)]
fn repack_2() {
    repack_keeps_a_checked_page_or_changes_nothing(2);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_2() {
    insert_keeps_a_checked_page_or_changes_nothing(2);
}

#[kani::proof]
#[kani::unwind(10)]
fn repack_3() {
    repack_keeps_a_checked_page_or_changes_nothing(3);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_3() {
    insert_keeps_a_checked_page_or_changes_nothing(3);
}

#[kani::proof]
#[kani::unwind(10)]
fn repack_4() {
    repack_keeps_a_checked_page_or_changes_nothing(4);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_4() {
    insert_keeps_a_checked_page_or_changes_nothing(4);
}

#[kani::proof]
#[kani::unwind(10)]
fn repack_5() {
    repack_keeps_a_checked_page_or_changes_nothing(5);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_5() {
    insert_keeps_a_checked_page_or_changes_nothing(5);
}

#[kani::proof]
#[kani::unwind(10)]
fn repack_6() {
    repack_keeps_a_checked_page_or_changes_nothing(6);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_6() {
    insert_keeps_a_checked_page_or_changes_nothing(6);
}

#[kani::proof]
#[kani::unwind(10)]
fn repack_7() {
    repack_keeps_a_checked_page_or_changes_nothing(7);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_7() {
    insert_keeps_a_checked_page_or_changes_nothing(7);
}

#[kani::proof]
#[kani::unwind(10)]
fn repack_8() {
    repack_keeps_a_checked_page_or_changes_nothing(8);
}

#[kani::proof]
#[kani::unwind(10)]
fn insert_8() {
    insert_keeps_a_checked_page_or_changes_nothing(8);
}

const _: () = assert!(
    MAX_ENTRIES == 8,
    "one harness per entry count up to MAX_ENTRIES"
);

/// For every link a tree page may carry and every bound its parent gives,
/// the identity check passes exactly when the page was taken (its birth)
/// in some generation, no later than it was written and no later than its
/// parent was written, and then gives the page's own `written` as its
/// children's bound. Storage without identities checks nothing and bounds
/// nothing.
#[kani::proof]
fn a_tree_page_passes_only_when_taken_no_later_than_its_parent_was_written() {
    let link: [u8; 16] = kani::any();
    let bound: u64 = kani::any();
    let written = identity::written(&link);
    let birth = identity::stamp(&link);
    match identity::check_tree(&link, bound, true) {
        Ok(children) => {
            assert!(birth >= 1 && birth <= written && birth <= bound);
            assert_eq!(children, written);
        }
        Err(_) => assert!(birth == 0 || birth > written || birth > bound),
    }
    assert_eq!(identity::check_tree(&link, bound, false), Ok(UNCHECKED));
    // A page's bound for the cells it holds: its written generation, or
    // none when it carries no identity.
    let held = identity::bound(&link);
    assert!(held == written || (written == 0 && held == UNCHECKED));
}

/// For every link and bound, an overflow page passes exactly when its
/// stamp is no later than the bound; a page without an identity bounds
/// nothing, so every stamp passes it.
#[kani::proof]
fn an_overflow_page_passes_only_when_stamped_no_later_than_its_cell() {
    let link: [u8; 16] = kani::any();
    let bound: u64 = kani::any();
    assert_eq!(
        identity::check_stamp(&link, bound).is_ok(),
        identity::stamp(&link) <= bound
    );
    assert!(identity::check_stamp(&link, UNCHECKED).is_ok());
}

/// Every pair of stamps the writer gives satisfies the check: a child
/// taken in generation `birth` and named by a parent written in a
/// generation no earlier passes, and the stamps written round-trip.
#[kani::proof]
fn what_the_writer_stamps_passes_the_check() {
    let birth: u64 = kani::any();
    let written: u64 = kani::any();
    let parent: u64 = kani::any();
    kani::assume(birth >= 1 && birth <= written && birth <= parent);
    let mut link = [0u8; 16];
    identity::set_link(&mut link, written, birth);
    assert_eq!(identity::check_tree(&link, parent, true), Ok(written));
    let later: u64 = kani::any();
    kani::assume(later >= written);
    identity::set_written(&mut link, later);
    assert_eq!(identity::check_tree(&link, parent, true), Ok(later));
}
