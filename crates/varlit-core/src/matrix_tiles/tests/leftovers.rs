//! Frames a writer left without publishing them must never be adopted
//! together with frames of a later writer (issue #111). The frames of one
//! publication carry nothing that ties them to each other, so a writer's
//! open clears the free ring space of every such frame, durably, before
//! the writer stages anything.

use super::*;
use crate::matrix_tiles::wal::{self, FRAME_MAGIC, FRAME_WRAP, Ring};

/// Where the publications of these tests stage their ranges: `place` is
/// three pages after the one before, room for a range of two pages and a
/// little.
fn wide_at(pages: u64, place: u64) -> u64 {
    pages + (STAGED_PAGE + 3 * place) * PAGE_BYTES
}

/// The pages a [`wide_file`] holds: room for six places.
const WIDE_PAGES: u64 = 24;

fn wide_file(ring_len: u64) -> PageFile {
    page_file_of(ring_len, WIDE_PAGES)
}

/// A range of `len` bytes of `value` that ends in its own CRC32, as a
/// matrix cell and a keyed page do.
fn checked(value: u8, len: usize) -> Vec<u8> {
    let mut bytes = vec![value; len];
    let crc = crc32fast::hash(&bytes[..len - 4]);
    bytes[len - 4..].copy_from_slice(&crc.to_le_bytes());
    bytes
}

/// Stages one range of `len` bytes for each of `values` through the ring:
/// ranges that end in their own CRC32 when `sealed`.
fn stage_ranges(
    engine: &mut RingStore,
    store: &MemStore,
    pages: u64,
    len: usize,
    values: &[u8],
    sealed: bool,
) {
    for (place, value) in values.iter().enumerate() {
        let bytes = if sealed {
            checked(*value, len)
        } else {
            vec![*value; len]
        };
        engine
            .stage(&mut store.clone(), wide_at(pages, place as u64), &bytes)
            .unwrap();
    }
}

/// The pending writes that begin a ring frame, in the order written:
/// `(index among the pending writes, offset, length)`.
fn pending_frames(store: &MemStore) -> Vec<(usize, u64, usize)> {
    store
        .0
        .borrow()
        .since_sync
        .iter()
        .enumerate()
        .filter(|(_, (_, bytes))| bytes.starts_with(FRAME_MAGIC))
        .map(|(index, (at, bytes))| (index, *at, bytes.len()))
        .collect()
}

/// What the writer that opens `store` shows: its generation and the first
/// byte of each of `places` staged ranges. A reader must show the same or
/// the generation before (it reads no further than the ring header says).
fn shown(f: &PageFile, store: &MemStore, places: usize) -> (u64, Vec<u8>) {
    let read = |engine: &RingStore, store: &MemStore| -> Vec<u8> {
        (0..places as u64)
            .map(|place| {
                let mut byte = [0u8; 1];
                engine
                    .read(store, wide_at(f.pages, place), &mut byte)
                    .unwrap();
                byte[0]
            })
            .collect()
    };
    let opened = store.crashed_keeping(&|_| true);
    let engine = f.reopened(&opened);
    let seen = (engine.published(), read(&engine, &opened));
    // The open after it shows the same, and has nothing left to clear.
    let again = f.reopened(&opened);
    assert_eq!((again.published(), read(&again, &opened)), seen);
    assert_eq!(again.stats.barriers, 0, "the second open paid a barrier");
    seen
}

/// Every byte of the frame areas of the ring of `store`.
fn frame_bytes(store: &MemStore, ring: (u64, u64)) -> Vec<u8> {
    let ring = Ring::within(ring.0, ring.1, store).unwrap();
    let mut bytes = vec![0u8; ring.area() as usize];
    for (index, area) in bytes.chunks_mut(ring.seg_area() as usize).enumerate() {
        store
            .read_at(ring.at(index as u64 * ring.seg_area()), area)
            .unwrap();
    }
    bytes
}

/// The bytes of the free ring space of `store`, as its header has it:
/// every frame byte but those from the tail up to the head.
fn free_bytes(store: &MemStore, ring: (u64, u64)) -> Vec<u8> {
    let bytes = frame_bytes(store, ring);
    let ring = Ring::within(ring.0, ring.1, store).unwrap();
    let header = ring.read_header(store).unwrap();
    let (tail, head) = (header.tail as usize, header.head as usize);
    if tail == head {
        bytes
    } else if tail < head {
        [&bytes[head..], &bytes[..tail]].concat()
    } else {
        bytes[head..tail].to_vec()
    }
}

