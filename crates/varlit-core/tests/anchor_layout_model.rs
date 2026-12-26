//! Anchor offset arithmetic against a model in 128-bit integers.
//!
//! Every read and append in an anchored file translates offsets through
//! [`AnchorLayout`]. The unit tests check one small layout byte by byte. This
//! checks the smallest layout the constructor accepts, the spacings a policy
//! can name, and offsets up to the end of `u64`, where a translation must
//! report that it does not fit rather than wrap or panic.

use varlit_core::{AnchorLayout, AnchorPolicy};

/// `(start, block, hole)`.
type Shape = (u64, u64, u64);

fn shapes() -> Vec<Shape> {
    let mut shapes = vec![(0, 128, 64), (0, 129, 64), (100, 1000, 64)];
    let policies = [(10, true), (13, true), (22, false), (40, false)];
    for (block, hole) in policies
        .into_iter()
        .map(|(shift, small)| AnchorPolicy::every(shift, small))
        .chain([AnchorPolicy::DEFAULT])
        .map(|policy| policy.validate().unwrap().spacing().unwrap())
    {
        for start in [0, 1, 4096, u64::from(u32::MAX), u64::MAX - block] {
            shapes.push((start, block, hole));
        }
    }
    shapes
}

/// Offsets around the first anchors, around some far ones, around powers of
/// two and at the end of `u64`.
fn offsets((start, block, hole): Shape) -> Vec<u64> {
    let mut centres = vec![0, u128::from(start), u128::from(u64::MAX)];
    centres.extend((0..64).map(|shift| 1u128 << shift));
    let last = u128::from(u64::MAX - start) / u128::from(block);
    for k in [1, 2, 3, 17, 1000, last / 2, last - 1, last, last + 1] {
        // Where anchor `k` is, on disk and in the log.
        let physical = u128::from(start) + k * u128::from(block);
        centres.push(physical);
        centres.push(physical - k.saturating_sub(1) * u128::from(hole));
    }
    let hole = i128::from(hole);
    let mut offsets: Vec<u64> = centres
        .into_iter()
        .flat_map(|centre| {
            [-hole - 1, -hole, -2, -1, 0, 1, 2, hole - 1, hole, hole + 1]
                .map(|delta| i128::try_from(centre).unwrap() + delta)
        })
        .filter_map(|offset| u64::try_from(offset).ok())
        .collect();
    offsets.sort_unstable();
    offsets.dedup();
    offsets
}

/// How many anchors precede the log byte at `logical`: segment 0 holds
/// `block` bytes and every later one `block - hole`.
fn anchors_up_to((start, block, hole): Shape, logical: u64) -> u128 {
    let first = u128::from(start) + u128::from(block);
    match u128::from(logical).checked_sub(first) {
        Some(past) => past / u128::from(block - hole) + 1,
        None => 0,
    }
}

#[test]
fn translations_match_the_model_or_say_the_offset_does_not_fit() {
    let mut checked = 0;
    for shape in shapes() {
        let (start, block, hole) = shape;
        let layout = AnchorLayout::new(start, block, hole).unwrap();
        for at in offsets(shape) {
            let context = format!("{shape:?} at {at}");
            let anchors = anchors_up_to(shape, at);
            let physical = u128::from(at) + anchors * u128::from(hole);
            assert_eq!(
                layout.physical(at),
                u64::try_from(physical).ok(),
                "{context}: physical"
            );
            if let Ok(physical) = u64::try_from(physical)
                && let Some(end) = physical.checked_add(1)
            {
                assert_eq!(layout.logical_len(end), at + 1, "{context}: logical_len");
                assert_eq!(
                    layout.physical_end(at + 1),
                    Some(end),
                    "{context}: physical_end"
                );
            }
            // An anchor at `at` itself is not before it.
            let before = at.checked_sub(1).map_or(0, |at| anchors_up_to(shape, at));
            assert_eq!(
                u128::from(layout.anchors_before(at)),
                before,
                "{context}: anchors_before"
            );
            checked += 1;
        }
    }
    assert!(checked > 5_000, "only {checked} offsets");
}

/// `logical_len` is given the length of whatever file is there.
#[test]
fn every_physical_length_has_a_logical_length_that_maps_back_within_it() {
    for shape in shapes() {
        let (start, block, hole) = shape;
        let layout = AnchorLayout::new(start, block, hole).unwrap();
        for len in offsets(shape) {
            let logical = layout.logical_len(len);
            assert!(logical <= len, "{shape:?} at {len}");
            let end = layout.physical_end(logical).unwrap();
            // Only an anchor the log has not passed is left out.
            assert!(
                end <= len && len - end <= hole,
                "{shape:?} at {len}: the log ends at {end}"
            );
        }
    }
}

#[test]
fn anchor_positions_match_the_model_or_say_they_do_not_fit() {
    for shape in shapes() {
        let (start, block, hole) = shape;
        let layout = AnchorLayout::new(start, block, hole).unwrap();
        let last = (u64::MAX - start) / block;
        for k in [1, 2, 3, 17, last.max(1), last + 1, last + 2, u64::MAX] {
            let physical = u128::from(start) + u128::from(k) * u128::from(block);
            let logical = physical - u128::from(k - 1) * u128::from(hole);
            assert_eq!(
                layout.anchor_physical(k),
                u64::try_from(physical).ok(),
                "{shape:?} anchor {k}"
            );
            assert_eq!(
                layout.anchor_logical(k),
                u64::try_from(logical).ok(),
                "{shape:?} anchor {k}"
            );
        }
    }
}
