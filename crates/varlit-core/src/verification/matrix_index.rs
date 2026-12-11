//! The overflow index's walks over leaf pages read from the file: what
//! bounds them and what a leaf entry must satisfy before it is believed.
//! I/O, checksums and the pages' other fields are outside these harnesses.
use super::{PAGE, entry_fits, take_leaf, walk_fuel};

/// For any file length, a walk's fuel is no more leaves than the file has
/// whole pages, and each leaf it loads takes exactly one unit: a walk that
/// loads more leaves than the file holds, as a chain with a loop in it
/// does, ends in an error.
#[kani::proof]
fn a_walk_loads_no_more_leaves_than_the_file_holds() {
    let available: u64 = kani::any();
    let fuel = walk_fuel(available);
    assert_eq!(PAGE, 1 << 12);
    assert_eq!(fuel, available >> 12);
    assert!(fuel << 12 <= available);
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

/// For any leaf entry and any file length, an entry that is believed has
/// its staged bytes and its target range inside the file: the sums a walk
/// then computes from it do not wrap, and putting the entry in place writes
/// nothing past the end of the file.
#[kani::proof]
fn a_believed_leaf_entry_lies_inside_the_file() {
    let (key, at, available): (u64, u64, u64) = kani::any();
    let len = u64::from(kani::any::<u32>());
    if entry_fits(key, at, len, available) {
        assert!(at <= available && len <= available - at);
        assert!(key <= available && len <= available - key);
        assert!(key <= u64::MAX - len);
    } else {
        assert!(at > available || len > available - at || key > available || len > available - key);
    }
}