/// Whether the ring of `store` holds a frame header of a generation after
/// `published` anywhere in its frame areas.
fn holds_frames_after(store: &MemStore, ring: (u64, u64), published: u64) -> bool {
    let bytes = frame_bytes(store, ring);
    bytes.windows(16).any(|window| {
        window.starts_with(FRAME_MAGIC)
            && u64::from_le_bytes(window[8..16].try_into().unwrap()) > published
    })
}

/// Issue #111. Writer 1's publication of generation G is two frames. The
/// crash loses the first and keeps the commit frame: the recovery finds no
/// whole publication, and nothing is rejected. Writer 2 starts generation G
/// again, writes a first frame of the same length at the same ring offset,
/// and stops before its later frames. The next recovery would read writer
/// 2's first frame followed by writer 1's commit frame: it must not adopt
/// them, no writer published what they hold together. Writer 2's open
/// clears writer 1's frame before writer 2 writes.
#[test]
fn a_commit_frame_is_not_adopted_after_another_writers_first_frame() {
    for sealed in [false, true] {
        let mut f = wide_file(wal::MIN_RING);
        // Both writers open the file as it is: the headers of their frames
        // say the same.
        f.engine = f.reopened(&f.store);
        let published = f.engine.published();
        let old = (published, vec![0u8; 6]);
        // Six ranges of 3000 bytes: five fill the first frame of the
        // smallest ring, the sixth is the commit frame.
        stage_ranges(&mut f.engine, &f.store, f.pages, 3000, &[0xE1; 6], sealed);
        f.publish_into_a_crash();
        let frames = pending_frames(&f.store);
        assert_eq!(
            frames.len(),
            2,
            "{frames:?}: a first frame and a commit frame"
        );
        let (first, first_at, first_len) = frames[0];
        let lost = f.store.0.borrow().since_sync[first].1.clone();
        // The crash keeps the commit frame and loses the first frame.
        let crashed = f.store.crashed_keeping(&|index| index != first);
        assert_eq!(reader_sees(&f, &crashed).0, published);
        let mut second = f.reopened(&crashed);
        assert_eq!(second.published(), published);
        assert_eq!(second.stats.barriers, 1, "writer 1's frame is cleared");
        assert_eq!(crashed.writes_since_sync(), 0, "durably");
        assert!(!holds_frames_after(&crashed, f.ring(), published));
        // Writer 2: the same generation again, a first frame of the same
        // length at the same place, and nothing after it.
        stage_ranges(&mut second, &crashed, f.pages, 3000, &[0xB2; 6], sealed);
        let frames = pending_frames(&crashed);
        assert_eq!(
            frames.len(),
            1,
            "{frames:?}: only its first frame is written"
        );
        assert_eq!((frames[0].1, frames[0].2), (first_at, first_len));
        // What the two first frames hold differs. When their ranges end in
        // their own CRC32s, the CRC32s of the frames are the same all the
        // same: nothing in a frame tells the two writers apart.
        let ours = crashed.0.borrow().since_sync[frames[0].0].1.clone();
        assert_ne!(lost, ours);
        assert_eq!(lost[lost.len() - 4..] == ours[ours.len() - 4..], sealed);
        drop(second);
        let again = crashed.crashed_keeping(&|_| true);
        assert_eq!(reader_sees(&f, &again).0, published);
        assert_eq!(
            shown(&f, &again, 6),
            old,
            "frames of two writers were adopted as one publication"
        );
        // The writer after publishes its own generation G over them.
        let mut third = f.reopened(&again);
        assert_eq!(third.stats.barriers, 1, "writer 2's frame is cleared");
        stage_ranges(&mut third, &again, f.pages, 3000, &[0xC3; 6], sealed);
        third.publish(&mut again.clone()).unwrap();
        drop(third);
        assert_eq!(shown(&f, &again, 6), (published + 1, vec![0xC3; 6]));
    }
}

/// The same with three frames, the middle one from another writer: writer
/// 1's crash loses its middle frame, and writer 2 leaves either its own
/// middle frame alone there (its first frame lost) or its first two
/// frames. Neither is a publication.
#[test]
fn a_middle_frame_of_another_writer_is_not_adopted() {
    for sealed in [false, true] {
        for keep_first_of_second in [false, true] {
            let mut f = wide_file(wal::MIN_RING);
            f.engine = f.reopened(&f.store);
            let published = f.engine.published();
            // Three ranges of 8200 bytes: one to a frame of the smallest
            // ring.
            stage_ranges(&mut f.engine, &f.store, f.pages, 8200, &[0xE1; 3], sealed);
            f.publish_into_a_crash();
            let frames = pending_frames(&f.store);
            assert_eq!(frames.len(), 3, "{frames:?}");
            let (middle, middle_at, middle_len) = frames[1];
            let crashed = f.store.crashed_keeping(&|index| index != middle);
            let mut second = f.reopened(&crashed);
            assert_eq!(second.published(), published);
            assert_eq!(second.stats.barriers, 1, "writer 1's frames are cleared");
            stage_ranges(&mut second, &crashed, f.pages, 8200, &[0xB2; 3], sealed);
            let frames = pending_frames(&crashed);
            assert_eq!(
                frames.len(),
                2,
                "{frames:?}: its third frame is not written"
            );
            assert_eq!((frames[1].1, frames[1].2), (middle_at, middle_len));
            let first = frames[0].0;
            drop(second);
            let again = crashed.crashed_keeping(&|index| keep_first_of_second || index != first);
            assert_eq!(
                shown(&f, &again, 3),
                (published, vec![0; 3]),
                "frames of two writers were adopted as one publication \
                 (writer 2's first frame kept: {keep_first_of_second})"
            );
        }
    }
}

/// A file whose ring was moved along by `rounds` publications, in a ring
/// that may take `segments` segments.
fn moved_along(segments: usize, rounds: usize) -> PageFile {
    let mut f = wide_file(wal::MIN_RING);
    f.engine.set_max_segments(segments);
    for round in 0..rounds {
        let store = f.store.clone();
        stage_ranges(
            &mut f.engine,
            &store,
            f.pages,
            3000,
            &[round as u8 + 1; 6],
            false,
        );
        f.engine.publish(&mut store.clone()).unwrap();
    }
    f
}

/// The crashes these tests try of the writes pending in `store`: every
/// subset of the writes into the ring's frame areas, each with all and
/// with none of the other pending writes (headers, ranges a lazy
/// checkpoint put in place). `[i]` says whether write `i` is kept.
fn crash_subsets(store: &MemStore, ring: (u64, u64)) -> Vec<Vec<bool>> {
    let ring = Ring::within(ring.0, ring.1, store).unwrap();
    let in_frames: Vec<bool> = store
        .0
        .borrow()
        .since_sync
        .iter()
        .map(|(at, _)| {
            (0..ring.count as u64).any(|index| {
                let start = ring.at(index * ring.seg_area());
                (start..start + ring.seg_area()).contains(at)
            })
        })
        .collect();
    let frames = in_frames.iter().filter(|&&frame| frame).count();
    assert!((1..=7).contains(&frames), "{frames} frame writes pending");
    let mut subsets = Vec::new();
    for mask in 0u32..1 << frames {
        for others in [false, true] {
            let mut nth = 0;
            subsets.push(
                in_frames
                    .iter()
                    .map(|&frame| {
                        if frame {
                            nth += 1;
                            mask >> (nth - 1) & 1 == 1
                        } else {
                            others
                        }
                    })
                    .collect(),
            );
        }
    }
    subsets
}

/// Two writers crash in turn inside a publication of the same generation,
/// each at its barrier, and each crash keeps any subset of the writes
/// pending then. Whatever the two subsets, the recovery after shows the
/// state before, or the whole publication of one writer, never ranges of
/// both: wherever the frames lie in the ring, and also when the ranges end
/// in their own CRC32s, so that the frames of the two writers have the same
/// CRC32s.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn any_frames_two_crashed_writers_leave_are_one_publication_or_none() {
    let mut outcomes = [0usize; 3];
    // Publications of writer 1 with a wrap marker among their frames.
    let mut markers = 0usize;
    // Opens of writer 2 that found frames to clear, and that found none.
    let mut cleared = [0usize; 2];
    for (segments, rounds) in [(1usize, 0usize), (1, 3), (1, 6), (4, 5), (4, 9)] {
        for (len, places, sealed) in [
            (3000usize, 6usize, false),
            (8200, 3, false),
            (3000, 6, true),
            (8200, 3, true),
        ] {
            let mut f = moved_along(segments, rounds);
            // The state before holds ranges of this length and kind.
            let store = f.store.clone();
            stage_ranges(
                &mut f.engine,
                &store,
                f.pages,
                len,
                &[0xA0; 6][..places],
                sealed,
            );
            f.engine.publish(&mut store.clone()).unwrap();
            let published = f.engine.published();
            let old = (published, vec![0xA0; places]);
            stage_ranges(
                &mut f.engine,
                &store,
                f.pages,
                len,
                &[0xE1; 6][..places],
                sealed,
            );
            f.publish_into_a_crash();
            markers += f
                .store
                .0
                .borrow()
                .since_sync
                .iter()
                .filter(|(_, bytes)| bytes.starts_with(FRAME_MAGIC) && bytes[4] == FRAME_WRAP as u8)
                .count();
            for kept in crash_subsets(&f.store, f.ring()) {
                let crashed = f.store.crashed_keeping(&|i| kept[i]);
                let stale = holds_frames_after(&crashed, f.ring(), published);
                let mut second = f.reopened(&crashed);
                if second.published() == published + 1 {
                    let whole = frame_bytes(&f.store.crashed_keeping(&|_| true), f.ring());
                    assert!(frame_bytes(&crashed, f.ring()) == whole, "{kept:?}");
                    assert_eq!(second.stats.barriers, 0, "an adopted publication");
                    drop(second);
                    assert_eq!(
                        shown(&f, &crashed, places),
                        (published + 1, vec![0xE1; places])
                    );
                    outcomes[1] += 1;
                    continue;
                }
                assert_eq!(second.published(), published);
                // One barrier exactly when writer 1 left a frame.
                assert_eq!(second.stats.barriers, u64::from(stale), "{kept:?}");
                cleared[usize::from(stale)] += 1;
                assert!(!holds_frames_after(&crashed, f.ring(), published));
                if stale {
                    assert!(free_bytes(&crashed, f.ring()).iter().all(|byte| *byte == 0));
                    assert_eq!(crashed.writes_since_sync(), 0);
                }
                stage_ranges(
                    &mut second,
                    &crashed,
                    f.pages,
                    len,
                    &[0xB2; 6][..places],
                    sealed,
                );
                crashed.fail_sync_in(1);
                assert!(second.publish(&mut crashed.clone()).is_err());
                drop(second);
                // What the ring holds when every pending write arrived. A
                // header that did not arrive is not missed: the frames are
                // what a recovery believes.
                let whole = frame_bytes(&crashed.crashed_keeping(&|_| true), f.ring());
                for mask in crash_subsets(&crashed, f.ring()) {
                    let cut = crashed.crashed_keeping(&|i| mask[i]);
                    let all = frame_bytes(&cut, f.ring()) == whole;
                    let seen = shown(&f, &cut, places);
                    let which = if seen == old {
                        0
                    } else if seen == (published + 1, vec![0xB2; places]) {
                        2
                    } else {
                        usize::MAX
                    };
                    assert!(
                        which == 0 || which == 2,
                        "segments {segments} rounds {rounds} ranges of {len} (sealed: \
                         {sealed}): after writer 1 kept {kept:?} and writer 2 kept \
                         {mask:?}, the recovery shows {seen:?}"
                    );
                    assert_eq!(which == 2, all, "writer 2 kept {mask:?}");
                    outcomes[which] += 1;
                }
            }
        }
    }
    assert!(outcomes.iter().all(|&count| count > 0), "{outcomes:?}");
    assert!(cleared.iter().all(|&count| count > 0), "{cleared:?}");
    assert!(markers >= 2, "{markers} wrap markers");
}

/// What a writer's open costs. A file closed with everything published
/// pays no barrier and has nothing written to it, also when its ring has
/// wrapped and its free space is full of the frames of old generations. A
/// file whose last writer left frames it never published (it crashed, or
/// was dropped with changes staged) pays one barrier, once.
#[test]
fn only_an_open_that_finds_unpublished_frames_pays_a_barrier() {
    for (segments, rounds) in [(1usize, 0usize), (1, 3), (1, 9), (4, 9)] {
        let mut f = moved_along(segments, rounds);
        let published = f.engine.published();
        // Clean: every write since the last barrier arrived, or none did.
        for kept in [true, false] {
            let clean = f.store.crashed_keeping(&|_| kept);
            let before = clean.0.borrow().bytes.clone();
            let engine = f.reopened(&clean);
            assert_eq!(
                (engine.published(), engine.stats.barriers),
                (published, 0),
                "rounds {rounds}: a clean open"
            );
            assert_eq!(clean.0.borrow().syncs, 0);
            // The header alone may be written again, when it did not arrive.
            let ring = engine.ring;
            for (at, (now, then)) in clean.0.borrow().bytes.iter().zip(&before).enumerate() {
                assert!(
                    now == then || (ring.base..ring.base + 256).contains(&(at as u64)),
                    "rounds {rounds}: a clean open wrote byte {at}"
                );
            }
            if rounds >= 9 && segments == 1 {
                assert!(
                    free_bytes(&clean, f.ring()).iter().any(|byte| *byte != 0),
                    "the ring never wrapped: no old frames in its free space"
                );
            }
        }
        // A writer that staged frames and was dropped: every write arrived.
        let store = f.store.clone();
        // Six ranges: its first frame is written when the sixth does not
        // fit it (the open frame is held in memory until then).
        stage_ranges(&mut f.engine, &store, f.pages, 3000, &[0xE1; 6], false);
        let dropped = f.store.crashed_keeping(&|_| true);
        assert!(holds_frames_after(&dropped, f.ring(), published));
        let engine = f.reopened(&dropped);
        assert_eq!(
            (engine.published(), engine.stats.barriers),
            (published, 1),
            "rounds {rounds}: frames never published"
        );
        assert_eq!(dropped.0.borrow().syncs, 1);
        assert_eq!(dropped.writes_since_sync(), 0);
        assert!(free_bytes(&dropped, f.ring()).iter().all(|byte| *byte == 0));
        drop(engine);
        let engine = f.reopened(&dropped);
        assert_eq!(
            (engine.published(), engine.stats.barriers),
            (published, 0),
            "rounds {rounds}: the open after"
        );
        assert_eq!(dropped.0.borrow().syncs, 1);
        // What was published is still read.
        let expected = if rounds == 0 { 0 } else { rounds as u8 };
        assert_eq!(shown(&f, &dropped, 6), (published, vec![expected; 6]));
    }
}

/// Writer 2 crashes inside its own publication, over the place where
/// writer 1 left frames, and the crash keeps a number of its writes and
/// part of the next: a frame cut short after its magic, its header, one of
/// its entries. Over frames of writer 1 that were only made unreadable, a
/// frame of the same shape cut short would bring writer 1's frame back
/// (the ranges end in their own CRC32s, so the two frames have the same
/// CRC32). Writer 2's open wrote zeros over all of them: a frame cut short
/// is torn, and the recovery shows the state before or all of writer 2's
/// publication.
#[test]
fn a_frame_cut_short_over_a_cleared_frame_is_torn() {
    let mut outcomes = [0usize; 2];
    for (len, places) in [(3000usize, 6usize), (8200, 3)] {
        let mut f = wide_file(wal::MIN_RING);
        f.engine = f.reopened(&f.store);
        let published = f.engine.published();
        let store = f.store.clone();
        stage_ranges(
            &mut f.engine,
            &store,
            f.pages,
            len,
            &[0xE1; 6][..places],
            true,
        );
        f.publish_into_a_crash();
        let frames = pending_frames(&f.store);
        // Writer 1's crash loses each one of its frames in turn.
        for (lost, _, _) in frames.iter().copied() {
            let crashed = f.store.crashed_keeping(&|index| index != lost);
            let mut second = f.reopened(&crashed);
            assert_eq!(second.published(), published);
            assert_eq!(second.stats.barriers, 1);
            stage_ranges(
                &mut second,
                &crashed,
                f.pages,
                len,
                &[0xB2; 6][..places],
                true,
            );
            crashed.fail_sync_in(1);
            assert!(second.publish(&mut crashed.clone()).is_err());
            drop(second);
            let pending = crashed.writes_since_sync();
            let entry = 32 + 12 + len;
            for keep in 0..=pending {
                for torn in [
                    0usize,
                    1,
                    3,
                    4,
                    8,
                    16,
                    20,
                    32,
                    44,
                    entry,
                    entry + 12,
                    1 << 20,
                ] {
                    let cut = crashed.crashed(keep, torn);
                    let seen = shown(&f, &cut, places);
                    let whole = seen == (published + 1, vec![0xB2; places]);
                    assert!(
                        whole || seen == (published, vec![0; places]),
                        "ranges of {len}: writer 1 lost write {lost}, writer 2 kept {keep} \
                         writes and {torn} bytes: the recovery shows {seen:?}"
                    );
                    outcomes[usize::from(whole)] += 1;
                }
            }
        }
    }
    assert!(outcomes.iter().all(|&count| count > 0), "{outcomes:?}");
}

/// The same after a rejected publication: its frames are whole when the
/// recovery finds them, and a writer that then publishes frames of the same
/// shape and crashes with one cut short must not bring one of them back.
#[test]
fn a_frame_cut_short_over_a_rejected_frame_is_torn() {
    let mut f = page_file(wal::MIN_RING);
    let published = f.engine.published();
    let crashed = rejected_publication(&mut f, 0xEE).unwrap();
    let mut second = f.reopened(&crashed);
    assert_eq!(second.published(), published);
    assert_eq!(second.stats.barriers, 1, "one barrier for all of it");
    assert!(free_bytes(&crashed, f.ring()).iter().all(|byte| *byte == 0));
    // The same publication again, other values in the staged ranges.
    assert!(
        second
            .write_unreferenced(&mut crashed.clone(), f.checked_at(), &[0xEE; 4080])
            .unwrap()
    );
    stage_wide(&mut second, &crashed, &f, 0x77);
    crashed.fail_sync_in(1);
    assert!(second.publish(&mut crashed.clone()).is_err());
    drop(second);
    let pending = crashed.writes_since_sync();
    let mut outcomes = [0usize; 2];
    for keep in 0..=pending {
        for torn in [0usize, 1, 3, 4, 8, 16, 20, 32, 44, 3044, 1 << 20] {
            let cut = crashed.crashed(keep, torn);
            let seen = (0..6u64)
                .map(|place| {
                    let engine = f.reopened(&cut.crashed_keeping(&|_| true));
                    let mut byte = [0u8; 1];
                    engine.read(&cut, f.staged_at(place), &mut byte).unwrap();
                    (engine.published(), byte[0])
                })
                .collect::<Vec<_>>();
            let whole = seen == vec![(published + 1, 0x77); 6];
            assert!(
                whole || seen == vec![(published, 0); 6],
                "{keep} writes and {torn} bytes kept: the recovery shows {seen:?}"
            );
            outcomes[usize::from(whole)] += 1;
        }
    }
    assert!(outcomes.iter().all(|&count| count > 0), "{outcomes:?}");
}

/// The open that clears writer 1's frames crashes at its barrier, and the
/// crash keeps any subset of what it wrote, each write whole or cut short.
/// Whatever is kept, no open adopts anything, the next writer's open clears
/// what is left before it writes, and what that writer then leaves of its
/// own publication is all of it or nothing.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_crash_while_frames_are_cleared_leaves_nothing_to_adopt() {
    let mut f = wide_file(wal::MIN_RING);
    f.engine = f.reopened(&f.store);
    let published = f.engine.published();
    let old = (published, vec![0u8; 3]);
    let store = f.store.clone();
    stage_ranges(&mut f.engine, &store, f.pages, 8200, &[0xE1; 3], true);
    f.publish_into_a_crash();
    let frames = pending_frames(&f.store);
    assert_eq!(frames.len(), 3);
    // Writer 1's crash loses its first frame: two frames are left.
    let first = frames[0].0;
    let crashed = f.store.crashed_keeping(&|index| index != first);
    crashed.fail_sync_in(1);
    assert!(RingStore::open(&mut crashed.clone(), f.ring(), 0).is_err());
    let pending = crashed.writes_since_sync();
    assert!((1..=6).contains(&pending), "{pending} writes pending");
    let mut outcomes = [0usize; 2];
    let mut check = |cut: MemStore, what: &str| {
        assert_eq!(reader_sees(&f, &cut).0, published, "{what}");
        let stale = holds_frames_after(&cut, f.ring(), published);
        let mut second = f.reopened(&cut);
        assert_eq!(second.published(), published, "{what}");
        assert_eq!(second.stats.barriers, u64::from(stale), "{what}");
        assert!(
            !holds_frames_after(&cut, f.ring(), published),
            "{what}: a frame of writer 1 is left"
        );
        stage_ranges(&mut second, &cut, f.pages, 8200, &[0xB2; 3], true);
        cut.fail_sync_in(1);
        assert!(second.publish(&mut cut.clone()).is_err());
        drop(second);
        for mask in crash_subsets(&cut, f.ring()) {
            let seen = shown(&f, &cut.crashed_keeping(&|i| mask[i]), 3);
            let whole = seen == (published + 1, vec![0xB2; 3]);
            assert!(
                whole || seen == old,
                "{what}, then writer 2 kept {mask:?}: the recovery shows {seen:?}"
            );
            outcomes[usize::from(whole)] += 1;
        }
    };
    for mask in 0u32..1 << pending {
        let cut = crashed.crashed_keeping(&|i| mask >> i & 1 == 1);
        check(cut, &format!("subset {mask:b}"));
    }
    for keep in 0..pending {
        for torn in [1usize, 4, 16, 32, 100, 8244] {
            check(
                crashed.crashed(keep, torn),
                &format!("{keep} writes and {torn} bytes"),
            );
        }
    }
    assert!(outcomes.iter().all(|&count| count > 0), "{outcomes:?}");
}

/// A store whose reads of one range fail a number of times.
struct Flaky {
    inner: MemStore,
    /// Reads that touch `[from, to)` fail while `left` is above zero.
    from: u64,
    to: u64,
    left: std::cell::Cell<usize>,
}

impl TileSource for Flaky {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> crate::Result<()> {
        if offset < self.to && self.from < offset + buf.len() as u64 && self.left.get() > 0 {
            self.left.set(self.left.get() - 1);
            return Err(Error::Io(std::io::Error::other("injected read error")));
        }
        self.inner.read_at(offset, buf)
    }
    fn len(&self) -> crate::Result<u64> {
        TileSource::len(&self.inner)
    }
}

impl crate::matrix_tiles::TileStore for Flaky {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> crate::Result<()> {
        self.inner.write_at(offset, bytes)
    }
    fn append_zeroed(
        &mut self,
        kind: crate::matrix_tiles::RecordKind,
        prefix: &[u8],
        len: u64,
    ) -> crate::Result<u64> {
        self.inner.append_zeroed(kind, prefix, len)
    }
    fn append_hole(
        &mut self,
        kind: crate::matrix_tiles::RecordKind,
        len: u64,
    ) -> crate::Result<(u64, u64)> {
        self.inner.append_hole(kind, len)
    }
    fn record_limit(&self) -> u64 {
        self.inner.record_limit()
    }
    fn sync(&mut self) -> crate::Result<()> {
        self.inner.sync()
    }
}

/// A scan ends at a read that fails as at the end of the frames. A read of
/// a published frame that fails once must not make a writer's open take
/// that publication for frames nobody published and write zeros over it:
/// the open fails, nothing is written over, and the next open shows the
/// publication.
#[test]
fn a_read_that_fails_once_does_not_clear_published_frames() {
    let mut f = wide_file(wal::MIN_RING);
    let store = f.store.clone();
    stage_ranges(&mut f.engine, &store, f.pages, 3000, &[0xA0; 6], false);
    f.engine.publish(&mut store.clone()).unwrap();
    stage_ranges(&mut f.engine, &store, f.pages, 3000, &[0xE1; 6], false);
    // Where the frames of the second of these publications start.
    let ring = f.engine.ring;
    let head = ring.read_header(&f.store).unwrap().head;
    f.engine.publish(&mut store.clone()).unwrap();
    let published = f.engine.published();
    let frames = frame_bytes(&f.store, f.ring());
    for failures in [1usize, 2, usize::MAX] {
        let mut flaky = Flaky {
            inner: f.store.crashed_keeping(&|_| true),
            from: ring.at(head),
            to: ring.at(head) + 32,
            left: std::cell::Cell::new(failures),
        };
        let syncs = flaky.inner.0.borrow().syncs;
        let opened = RingStore::open(&mut flaky, f.ring(), 0);
        assert!(opened.is_err(), "{failures} failed reads: the open went on");
        assert!(
            frame_bytes(&flaky.inner, f.ring()) == frames,
            "{failures} failed reads: frames were written over"
        );
        assert_eq!(flaky.inner.0.borrow().syncs, syncs);
        // Once the reads succeed, the publication is there.
        flaky.left.set(0);
        let engine = RingStore::open(&mut flaky, f.ring(), 0).unwrap();
        assert_eq!((engine.published(), engine.stats.barriers), (published, 0));
        drop(engine);
        assert_eq!(shown(&f, &flaky.inner, 6), (published, vec![0xE1; 6]));
    }
}
