//! Frames of one generation left by two writers must never be adopted as
//! one publication (issue #111): a recovery adopts a generation only when
//! every frame it scans was written as part of one sequence.

use super::*;
use crate::matrix_tiles::ring_store::RingStore;

/// Where the publications of these tests stage their ranges, and how far
/// apart.
const WIDE_AT: u64 = 8192;
const WIDE_STEP: u64 = 16_384;

/// Stages `count` ranges of `len` bytes of `value` through the ring.
fn stage_ranges(engine: &mut RingStore, store: &MemStore, region: u64, len: usize, value: &[u8]) {
    for (place, byte) in value.iter().enumerate() {
        engine
            .stage(
                &mut store.clone(),
                region + WIDE_AT + place as u64 * WIDE_STEP,
                &vec![*byte; len],
            )
            .unwrap();
    }
}

/// The pending writes that are whole ring frames, in the order written:
/// `(index among the pending writes, offset, length)`.
fn pending_frames(store: &MemStore) -> Vec<(usize, u64, usize)> {
    store
        .0
        .borrow()
        .since_sync
        .iter()
        .enumerate()
        .filter(|(_, (_, bytes))| bytes.starts_with(crate::matrix_tiles::wal::FRAME_MAGIC))
        .map(|(index, (at, bytes))| (index, *at, bytes.len()))
        .collect()
}

/// What the writer that opens `store` shows: its generation, the region's
/// end, and the first byte of each of `places` staged ranges.
fn shown(f: &RunFile, store: &MemStore, places: usize) -> (u64, u64, Vec<u8>) {
    let engine = f.reopened(store);
    let mut end = [0u8; 8];
    engine.read(store, f.region, &mut end).unwrap();
    let bytes = (0..places as u64)
        .map(|place| {
            let mut byte = [0u8; 1];
            engine
                .read(store, f.region + WIDE_AT + place * WIDE_STEP, &mut byte)
                .unwrap();
            byte[0]
        })
        .collect();
    (engine.published(), u64::from_le_bytes(end), bytes)
}

/// Issue #111. Writer 1's publication of generation G is two frames. The
/// crash loses the first and keeps the commit frame: the recovery finds no
/// whole publication, and nothing is rejected or retired. Writer 2 starts
/// generation G again, writes a first frame of the same length at the same
/// ring offset, and stops before its later frames. The next recovery reads
/// writer 2's first frame followed by writer 1's commit frame: it must not
/// adopt them, no writer published what they hold together.
#[test]
fn a_commit_frame_is_not_adopted_after_another_writers_first_frame() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    let mut f = run_file(1 << 17, 50);
    let published = f.w.engine.published();
    // Six ranges of 3000 bytes: five fill the first frame of the smallest
    // ring, the sixth and the region's end are the commit frame.
    stage_ranges(&mut f.w.engine, &f.store, f.region, 3000, &[0xE1; 6]);
    f.set_end(111);
    f.publish_into_a_crash();
    let frames = pending_frames(&f.store);
    assert_eq!(
        frames.len(),
        2,
        "{frames:?}: a first frame and a commit frame"
    );
    let (first, first_at, first_len) = frames[0];
    // The crash keeps the commit frame and loses the first frame.
    let crashed = f.store.crashed_keeping(&|index| index != first);
    assert_eq!(shown(&f, &crashed, 6), (published, 0, vec![0; 6]));
    let mut second = f.reopened(&crashed);
    assert_eq!(second.published(), published);
    assert_eq!(second.stats.barriers, 0, "nothing to reject or retire");
    // Writer 2: the same generation again, a first frame of the same length
    // at the same place, and nothing after it.
    stage_ranges(&mut second, &crashed, f.region, 3000, &[0xB2; 6]);
    let frames = pending_frames(&crashed);
    assert_eq!(
        frames.len(),
        1,
        "{frames:?}: only its first frame is written"
    );
    assert_eq!((frames[0].1, frames[0].2), (first_at, first_len));
    drop(second);
    let again = crashed.crashed_keeping(&|_| true);
    assert_eq!(
        shown(&f, &again, 6),
        (published, 0, vec![0; 6]),
        "frames of two writers were adopted as one publication"
    );
    // The writer after publishes its own generation G over them.
    let mut third = f.reopened(&again);
    stage_ranges(&mut third, &again, f.region, 3000, &[0xC3; 6]);
    third
        .stage(&mut again.clone(), f.region, &113u64.to_le_bytes())
        .unwrap();
    third.publish(&mut again.clone()).unwrap();
    drop(third);
    assert_eq!(shown(&f, &again, 6), (published + 1, 113, vec![0xC3; 6]));
}

/// The same with three frames, the middle one from another writer: writer
/// 1's crash loses its middle frame, and writer 2 leaves either its own
/// middle frame alone there (its first frame lost) or its first two
/// frames. Neither is a publication.
#[test]
fn a_middle_frame_of_another_writer_is_not_adopted() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    for keep_first_of_second in [false, true] {
        let mut f = run_file(1 << 17, 51);
        let published = f.w.engine.published();
        // Three ranges of 8200 bytes: one to a frame of the smallest ring.
        stage_ranges(&mut f.w.engine, &f.store, f.region, 8200, &[0xE1; 3]);
        f.set_end(111);
        f.publish_into_a_crash();
        let frames = pending_frames(&f.store);
        assert_eq!(frames.len(), 3, "{frames:?}");
        let (middle, middle_at, middle_len) = frames[1];
        let crashed = f.store.crashed_keeping(&|index| index != middle);
        assert_eq!(shown(&f, &crashed, 3), (published, 0, vec![0; 3]));
        let mut second = f.reopened(&crashed);
        assert_eq!(second.stats.barriers, 0);
        stage_ranges(&mut second, &crashed, f.region, 8200, &[0xB2; 3]);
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
            (published, 0, vec![0; 3]),
            "frames of two writers were adopted as one publication \
             (writer 2's first frame kept: {keep_first_of_second})"
        );
    }
}

// ---- what the chain is, byte by byte ----

use crate::matrix_tiles::wal::{
    self, FRAME_CHECKS, FRAME_COMMIT, FRAME_HEADER, FRAME_INDEX, FRAME_MIN, FRAME_WRAP, FrameRule,
    Ring, RingHeader,
};

/// A frame found in the ring: its ring offset and what its header says.
#[derive(Clone, Copy, Debug)]
struct Found {
    at: u64,
    len: u64,
    flags: u32,
}

impl Found {
    fn is_marker(&self) -> bool {
        self.flags & FRAME_WRAP != 0
    }
    fn bytes(&self, store: &MemStore, ring: Ring) -> Vec<u8> {
        let mut bytes = vec![0u8; self.len as usize];
        store.read_at(ring.at(self.at), &mut bytes).unwrap();
        bytes
    }
    fn stored_crc(&self, store: &MemStore, ring: Ring) -> u32 {
        let bytes = self.bytes(store, ring);
        u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap())
    }
}

/// The frames of the newest generation the ring of `store` holds whole, in
/// ring order, wrap markers included.
fn newest_frames(store: &MemStore, ring: (u64, u64)) -> (Ring, Vec<Found>) {
    let ring = Ring::within(ring.0, ring.1, store).unwrap();
    let header = ring.read_header(store).unwrap();
    let mut scratch = vec![0u8; 64 * 1024];
    let end = wal::scan_commits(
        &mut store.clone(),
        ring,
        header.rule,
        header.tail,
        header.checkpointed + 1,
        u64::MAX,
        &mut scratch,
        &mut |_, _| Ok(()),
    )
    .unwrap();
    assert!(end.published > header.checkpointed, "no generation is kept");
    let mut found = Vec::new();
    let mut at = end.start;
    while at != end.head {
        if ring.seg_end(at) - at < FRAME_MIN {
            at = ring.next_start(at);
            continue;
        }
        let mut head = [0u8; FRAME_HEADER as usize];
        store.read_at(ring.at(at), &mut head).unwrap();
        assert_eq!(&head[..4], wal::FRAME_MAGIC);
        let flags = u32::from_le_bytes(head[4..8].try_into().unwrap());
        let len = u64::from(u32::from_le_bytes(head[16..20].try_into().unwrap()));
        found.push(Found { at, len, flags });
        at = if flags & FRAME_WRAP != 0 {
            ring.next_start(at)
        } else {
            ring.after_frame(at, len).unwrap()
        };
    }
    (ring, found)
}

/// The check a frame of `bytes` stores under `rule` when it follows
/// `link`: the CRC32 of the link and the frame's bytes up to the check, or
/// under [`FrameRule::Digested`] of the link, the frame's header and the
/// XXH3-64 digest of its bytes after the header up to the check.
fn check_after(rule: FrameRule, link: Option<u32>, bytes: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    if let Some(before) = link {
        hasher.update(&before.to_le_bytes());
    }
    let header = FRAME_HEADER as usize;
    let end = bytes.len() - 4;
    if rule == FrameRule::Digested {
        hasher.update(&bytes[..header]);
        let mut digest = crate::matrix_tiles::digest::Digest64::new();
        digest.update(&bytes[header..end]);
        hasher.update(&digest.finish().to_le_bytes());
    } else {
        hasher.update(&bytes[..end]);
    }
    hasher.finalize()
}

/// The rule the ring of `store` checks its frames by.
fn rule_of(store: &MemStore, ring: Ring) -> FrameRule {
    ring.read_header(store).unwrap().rule
}

/// Asserts the frames of one generation are chained as the format says:
/// the first stores the check of its own bytes, each later one, wrap
/// markers included, the check of the stored check of the frame before it
/// and its own bytes. Returns the session number the first frame holds.
fn assert_chained(store: &MemStore, ring: Ring, frames: &[Found]) -> u32 {
    let rule = rule_of(store, ring);
    assert_ne!(rule, FrameRule::Separate);
    let mut link = None;
    for (index, frame) in frames.iter().enumerate() {
        let bytes = frame.bytes(store, ring);
        let stored = frame.stored_crc(store, ring);
        assert_eq!(
            stored,
            check_after(rule, link, &bytes),
            "frame {index} of {frames:?}"
        );
        link = Some(stored);
    }
    let first = frames[0].bytes(store, ring);
    u32::from_le_bytes(first[first.len() - 8..first.len() - 4].try_into().unwrap())
}

/// A base publication, then one of several frames: ranges through the
/// ring, a run and a page write (a frame of checks), the region's end.
fn published_in_frames(f: &mut RunFile, value: u8) -> u64 {
    stage_ranges(&mut f.w.engine, &f.store, f.region, 8200, &[0xA0; 3]);
    f.set_end(1);
    f.publish();
    f.append(0, &run_bytes(500));
    stage_ranges(&mut f.w.engine, &f.store, f.region, 8200, &[value; 3]);
    f.set_end(2);
    assert_eq!(f.publish(), 1, "its direct writes are checked");
    f.w.engine.published()
}

/// Makes the ring of `f` one of header version 2, as a file created by an
/// earlier build has: its frames are checked one by one.
fn as_created_by_an_earlier_build(f: &mut RunFile) {
    as_created_with(f, FrameRule::Separate);
}

/// Makes the ring of `f` one whose frames follow `rule`, as a ring a build
/// of that rule creates: what it published is put in place first.
fn as_created_with(f: &mut RunFile, rule: FrameRule) {
    f.w.engine
        .set_frame_rule(&mut f.store.clone(), rule)
        .unwrap();
}

/// What a build that knows header versions 1 and 2 answers for a header
/// slot: whether it believes it (the check of `RingHeader::decode` as
/// 0.13.1 has it).
fn believed_by_0_13(slot: &[u8]) -> bool {
    believed_up_to(slot, 2)
}

/// Whether a build that knows header versions 1 to `known` believes a
/// header slot: version 3 is what builds of the 0.14 line wrote before
/// issue #121 was fixed.
fn believed_up_to(slot: &[u8], known: u16) -> bool {
    &slot[..4] == wal::RING_MAGIC
        && (1..=known).contains(&u16::from_le_bytes([slot[4], slot[5]]))
        && crc32fast::hash(&slot[..72]) == u32::from_le_bytes(slot[72..76].try_into().unwrap())
}

fn header_slots(store: &MemStore, ring: (u64, u64)) -> [Vec<u8>; 2] {
    let mut slots = vec![0u8; 256];
    store.read_at(ring.0, &mut slots).unwrap();
    [slots[..128].to_vec(), slots[128..].to_vec()]
}

/// In a ring this build creates, every frame after the first of its
/// generation stores the check of the stored check of the frame before it
/// (four little-endian bytes) followed by its own bytes; the first frame's
/// check is of its own bytes. The commit frame so depends on every frame
/// of the publication. A ring of header version 3 chains its frames the
/// same way, with a CRC32 of the bytes after each header instead of their
/// digest.
#[test]
fn each_frame_after_the_first_checks_the_frame_before_it() {
    for rule in [FrameRule::Digested, FrameRule::Chained] {
        let mut f = run_file(1 << 17, 52);
        if rule != FrameRule::Digested {
            as_created_with(&mut f, rule);
        }
        let generation = published_in_frames(&mut f, 0xE1);
        let (ring, frames) = newest_frames(&f.store, f.ring());
        assert_eq!(
            frames.len(),
            5,
            "{frames:?}: three of entries, checks, commit"
        );
        assert!(frames[3].flags == FRAME_CHECKS && frames[4].flags == FRAME_COMMIT);
        // The first frame holds the session number of its writer.
        assert_eq!(assert_chained(&f.store, ring, &frames), 0x5E55_0000 | 52);
        for (index, frame) in frames.iter().enumerate() {
            let bytes = frame.bytes(&f.store, ring);
            let stored = frame.stored_crc(&f.store, ring);
            assert_eq!(
                stored == check_after(rule, None, &bytes),
                index == 0,
                "{rule:?} frame {index}: only the first is checked alone"
            );
            assert_eq!(
                stored == crc32fast::hash(&bytes[..bytes.len() - 4]),
                index == 0 && rule == FrameRule::Chained,
                "{rule:?} frame {index}: a CRC32 of its bytes"
            );
        }
        // Read by the rule of another build, the generation is not whole:
        // the scan ends at its second frame, or at its first.
        let header = ring.read_header(&f.store).unwrap();
        assert_eq!(header.rule, rule);
        let scanned = |rule| {
            wal::scan_commits(
                &mut f.store.clone(),
                ring,
                rule,
                header.tail,
                header.checkpointed + 1,
                u64::MAX,
                &mut vec![0u8; 64 * 1024],
                &mut |_, _| Ok(()),
            )
            .unwrap()
            .published
        };
        assert_eq!(scanned(rule), generation);
        // The publication before it is of several frames too.
        for other in [FrameRule::Separate, FrameRule::Chained, FrameRule::Digested] {
            if other != rule {
                assert!(
                    scanned(other) <= generation - 2,
                    "{rule:?} read as {other:?}"
                );
            }
        }
    }
}

/// A new ring carries header version 4 in every header it ever has, and a
/// build that knows versions 1 and 2, or 1 to 3, believes neither slot: it
/// refuses the file (`read_header` answers `InvalidMatrixLayout` when no
/// slot is believed) instead of reading the frames by an earlier rule. This
/// build refuses a version it does not know the same way.
#[test]
fn a_new_ring_has_a_header_version_an_earlier_build_refuses() {
    assert_eq!(wal::VERSION_DIGESTED, 4);
    assert_eq!(wal::VERSION_CHAINED, 3);
    assert_eq!(wal::VERSION_SEPARATE, 2);
    let mut f = run_file(1 << 17, 53);
    // Headers written by a create, publications and a checkpoint.
    for round in 0..4u8 {
        published_in_frames(&mut f, round);
        if round == 2 {
            f.w.engine.checkpoint_all(&mut f.store.clone()).unwrap();
        }
        for slot in header_slots(&f.store, f.ring()) {
            assert_eq!(u16::from_le_bytes([slot[4], slot[5]]), 4);
            assert!(RingHeader::decode(&slot).is_some());
            assert!(!believed_by_0_13(&slot));
            assert!(!believed_up_to(&slot, 3));
        }
    }
    // A version this build does not know: neither slot is believed.
    let ring = Ring::within(f.ring().0, f.ring().1, &f.store).unwrap();
    let mut header = ring.read_header(&f.store).unwrap();
    for version in [0u16, 5, 6, u16::MAX] {
        let mut slot = header.encode();
        slot[4..6].copy_from_slice(&version.to_le_bytes());
        let crc = crc32fast::hash(&slot[..72]);
        slot[72..76].copy_from_slice(&crc.to_le_bytes());
        assert!(RingHeader::decode(&slot).is_none(), "version {version}");
    }
    let later = f.store.crashed_keeping(&|_| true);
    for seq in [header.seq + 1, header.seq + 2] {
        header.seq = seq;
        let mut slot = header.encode();
        slot[4..6].copy_from_slice(&5u16.to_le_bytes());
        let crc = crc32fast::hash(&slot[..72]);
        slot[72..76].copy_from_slice(&crc.to_le_bytes());
        let at = ring.slot_for(seq) as usize;
        later.0.borrow_mut().bytes[at..at + 128].copy_from_slice(&slot);
    }
    assert!(matches!(
        RingStore::open(&mut later.clone(), f.ring(), 0),
        Err(Error::InvalidMatrixLayout)
    ));
    assert!(matches!(
        crate::matrix_tiles::view::RingReader::open(&later, f.ring()),
        Err(Error::InvalidMatrixLayout)
    ));
}

/// A ring created by an earlier build keeps its version and its rule under
/// this build's writer. Of header version 1 or 2: every header it writes
/// says version 2, every frame's CRC32 is of that frame alone, as 0.13
/// reads them. Of header version 3 (builds of the 0.14 line before issue
/// #121 was fixed): every header says version 3 and every frame is chained
/// by CRC32s of its bytes. Either way its publications are recovered by
/// that rule.
#[test]
fn a_ring_of_an_earlier_version_is_written_and_recovered_by_its_rule() {
    for version in [1u16, 2, 3] {
        let rule = if version == 3 {
            FrameRule::Chained
        } else {
            FrameRule::Separate
        };
        let written = rule.version();
        let mut f = run_file(1 << 17, 54);
        as_created_with(&mut f, rule);
        if version == 1 {
            // A version 1 header, as the first builds with a ring wrote.
            let ring = f.w.engine.ring;
            let header = ring.read_header(&f.store).unwrap();
            let mut slot = header.encode();
            slot[4..6].copy_from_slice(&1u16.to_le_bytes());
            let crc = crc32fast::hash(&slot[..72]);
            slot[72..76].copy_from_slice(&crc.to_le_bytes());
            let at = ring.slot_for(header.seq) as usize;
            f.store.0.borrow_mut().bytes[at..at + 128].copy_from_slice(&slot);
            assert_eq!(
                ring.read_header(&f.store).unwrap().rule,
                FrameRule::Separate
            );
            f.w.engine = f.reopened(&f.store);
        }
        let generation = published_in_frames(&mut f, 0xE1);
        let (ring, frames) = newest_frames(&f.store, f.ring());
        assert_eq!(frames.len(), 5, "{frames:?}");
        if rule == FrameRule::Chained {
            assert_chained(&f.store, ring, &frames);
        } else {
            for frame in &frames {
                let bytes = frame.bytes(&f.store, ring);
                assert_eq!(
                    frame.stored_crc(&f.store, ring),
                    crc32fast::hash(&bytes[..bytes.len() - 4])
                );
            }
        }
        // Reopened, checkpointed and written again, it stays so.
        let clean = f.store.crashed_keeping(&|_| true);
        let mut next = f.reopened(&clean);
        assert_eq!(next.published(), generation);
        next.checkpoint_all(&mut clean.clone()).unwrap();
        stage_ranges(&mut next, &clean, f.region, 8200, &[0xC3; 3]);
        next.publish(&mut clean.clone()).unwrap();
        drop(next);
        let slots = header_slots(&clean, f.ring());
        assert!(slots.iter().all(|slot| slot[4..6] == written.to_le_bytes()));
        assert!(
            slots
                .iter()
                .all(|slot| believed_by_0_13(slot) == (version < 3) && believed_up_to(slot, 3))
        );
        assert_eq!(shown(&f, &clean, 3), (generation + 1, 2, vec![0xC3; 3]));
        // A crash at the barrier of a publication keeps any of its writes:
        // all of them or the state before, by the earlier rule too.
        let mut f = run_file(1 << 17, 54);
        as_created_with(&mut f, rule);
        // A checkpoint makes room for the third publication, no segment.
        f.w.engine.set_max_segments(1);
        let published = published_in_frames(&mut f, 0xA0);
        f.append(500, &run_bytes(300));
        stage_ranges(&mut f.w.engine, &f.store, f.region, 8200, &[0xE1; 3]);
        f.set_end(3);
        f.publish_into_a_crash();
        let pending = f.store.writes_since_sync();
        assert!((5..=8).contains(&pending), "{pending} writes pending");
        let mut outcomes = [0usize; 2];
        for mask in 0u32..1 << pending {
            let cut = f.store.crashed_keeping(&|i| mask >> i & 1 == 1);
            let seen = shown(&f, &cut, 3);
            let new = seen == (published + 1, 3, vec![0xE1; 3]);
            assert!(new || seen == (published, 2, vec![0xA0; 3]), "{mask:b}");
            assert_eq!(new, mask == (1 << pending) - 1, "subset {mask:b}");
            // The writer that recovered it goes on in the same ring.
            if mask % 7 == 3 || new {
                let mut next = f.reopened(&cut);
                stage_ranges(&mut next, &cut, f.region, 8200, &[0xC3; 3]);
                next.publish(&mut cut.clone()).unwrap();
                let generation = next.published();
                drop(next);
                assert_eq!(shown(&f, &cut, 3).0, generation);
                assert_eq!(shown(&f, &cut, 3).2, vec![0xC3; 3]);
                assert!(
                    header_slots(&cut, f.ring())
                        .iter()
                        .all(|slot| believed_by_0_13(slot) == (version < 3))
                );
            }
            outcomes[usize::from(new)] += 1;
        }
        assert!(outcomes[0] > 0 && outcomes[1] > 0);
    }
}

/// What a ring of an earlier version stays exposed to (issue #111, see
/// `docs/known-limitations.md`): its frames are not chained, so the first
/// frame of one writer followed by the commit frame of another is adopted.
/// The file keeps the format every build that wrote it reads; only a ring
/// created by this build is protected.
#[test]
fn a_ring_of_an_earlier_version_stays_exposed_to_frames_of_two_writers() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    let mut f = run_file(1 << 17, 55);
    as_created_by_an_earlier_build(&mut f);
    let published = f.w.engine.published();
    stage_ranges(&mut f.w.engine, &f.store, f.region, 3000, &[0xE1; 6]);
    f.set_end(111);
    f.publish_into_a_crash();
    let first = pending_frames(&f.store)[0].0;
    let crashed = f.store.crashed_keeping(&|index| index != first);
    let mut second = f.reopened(&crashed);
    assert_eq!(second.published(), published);
    stage_ranges(&mut second, &crashed, f.region, 3000, &[0xB2; 6]);
    drop(second);
    let again = crashed.crashed_keeping(&|_| true);
    assert_eq!(
        shown(&f, &again, 6),
        (published + 1, 111, vec![0xB2, 0xB2, 0xB2, 0xB2, 0xB2, 0xE1])
    );
}

// ---- every sequence that was not written as one is refused ----

/// A copy of `store` in which frame `frame` is another frame valid in its
/// place: one byte of what it holds differs, and its CRC32 is the one a
/// writer that wrote those bytes after the same frames stores.
fn with_another_frame(store: &MemStore, ring: Ring, frames: &[Found], frame: usize) -> MemStore {
    let copy = store.crashed_keeping(&|_| true);
    let found = frames[frame];
    let link = frame
        .checked_sub(1)
        .map(|before| frames[before].stored_crc(store, ring));
    let rule = ring.read_header(store).unwrap().rule;
    let link = link.and_then(|crc| rule.link(crc));
    let mut bytes = found.bytes(store, ring);
    // Past the frame header and the header of its first entry: a byte of
    // an entry's data, or of a check's CRC.
    bytes[FRAME_HEADER as usize + 12] ^= 0x5A;
    let crc = check_after(rule, link, &bytes);
    let end = bytes.len();
    bytes[end - 4..].copy_from_slice(&crc.to_le_bytes());
    let at = ring.at(found.at) as usize;
    copy.0.borrow_mut().bytes[at..at + end].copy_from_slice(&bytes);
    let bytes = copy.0.borrow().bytes.clone();
    copy.0.borrow_mut().durable = bytes;
    copy
}

/// What [`moved_along`] leaves a file as: publications of three frames of
/// ranges each, some checkpointed lazily, in a ring that may have
/// `segments` segments.
fn moved_along(id: u8, segments: usize, rounds: usize) -> RunFile {
    let mut f = run_file(1 << 17, id);
    f.w.engine.set_max_segments(segments);
    stage_ranges(&mut f.w.engine, &f.store, f.region, 8200, &[0xA0; 3]);
    f.set_end(1);
    f.publish();
    for round in 0..rounds {
        stage_ranges(&mut f.w.engine, &f.store, f.region, 8200, &[0xA0; 3]);
        f.set_end(1);
        f.publish();
        if round % 3 == 2 {
            let keep = f.w.engine.ring_area() / 4;
            f.w.engine
                .checkpoint_lazily(&mut f.store.clone(), keep)
                .unwrap();
        }
    }
    f
}

/// Wherever the frames of a publication lie (at the start of the ring,
/// after wrap markers, in later segments of a ring that grew, after
/// checkpoints moved the tail) and whatever they are (entries, checks, the
/// commit frame of entries or of an index): with any frame but the last
/// replaced by another frame valid in its place, the generation is not
/// adopted, by a writer's recovery or by a reader.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_generation_with_one_frame_of_another_sequence_is_never_adopted() {
    let (mut markers, mut later, mut checks, mut indexes, mut replaced) = (0, 0, 0, 0, 0);
    // Publications that begin with a wrap marker.
    let mut leading = 0usize;
    let (mut checkpoints, mut grown) = (0u64, 0u64);
    for segments in [1usize, 4] {
        for rounds in 0..14usize {
            for streamed in [false, true] {
                let mut f = moved_along(56, segments, rounds);
                let published = f.w.engine.published();
                // Ranges through the ring and a run; when `streamed`, more
                // ranges than half the ring holds, so the rest goes to an
                // index the commit frame names.
                let places = if streamed { 6 } else { 3 };
                f.append(0, &run_bytes(500));
                stage_ranges(
                    &mut f.w.engine,
                    &f.store,
                    f.region,
                    8200,
                    &[0xE1; 6][..places],
                );
                f.set_end(2);
                f.publish();
                checkpoints += f.w.engine.stats.checkpoints;
                grown += f.w.engine.stats.segments;
                let (ring, frames) = newest_frames(&f.store, f.ring());
                let old: Vec<u8> = [vec![0xA0; 3], vec![0; 3]].concat()[..places].to_vec();
                let whole = f.store.crashed_keeping(&|_| true);
                assert_eq!(
                    shown(&f, &whole, places),
                    (published + 1, 2, vec![0xE1; places])
                );
                assert!(frames.last().unwrap().flags & FRAME_COMMIT != 0);
                assert_chained(&f.store, ring, &frames);
                leading += usize::from(frames[0].is_marker());
                // A ring that may grow takes the ranges in a new segment.
                let indexed = frames.last().unwrap().flags & FRAME_INDEX != 0;
                assert_eq!(
                    indexed,
                    streamed && f.w.engine.stats.indexed > 0,
                    "segments {segments} rounds {rounds}: {frames:?}"
                );
                assert!(indexed || !streamed || segments > 1, "{frames:?}");
                indexes += usize::from(indexed);
                markers += usize::from(frames.iter().any(Found::is_marker));
                later += usize::from(frames.iter().any(|frame| frame.at >= ring.seg_area()));
                for index in 0..frames.len() - 1 {
                    if frames[index].is_marker() {
                        continue;
                    }
                    checks += usize::from(frames[index].flags == FRAME_CHECKS);
                    replaced += 1;
                    let other = with_another_frame(&f.store, ring, &frames, index);
                    let what = format!("segments {segments} rounds {rounds} frame {index}");
                    let mut reader =
                        crate::matrix_tiles::view::RingReader::open(&other, f.ring()).unwrap();
                    assert_eq!(reader.snapshot(), published, "{what}: a reader");
                    let mut byte = [0u8; 1];
                    reader.read(&other, f.region + WIDE_AT, &mut byte).unwrap();
                    assert_eq!(byte[0], 0xA0, "{what}: a reader");
                    assert_eq!(
                        shown(&f, &other, places),
                        (published, 1, old.clone()),
                        "{what}"
                    );
                }
            }
        }
    }
    assert!(replaced >= 150, "{replaced} frames replaced");
    assert!(markers >= 2, "{markers} publications across a wrap marker");
    assert!(
        leading >= 1 && markers > leading,
        "{leading} of {markers} begin with one"
    );
    assert!(later >= 2, "{later} publications in a later segment");
    assert!(
        checks >= 20 && indexes >= 10,
        "{checks} checks, {indexes} indexes"
    );
    assert!(
        checkpoints > 0 && grown > 0,
        "{checkpoints} checkpoints, {grown} segments"
    );
}

/// A wrap marker that begins a generation holds nothing of the
/// publication, so only the session number it carries tells the marker of
/// one writer from that of another. Writer 1's publication begins with
/// one; the crash loses the marker and keeps every other frame. Writer 2
/// starts the generation again at the same place and its crash keeps its
/// marker alone: nothing is adopted, the frames after the marker follow
/// the marker of another session. With the session number of writer 1,
/// which no other writer is expected to draw, the marker would be the one
/// that was lost, byte for byte, and the file the one writer 1's crash
/// leaves when it loses nothing.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_wrap_marker_of_another_writer_does_not_lead_to_a_lost_publication() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    let is_marker =
        |bytes: &Vec<u8>| bytes.starts_with(wal::FRAME_MAGIC) && bytes[4] == FRAME_WRAP as u8;
    let mut tried = 0usize;
    for (rounds, same_session) in (0..24usize).flat_map(|rounds| [(rounds, false), (rounds, true)])
    {
        let mut f = moved_along(58, 1, rounds);
        // Room at the start of the ring, so that a publication near its end
        // goes on there with no checkpoint of its own.
        f.w.engine.checkpoint(&mut f.store.clone(), 1).unwrap();
        let published = f.w.engine.published();
        stage_ranges(&mut f.w.engine, &f.store, f.region, 8200, &[0xE1; 3]);
        f.set_end(2);
        f.publish_into_a_crash();
        let whole = f.store.crashed_keeping(&|_| true);
        let (ring, frames) = newest_frames(&whole, f.ring());
        if !frames[0].is_marker() {
            continue;
        }
        let session = assert_chained(&whole, ring, &frames);
        assert_eq!(session, 0x5E55_0000 | 58, "the marker holds the session");
        // A checkpoint that made room for a later frame may have made the
        // marker durable: no crash loses it then.
        let marker_at = ring.at(frames[0].at);
        let pending = |store: &MemStore| {
            store
                .0
                .borrow()
                .since_sync
                .iter()
                .position(|(at, bytes)| *at == marker_at && is_marker(bytes))
        };
        let Some(lost) = pending(&f.store) else {
            continue;
        };
        tried += 1;
        let crashed = f.store.crashed_keeping(&|index| index != lost);
        let mut second = f.reopened(&crashed);
        assert_eq!(second.published(), published, "after {rounds}");
        if same_session {
            second.set_session(session);
        }
        stage_ranges(&mut second, &crashed, f.region, 8200, &[0xB2; 3]);
        crashed.fail_sync_in(1);
        assert!(second.publish(&mut crashed.clone()).is_err());
        drop(second);
        let marker = pending(&crashed).expect("writer 2 writes its marker at the same place");
        let again = crashed.crashed_keeping(&|index| index == marker);
        let seen = shown(&f, &again, 3);
        if same_session {
            assert!(frame_bytes(&again, f.ring()) == frame_bytes(&whole, f.ring()));
            assert_eq!(seen, (published + 1, 2, vec![0xE1; 3]));
        } else {
            assert_eq!(
                seen,
                (published, 1, vec![0xA0; 3]),
                "after {rounds}: writer 1's frames were adopted behind writer 2's marker"
            );
        }
    }
    assert!(tried >= 2, "{tried} publications began with a wrap marker");
}

/// Ranges that end in their own CRC32, as matrix cells and pages do, leave
/// the CRC32 of a frame the same whatever they hold: two writers that
/// stage such ranges of the same lengths at the same places write frames
/// whose CRC32s would be equal, and a chain of CRC32s alone would not tell
/// their frames apart. In a ring of header version 3 the session number the
/// first frame holds does. In a ring this build creates the check covers a
/// digest of what the frame holds, which such ranges do not cancel out of:
/// the frames are told apart even when the two writers had one session
/// number.
#[test]
fn frames_of_ranges_that_check_themselves_are_told_apart_by_their_session() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    /// A range of `len` bytes of `value` that ends in its own CRC32.
    fn checked(value: u8, len: usize) -> Vec<u8> {
        let mut bytes = vec![value; len];
        let crc = crc32fast::hash(&bytes[..len - 4]);
        bytes[len - 4..].copy_from_slice(&crc.to_le_bytes());
        bytes
    }
    let stage = |engine: &mut RingStore, store: &MemStore, region: u64, value: u8| {
        for place in 0..6u64 {
            engine
                .stage(
                    &mut store.clone(),
                    region + WIDE_AT + place * WIDE_STEP,
                    &checked(value, 3000),
                )
                .unwrap();
        }
    };
    for (rule, same_session) in [
        (FrameRule::Chained, false),
        (FrameRule::Chained, true),
        (FrameRule::Digested, false),
        (FrameRule::Digested, true),
    ] {
        let mut f = run_file(1 << 17, 59);
        if rule != FrameRule::Digested {
            as_created_with(&mut f, rule);
        }
        // Both writers open the file as it is: the headers of their frames
        // say the same.
        f.w.engine = f.reopened(&f.store);
        f.w.engine.set_session(0x5E55_0000 | 59);
        let published = f.w.engine.published();
        stage(&mut f.w.engine, &f.store, f.region, 0xE1);
        f.set_end(111);
        f.publish_into_a_crash();
        let frames = pending_frames(&f.store);
        assert_eq!(frames.len(), 2);
        let first = frames[0].0;
        let crashed = f.store.crashed_keeping(&|index| index != first);
        let mut second = f.reopened(&crashed);
        assert_eq!(second.published(), published);
        if same_session {
            second.set_session(0x5E55_0000 | 59);
        }
        stage(&mut second, &crashed, f.region, 0xB2);
        drop(second);
        let again = crashed.crashed_keeping(&|_| true);
        // What the two writers' first frames hold differs. Their CRC32s
        // differ only with the session numbers in a ring of version 3; their
        // checks differ in a ring of version 4.
        let stored = |store: &MemStore, index: usize| {
            let (_, bytes) = &store.0.borrow().since_sync[index];
            u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap())
        };
        let ours = pending_frames(&crashed)[0].0;
        assert_ne!(
            f.store.0.borrow().since_sync[first].1,
            crashed.0.borrow().since_sync[ours].1
        );
        assert_eq!(
            stored(&f.store, first) == stored(&crashed, ours),
            same_session && rule == FrameRule::Chained,
            "{rule:?}"
        );
        let seen = shown(&f, &again, 6);
        if same_session && rule == FrameRule::Chained {
            // Not something two writers do: one session number for both.
            assert_eq!(seen.0, published + 1);
        } else {
            assert_eq!(
                seen,
                (published, 0, vec![0; 6]),
                "{rule:?}: frames of two writers were adopted as one publication"
            );
        }
    }
}

/// Every byte of the frame areas of the ring of `store`: what its frames
/// are, whatever its header says.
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
/// both: wherever the frames lie in the ring.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn any_frames_two_crashed_writers_leave_are_one_publication_or_none() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    let mut outcomes = [0usize; 3];
    // Publications of writer 1 with a wrap marker among their frames.
    let mut markers = 0usize;
    for (segments, rounds) in [(1usize, 0usize), (1, 3), (1, 6), (4, 5), (4, 9)] {
        for (len, places) in [(3000usize, 6usize), (8200, 3)] {
            let mut f = moved_along(57, segments, rounds);
            let published = f.w.engine.published();
            let old: Vec<u8> = [vec![0xA0; 3], vec![0; 3]].concat()[..places].to_vec();
            let old = (
                published,
                1,
                if len == 8200 { old } else { vec![0xA0; places] },
            );
            if len != 8200 {
                // The state before holds ranges of this length.
                stage_ranges(
                    &mut f.w.engine,
                    &f.store,
                    f.region,
                    len,
                    &[0xA0; 6][..places],
                );
                f.set_end(1);
                f.publish();
            }
            let published = f.w.engine.published();
            let old = (published, old.1, old.2);
            stage_ranges(
                &mut f.w.engine,
                &f.store,
                f.region,
                len,
                &[0xE1; 6][..places],
            );
            f.set_end(2);
            f.publish_into_a_crash();
            markers += f
                .store
                .0
                .borrow()
                .since_sync
                .iter()
                .filter(|(_, bytes)| {
                    bytes.starts_with(wal::FRAME_MAGIC) && bytes[4] == FRAME_WRAP as u8
                })
                .count();
            for kept in crash_subsets(&f.store, f.ring()) {
                let crashed = f.store.crashed_keeping(&|i| kept[i]);
                let mut second = f.reopened(&crashed);
                if second.published() == published + 1 {
                    let whole = frame_bytes(&f.store.crashed_keeping(&|_| true), f.ring());
                    assert!(frame_bytes(&crashed, f.ring()) == whole, "{kept:?}");
                    assert_eq!(
                        shown(&f, &crashed, places),
                        (published + 1, 2, vec![0xE1; places])
                    );
                    outcomes[1] += 1;
                    continue;
                }
                assert_eq!(second.published(), published);
                stage_ranges(&mut second, &crashed, f.region, len, &[0xB2; 6][..places]);
                second
                    .stage(&mut crashed.clone(), f.region, &3u64.to_le_bytes())
                    .unwrap();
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
                    } else if seen == (published + 1, 2, vec![0xE1; places]) {
                        1
                    } else if seen == (published + 1, 3, vec![0xB2; places]) {
                        2
                    } else {
                        usize::MAX
                    };
                    assert!(
                        which == 0 || which == 2,
                        "segments {segments} rounds {rounds} ranges of {len}: after writer 1 \
                         kept {kept:?} and writer 2 kept {mask:?}, the recovery shows {seen:?}"
                    );
                    assert_eq!(which == 2, all, "writer 2 kept {mask:?}");
                    outcomes[which] += 1;
                }
            }
        }
    }
    assert!(outcomes.iter().all(|&count| count > 0), "{outcomes:?}");
    assert!(markers >= 2, "{markers} wrap markers");
}

// ---- an entry aimed past the end of the file ----

/// A copy of `store` in which the first entry of the first frame of
/// entries of the newest generation is aimed at `target`, and the CRC32 of
/// that frame and of every frame after it in the generation is the one a
/// writer that wrote those bytes stores: what a frame no writer wrote looks
/// like when everything else about the generation is right, by the rule of
/// the ring.
fn with_first_target(store: &MemStore, ring: (u64, u64), target: u64) -> MemStore {
    let (ring, frames) = newest_frames(store, ring);
    let rule = ring.read_header(store).unwrap().rule;
    let crafted = store.crashed_keeping(&|_| true);
    let first = frames
        .iter()
        .position(|frame| frame.flags & (FRAME_WRAP | FRAME_INDEX | FRAME_CHECKS) == 0)
        .expect("a frame of entries");
    let mut link = first
        .checked_sub(1)
        .and_then(|before| rule.link(frames[before].stored_crc(store, ring)));
    for (index, frame) in frames.iter().enumerate().skip(first) {
        let mut bytes = frame.bytes(store, ring);
        if index == first {
            let entry = FRAME_HEADER as usize;
            let staged = u32::from_le_bytes(bytes[entry + 8..entry + 12].try_into().unwrap());
            assert_eq!(staged, 3000, "the entry stage_wide staged first");
            bytes[entry..entry + 8].copy_from_slice(&target.to_le_bytes());
        }
        let crc = check_after(rule, link, &bytes);
        let end = bytes.len();
        bytes[end - 4..].copy_from_slice(&crc.to_le_bytes());
        let at = ring.at(frame.at) as usize;
        crafted.0.borrow_mut().bytes[at..at + end].copy_from_slice(&bytes);
        link = rule.link(crc);
    }
    let bytes = crafted.0.borrow().bytes.clone();
    crafted.0.borrow_mut().durable = bytes;
    crafted
}

/// What the writer that opens `store` shows: its generation and the first
/// range [`stage_wide`] stages.
fn writer_sees(f: &RunFile, store: &MemStore) -> (u64, u8) {
    let engine = f.reopened(store);
    let mut byte = [0u8; 1];
    engine.read(store, f.region + STAGED_AT, &mut byte).unwrap();
    (engine.published(), byte[0])
}

/// A frame whose entry is aimed past the end of the file is not a frame,
/// whatever its checksum says and whichever rule the ring checks its frames
/// by: no writer stages a range there (a range staged through the ring
/// rewrites bytes the file already held), and a checkpoint that put the
/// entry in place would write past the end of the file. The generation it
/// belongs to is not adopted, by a writer or a reader; the same frames with
/// the entry aimed inside the file are.
#[test]
fn a_frame_entry_aimed_past_the_file_is_not_adopted() {
    for rule in [FrameRule::Chained, FrameRule::Separate] {
        let file = || {
            let mut f = run_file(1 << 16, 58);
            if rule == FrameRule::Separate {
                as_created_by_an_earlier_build(&mut f);
            }
            f
        };
        let mut f = file();
        let published = f.w.engine.published();
        let staged_at = f.region + STAGED_AT;
        stage_wide(&mut f, 0xE7);
        f.publish_into_a_crash();
        let crashed = f.store.crashed_keeping(&|_| true);
        let len = crashed.len();
        assert!(newest_frames(&crashed, f.ring()).1.len() > 1, "{rule:?}");
        // The frames as written, and the same with the entry where it was
        // put and the checksums made again: the generation is whole.
        assert_eq!(writer_sees(&f, &crashed), (published + 1, 0xE7), "{rule:?}");
        let same = with_first_target(&crashed, f.ring(), staged_at);
        assert_eq!(writer_sees(&f, &same), (published + 1, 0xE7), "{rule:?}");
        // The last range that fits is adopted too.
        let last = with_first_target(&crashed, f.ring(), len - 3000);
        assert_eq!(f.reopened(&last).published(), published + 1, "{rule:?}");
        for target in [
            len - 2999,
            len,
            len + 1,
            u64::MAX - 3000,
            u64::MAX - 2999,
            u64::MAX,
        ] {
            let crafted = with_first_target(&crashed, f.ring(), target);
            let mut engine = f.reopened(&crafted);
            assert_eq!(engine.published(), published, "{rule:?}, target {target}");
            // The writer goes on: what it publishes and checkpoints stays
            // inside the file.
            for place in 0..6u64 {
                engine
                    .stage(
                        &mut crafted.clone(),
                        staged_at + place * 4096,
                        &[0xC4; 3000],
                    )
                    .unwrap();
            }
            engine.publish(&mut crafted.clone()).unwrap();
            engine.checkpoint_all(&mut crafted.clone()).unwrap();
            assert_eq!(crafted.len(), len, "{rule:?}, target {target}");
            assert_eq!(
                writer_sees(&f, &crafted),
                (published + 1, 0xC4),
                "{rule:?}, target {target}"
            );
        }
        // The same in a generation the ring header names: a reader and a
        // writer show the publication before, as for any damaged frame.
        let mut f = file();
        stage_wide(&mut f, 0xE7);
        f.publish();
        assert_eq!(reader_sees(&f, &f.store), (published + 1, 0xE7), "{rule:?}");
        let same = with_first_target(&f.store, f.ring(), staged_at);
        assert_eq!(reader_sees(&f, &same), (published + 1, 0xE7), "{rule:?}");
        let crafted = with_first_target(&f.store, f.ring(), f.store.len());
        assert_eq!(reader_sees(&f, &crafted), (published, 0), "{rule:?}");
        assert_eq!(writer_sees(&f, &crafted), (published, 0), "{rule:?}");
    }
}

// ---- a frame written in pieces, mixed from two writes (issue #121) ----
//
// A frame larger than the 64 KiB buffer is written in pieces, its 32-byte
// header last, after the piece that holds its session number and check.
// In a ring of header version 3 the check is a CRC32 of the frame's bytes:
// when every range it holds ends in its own CRC32 (keyed pages and
// checksummed matrix cells do), the check is the same whatever the ranges
// hold, and a crash that keeps the header and the last piece and loses a
// piece between them leaves a frame that checks out over whatever lay in
// the ring under the lost piece, if that was a piece of a frame of the same
// layout. In a ring this build creates (version 4) the check covers the
// XXH3-64 digest of the bytes after the header, which no such structure
// cancels out of. The tests below build that state and assert what a
// recovery shows, by each rule.

/// A [`RunFile`] whose ring is `ring_len` bytes, so that one frame can be
/// larger than the 64 KiB buffer frames are written through.
fn run_file_with_ring(len: u64, id: u8, ring_len: u64) -> RunFile {
    let store = MemStore::new();
    let mut w =
        TileWriter::create(&mut store.clone(), wide_geometry(), ring_len, [id; 16]).unwrap();
    w.engine.set_session(0x5E55_0000 | u32::from(id));
    let (region, _) = w
        .engine
        .append_hole_record(
            &mut store.clone(),
            crate::matrix_tiles::RecordKind::Tile,
            len,
        )
        .unwrap();
    let page = w
        .engine
        .place_record(
            &mut store.clone(),
            crate::matrix_tiles::RecordKind::Heap,
            crate::matrix_tiles::ring_store::PAGE_ALIGN,
        )
        .unwrap();
    w.engine
        .write_fresh(&mut store.clone(), region, &[0; 16])
        .unwrap();
    w.engine.publish(&mut store.clone()).unwrap();
    RunFile {
        store,
        w,
        region,
        page,
    }
}

/// `len` bytes that end in their own CRC32: `value` repeated, then the
/// CRC32 of those bytes, as a keyed page or a checksummed cell ends.
fn self_checked(value: u8, len: usize) -> Vec<u8> {
    let mut bytes = vec![value; len - 4];
    let crc = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes
}

/// Where the two ranges of [`stage_two_checked`] go, and their lengths: the
/// first with its 12-byte entry header is exactly the 64 KiB a frame's
/// first piece holds.
const CHECKED: [(u64, usize); 2] = [(8192, 65524), (131_072, 3000)];

fn stage_two_checked(engine: &mut RingStore, store: &MemStore, region: u64, value: u8) {
    for (at, len) in CHECKED {
        engine
            .stage(&mut store.clone(), region + at, &self_checked(value, len))
            .unwrap();
    }
}

/// The pending writes of a frame written in pieces: `(index, offset,
/// length)` of its first piece (the 64 KiB after the header), of its last
/// piece and of its header, which is written last.
fn pieces(store: &MemStore, ring: (u64, u64)) -> [(usize, u64, usize); 3] {
    let shared = store.0.borrow();
    let in_ring = |at: u64| at >= ring.0 && at < ring.0 + ring.1;
    let writes: Vec<(usize, u64, usize)> = shared
        .since_sync
        .iter()
        .enumerate()
        .filter(|(_, (at, _))| in_ring(*at))
        .map(|(index, (at, bytes))| (index, *at, bytes.len()))
        .collect();
    let header = *writes
        .iter()
        .find(|(index, _, len)| {
            *len == FRAME_HEADER as usize
                && shared.since_sync[*index].1.starts_with(wal::FRAME_MAGIC)
        })
        .expect("a header written on its own");
    let body = *writes
        .iter()
        .find(|(_, at, _)| *at == header.1 + FRAME_HEADER)
        .expect("the piece after the header");
    let tail = *writes
        .iter()
        .find(|(_, at, _)| *at == body.1 + body.2 as u64)
        .expect("the piece after the first");
    [body, tail, header]
}

/// What the writer that opens `store` shows: its generation and the first
/// byte of each range of [`stage_two_checked`].
fn two_checked(f: &RunFile, store: &MemStore) -> (u64, [u8; 2]) {
    let engine = f.reopened(store);
    let mut seen = [0u8; 2];
    for (index, (at, _)) in CHECKED.iter().enumerate() {
        engine
            .read(store, f.region + at, &mut seen[index..=index])
            .unwrap();
    }
    (engine.published(), seen)
}

/// Two writers. The first stages two ranges that end in their own CRC32
/// and crashes inside its publication; of its frame only the first piece
/// reaches the file, without the header. The second writer opens (it finds
/// no frame), stages ranges of the same lengths at the same places with
/// other bytes, and crashes inside its own publication, which keeps the
/// header and the last piece of its frame and loses the first piece. The
/// frame the next open reads is the second writer's with the first
/// writer's first piece in it.
///
/// In a ring of header version 3 the generation is adopted with the first
/// range as the first writer staged it and the second as the second writer
/// did, which no `sync` published
/// ([`a_ring_of_version_3_stays_exposed_to_a_frame_mixed_from_pieces`]).
#[test]
fn a_frame_mixed_from_the_pieces_of_two_writers_is_not_adopted() {
    let (published, seen) = mixed_from_two_writers(FrameRule::Digested);
    assert_eq!(
        seen,
        (published, [0, 0]),
        "ranges of two writers were adopted as one publication"
    );
}

/// The file [`a_frame_mixed_from_the_pieces_of_two_writers_is_not_adopted`]
/// builds in a ring of `rule`: the generation before, and what the writer
/// that opens the mixed frame shows.
fn mixed_from_two_writers(rule: FrameRule) -> (u64, (u64, [u8; 2])) {
    let mut f = run_file_with_ring(1 << 18, 60, 1 << 20);
    if rule != FrameRule::Digested {
        as_created_with(&mut f, rule);
    }
    assert_eq!(f.w.engine.ring.read_header(&f.store).unwrap().rule, rule);
    let published = f.w.engine.published();
    let mut one = f.reopened(&f.store);
    stage_two_checked(&mut one, &f.store, f.region, 0xA1);
    f.store.fail_sync_in(1);
    assert!(one.publish(&mut f.store.clone()).is_err());
    let [body, tail, header] = pieces(&f.store, f.ring());
    assert_eq!(body.2, 64 * 1024);
    let first = f.store.crashed_keeping(&|index| index == body.0);
    assert_eq!(two_checked(&f, &first), (published, [0, 0]));

    let mut two = f.reopened(&first);
    stage_two_checked(&mut two, &first, f.region, 0xB2);
    first.fail_sync_in(1);
    assert!(two.publish(&mut first.clone()).is_err());
    let again = pieces(&first, f.ring());
    assert_eq!(
        again.map(|(_, at, len)| (at, len)),
        [body, tail, header].map(|(_, at, len)| (at, len)),
        "the second writer's frame lies where the first writer's did"
    );
    // The second writer's publication whole is its own, and without its
    // header it is none.
    let whole = first.crashed_keeping(&|_| true);
    assert_eq!(two_checked(&f, &whole), (published + 1, [0xB2, 0xB2]));
    let headless = first.crashed_keeping(&|index| index != again[2].0);
    assert_eq!(two_checked(&f, &headless), (published, [0, 0]));
    // Its header and last piece over the first writer's first piece.
    let mixed = first.crashed_keeping(&|index| index != again[0].0);
    (published, two_checked(&f, &mixed))
}

/// One writer. It publishes the same two ranges again and again, with other
/// bytes each time, and puts every publication in place, so the ring is
/// empty before each. The ring comes round: a later frame lies where the
/// frame of an earlier, checkpointed publication lay. A crash inside that
/// publication keeps the header and the last piece of its frame and loses
/// the first piece, under which the old frame's first piece still lies.
///
/// In a ring of header version 3 the generation is adopted with the first
/// range as that earlier publication wrote it, though publications since
/// replaced it, and the second range new.
#[test]
fn a_torn_frame_over_an_older_frame_of_its_layout_is_not_adopted() {
    let (published, last, seen) = torn_over_an_older_frame(FrameRule::Digested);
    assert_eq!(
        seen,
        (published, [last; 2]),
        "a range of an earlier publication was adopted in place of the one published last"
    );
}

/// The file [`a_torn_frame_over_an_older_frame_of_its_layout_is_not_adopted`]
/// builds in a ring of `rule`: the generation before, the bytes it
/// published, and what the writer that opens the torn frame shows.
fn torn_over_an_older_frame(rule: FrameRule) -> (u64, u8, (u64, [u8; 2])) {
    let file = || {
        let mut f = run_file_with_ring(1 << 18, 61, 1 << 20);
        if rule != FrameRule::Digested {
            as_created_with(&mut f, rule);
        }
        f
    };
    // Where the first frame of each publication lies in the ring, found
    // on one file, then the same publications on another up to the one
    // whose frame lies where an earlier one lay.
    let publish = |f: &mut RunFile, round: u8| -> u64 {
        stage_two_checked(&mut f.w.engine, &f.store, f.region, 0x10 + round);
        f.publish();
        let (ring, frames) = newest_frames(&f.store, f.ring());
        let frame = frames.iter().find(|frame| !frame.is_marker()).unwrap();
        f.w.engine.checkpoint_all(&mut f.store.clone()).unwrap();
        ring.at(frame.at)
    };
    let mut f = file();
    let mut laid: Vec<u64> = Vec::new();
    let (rounds, under) = loop {
        let round = laid.len() as u8;
        let at = publish(&mut f, round);
        if let Some(before) = laid.iter().position(|old| *old == at) {
            break (round, before as u8);
        }
        laid.push(at);
        assert!(laid.len() < 200, "the ring never came round: {laid:?}");
    };
    assert!(under + 1 < rounds, "publications lie between the two");

    let mut f = file();
    for round in 0..rounds {
        assert_eq!(publish(&mut f, round), laid[usize::from(round)]);
    }
    let published = f.w.engine.published();
    let last = 0x10 + rounds - 1;
    stage_two_checked(&mut f.w.engine, &f.store, f.region, 0x10 + rounds);
    f.publish_into_a_crash();
    let [body, _, header] = pieces(&f.store, f.ring());
    assert_eq!(header.1, laid[usize::from(under)]);
    let whole = f.store.crashed_keeping(&|_| true);
    assert_eq!(two_checked(&f, &whole), (published + 1, [0x10 + rounds; 2]));
    let headless = f.store.crashed_keeping(&|index| index != header.0);
    assert_eq!(two_checked(&f, &headless), (published, [last; 2]));
    // The header and last piece over the first piece of the old frame.
    let torn = f.store.crashed_keeping(&|index| index != body.0);
    (published, last, two_checked(&f, &torn))
}

/// What a ring of header version 3 stays exposed to (issue #121, see
/// `docs/known-limitations.md`): the same two files, read by the rule of
/// that version, show a generation no `sync` published. The file keeps the
/// format the build that created it reads; only a ring created by this
/// build is protected.
#[test]
fn a_ring_of_version_3_stays_exposed_to_a_frame_mixed_from_pieces() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    let (published, seen) = mixed_from_two_writers(FrameRule::Chained);
    assert_eq!(seen, (published + 1, [0xA1, 0xB2]));
    let (published, last, seen) = torn_over_an_older_frame(FrameRule::Chained);
    assert_eq!(seen.0, published + 1);
    assert_ne!(seen.1, [last + 1; 2], "not the publication written last");
    assert_eq!(seen.1[1], last + 1);
}

// ---- every cut of a frame written in pieces, by one or two writers ----

/// Stages the two ranges of [`CHECKED`], each `value` repeated: ending in
/// its own CRC32 when `self_checked`, as keyed pages and checksummed cells
/// do, else `value` to its last byte.
fn stage_two(engine: &mut RingStore, store: &MemStore, region: u64, value: u8, checked: bool) {
    for (at, len) in CHECKED {
        let bytes = if checked {
            self_checked(value, len)
        } else {
            vec![value; len]
        };
        engine
            .stage(&mut store.clone(), region + at, &bytes)
            .unwrap();
    }
}

/// The crashes [`any_cut_of_frames_written_in_pieces_is_one_publication_or_none`]
/// tries of the writes pending in `store`: each write into the ring's frame
/// areas kept whole, lost, or cut to its first or its second half (a device
/// that makes some sectors of a write durable and not others); the other
/// pending writes all kept or all lost. `[i]` is the part of write `i` kept.
fn crash_cuts(store: &MemStore, ring: (u64, u64)) -> Vec<Vec<std::ops::Range<usize>>> {
    let ring = Ring::within(ring.0, ring.1, store).unwrap();
    let writes: Vec<(bool, usize)> = store
        .0
        .borrow()
        .since_sync
        .iter()
        .map(|(at, bytes)| {
            let in_frames = (0..ring.count as u64).any(|index| {
                let start = ring.at(index * ring.seg_area());
                (start..start + ring.seg_area()).contains(at)
            });
            (in_frames, bytes.len())
        })
        .collect();
    let frames = writes.iter().filter(|(frame, _)| *frame).count();
    assert!((1..=4).contains(&frames), "{frames} frame writes pending");
    let others: &[bool] = if frames == writes.len() {
        &[true]
    } else {
        &[false, true]
    };
    let mut cuts = Vec::new();
    for choice in 0..4u32.pow(frames as u32) {
        for &others in others {
            let mut nth = 0;
            cuts.push(
                writes
                    .iter()
                    .map(|&(frame, len)| {
                        if !frame {
                            return if others { 0..len } else { 0..0 };
                        }
                        let pick = choice / 4u32.pow(nth) % 4;
                        nth += 1;
                        match pick {
                            0 => 0..0,
                            1 => 0..len,
                            2 => 0..len / 2,
                            _ => len / 2..len,
                        }
                    })
                    .collect(),
            );
        }
    }
    cuts
}

/// A file with a 1 MiB ring whose frames follow `rule`, and, when
/// `over_older`, publications of the two ranges of [`CHECKED`] each put in
/// place, up to the one before the publication whose frame lies where the
/// frame of an earlier one lay: the next frame of that layout is written
/// over a frame of the same layout, already checkpointed. Returns the file
/// and the bytes its last publication staged (0 when none).
fn file_for_pieces(rule: FrameRule, self_checked: bool, over_older: bool) -> (RunFile, u8) {
    let file = || {
        let mut f = run_file_with_ring(1 << 18, 62, 1 << 20);
        if rule != FrameRule::Digested {
            as_created_with(&mut f, rule);
        }
        f
    };
    if !over_older {
        return (file(), 0);
    }
    let publish = |f: &mut RunFile, round: u8| -> u64 {
        stage_two(
            &mut f.w.engine,
            &f.store,
            f.region,
            0x10 + round,
            self_checked,
        );
        f.publish();
        let (ring, frames) = newest_frames(&f.store, f.ring());
        let frame = frames.iter().find(|frame| !frame.is_marker()).unwrap();
        f.w.engine.checkpoint_all(&mut f.store.clone()).unwrap();
        ring.at(frame.at)
    };
    let mut f = file();
    let mut laid: Vec<u64> = Vec::new();
    let rounds = loop {
        let round = laid.len() as u8;
        let at = publish(&mut f, round);
        if laid.contains(&at) {
            break round;
        }
        laid.push(at);
        assert!(laid.len() < 200, "the ring never came round");
    };
    let mut f = file();
    for round in 0..rounds {
        publish(&mut f, round);
    }
    (f, 0x10 + rounds - 1)
}

/// The writes pending in `store` that land in the ring's frame areas, as
/// they were written: `(offset, bytes)`.
fn pending_in_frames(store: &MemStore, ring: (u64, u64)) -> Vec<(u64, Vec<u8>)> {
    let ring = Ring::within(ring.0, ring.1, store).unwrap();
    store
        .0
        .borrow()
        .since_sync
        .iter()
        .filter(|(at, _)| {
            (0..ring.count as u64).any(|index| {
                let start = ring.at(index * ring.seg_area());
                (start..start + ring.seg_area()).contains(at)
            })
        })
        .cloned()
        .collect()
}

/// Whether `store` holds every byte of `writes` as written.
fn holds(store: &MemStore, writes: &[(u64, Vec<u8>)]) -> bool {
    let shared = store.0.borrow();
    writes
        .iter()
        .all(|(at, bytes)| &shared.bytes[*at as usize..*at as usize + bytes.len()] == bytes)
}

/// What a writer's recovery of `store` shows of the ranges of [`CHECKED`],
/// read the way it reads the ring: the generations the scan from the ring
/// header's tail adopts, whose entries lie over the bytes in place. Equal to
/// [`two_checked`] for these files (no frame of checks, so nothing a
/// recovery could reject), without the buffers a writer allocates when it
/// opens; the enumeration below checks the two agree on a share of its
/// cuts.
fn scanned_two(f: &RunFile, store: &MemStore, scratch: &mut [u8]) -> (u64, [u8; 2]) {
    let ring = Ring::within(f.ring().0, f.ring().1, store).unwrap();
    let header = ring.read_header(store).unwrap();
    let mut seen = [0u8; 2];
    for (index, (at, _)) in CHECKED.iter().enumerate() {
        store
            .read_at(f.region + at, &mut seen[index..=index])
            .unwrap();
    }
    let region = f.region;
    let end = wal::scan(
        &mut store.clone(),
        ring,
        header.rule,
        header.tail,
        header.checkpointed + 1,
        u64::MAX,
        scratch,
        &mut |source, event| {
            if let wal::ScanEvent::Entry(_, entry) = event
                && let Some(index) = CHECKED
                    .iter()
                    .position(|(at, _)| region + at == entry.target)
            {
                source.read_at(entry.at, &mut seen[index..=index])?;
            }
            Ok(())
        },
    )
    .unwrap();
    (end.published.max(header.checkpointed), seen)
}

/// Makes `work` the file `base` leaves after a crash that keeps `cut`, as
/// [`MemStore::crashed_cutting`] does, by rewriting only the bytes the
/// pending writes of `base` touch: `work` holds `base`'s durable bytes
/// everywhere else.
fn cut_into(work: &MemStore, base: &MemStore, cut: &[std::ops::Range<usize>]) {
    let base = base.0.borrow();
    let mut work = work.0.borrow_mut();
    for (at, bytes) in &base.since_sync {
        let at = *at as usize;
        let end = at + bytes.len();
        work.bytes[at..end].copy_from_slice(&base.durable[at..end]);
    }
    for ((at, bytes), kept) in base.since_sync.iter().zip(cut) {
        let at = *at as usize;
        work.bytes[at + kept.start..at + kept.end].copy_from_slice(&bytes[kept.clone()]);
    }
}

/// What a ring rule lets through, over every cut [`crash_cuts`] tries: the
/// crashes of writer 1's publication of a frame larger than the 64 KiB
/// buffer (written in pieces, its header last), and for each crash that
/// kept writer 1's other writes and showed the state before, the crashes of
/// writer 2's publication of the same layout at the same place. A recovery
/// may show the state before, or the publication of one writer when the
/// ring holds every byte of that writer's frames as it wrote them (some of
/// them may have come from the other writer's identical bytes: a header of
/// the same generation, length and count). `(cuts tried, recoveries that
/// showed anything else)`. Writer 1's crashes are each recovered by a
/// writer's open; writer 2's by the scan a recovery makes, and one in 16 by
/// a writer's open too.
fn cuts_of_frames_in_pieces(
    rule: FrameRule,
    self_checked: bool,
    over_older: bool,
) -> (usize, usize) {
    let (f, last) = file_for_pieces(rule, self_checked, over_older);
    let published = f.w.engine.published();
    let old = (published, [last; 2]);
    let mut one = f.reopened(&f.store);
    stage_two(&mut one, &f.store, f.region, 0xA1, self_checked);
    f.store.fail_sync_in(1);
    assert!(one.publish(&mut f.store.clone()).is_err());
    drop(one);
    // The frame is written in pieces: its first 64 KiB after the header,
    // the rest with its check, then its header.
    let [body, _, header] = pieces(&f.store, f.ring());
    assert_eq!((body.2, header.2), (64 * 1024, FRAME_HEADER as usize));
    let ones = pending_in_frames(&f.store, f.ring());
    let in_frames = |at: u64| ones.iter().any(|(start, _)| *start == at);
    let (mut tried, mut unsound) = (0usize, 0usize);
    let sound = |seen: (u64, [u8; 2]), store: &MemStore, twos: &[(u64, Vec<u8>)]| {
        seen == old
            || (seen == (published + 1, [0xA1; 2]) && holds(store, &ones))
            || (seen == (published + 1, [0xB2; 2]) && holds(store, twos))
    };
    let mut scratch = vec![0u8; wal::SCAN_BUFFER];
    let mut opened = 0usize;
    for cut in crash_cuts(&f.store, f.ring()) {
        let crashed = f.store.crashed_cutting(&|index, _| cut[index].clone());
        let seen = two_checked(&f, &crashed);
        assert_eq!(scanned_two(&f, &crashed, &mut scratch), seen, "the scan");
        tried += 1;
        if !sound(seen, &crashed, &[]) {
            unsound += 1;
            continue;
        }
        // Writer 2 after a crash that showed the state before and kept
        // writer 1's other writes: the frame writes are what differ
        // between such crashes.
        let others_kept = f
            .store
            .0
            .borrow()
            .since_sync
            .iter()
            .zip(&cut)
            .all(|((at, bytes), kept)| in_frames(*at) || kept.len() == bytes.len());
        if seen != old || !others_kept {
            continue;
        }
        let mut two = f.reopened(&crashed);
        assert_eq!(two.published(), published);
        stage_two(&mut two, &crashed, f.region, 0xB2, self_checked);
        crashed.fail_sync_in(1);
        assert!(two.publish(&mut crashed.clone()).is_err());
        drop(two);
        let twos = pending_in_frames(&crashed, f.ring());
        let work = crashed.crashed_keeping(&|_| false);
        for cut in crash_cuts(&crashed, f.ring()) {
            cut_into(&work, &crashed, &cut);
            let seen = scanned_two(&f, &work, &mut scratch);
            if tried % 16 == 0 {
                let again = crashed.crashed_cutting(&|index, _| cut[index].clone());
                assert!(again.0.borrow().bytes == work.0.borrow().bytes);
                assert_eq!(two_checked(&f, &again), seen, "a writer's recovery");
                opened += 1;
            }
            tried += 1;
            unsound += usize::from(!sound(seen, &work, &twos));
        }
    }
    assert!(opened * 20 > tried - 64, "{opened} of {tried} opened");
    (tried, unsound)
}

/// Every cut [`crash_cuts`] tries of a frame written in pieces, by one
/// writer and then by a second writer over what the first left: a recovery
/// in a ring this build creates shows the state before, or the whole
/// publication of one writer when the ring holds every byte of that
/// writer's frames, never anything else. In a ring of header version 3 the
/// same enumeration finds none of the states of issue #121 when the ranges
/// do not end in their own CRC32. When they do it finds some, which
/// `a_ring_of_version_3_stays_exposed_to_a_frame_mixed_from_pieces` shows
/// state by state, so the enumeration is not run again for them.
fn assert_any_cut_is_one_publication_or_none(self_checked: bool, over_older: bool) {
    let (tried, unsound) = cuts_of_frames_in_pieces(FrameRule::Digested, self_checked, over_older);
    assert!(tried >= 4000, "{tried} cuts tried");
    assert_eq!(
        unsound, 0,
        "self-checked {self_checked}, over an older frame {over_older}: \
         {unsound} of {tried} recoveries showed what no writer published"
    );
    if self_checked {
        return;
    }
    let (tried, unsound) = cuts_of_frames_in_pieces(FrameRule::Chained, self_checked, over_older);
    assert_eq!(
        unsound, 0,
        "version 3, over an older frame {over_older}: {unsound} of {tried}"
    );
}

/// In a fresh ring, ranges that end in their own CRC32 (keyed pages,
/// checksummed cells).
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn any_cut_of_a_frame_of_self_checked_ranges_is_one_publication_or_none() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    assert_any_cut_is_one_publication_or_none(true, false);
}

/// In a fresh ring, ranges that do not check themselves.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn any_cut_of_a_frame_of_plain_ranges_is_one_publication_or_none() {
    assert_any_cut_is_one_publication_or_none(false, false);
}

/// Over an older, checkpointed frame of the same layout: the pieces a cut
/// loses show that frame's pieces. Ranges that end in their own CRC32.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn any_cut_over_an_older_frame_of_self_checked_ranges_is_one_publication_or_none() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    assert_any_cut_is_one_publication_or_none(true, true);
}

/// Over an older, checkpointed frame of the same layout, ranges that do
/// not check themselves.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn any_cut_over_an_older_frame_of_plain_ranges_is_one_publication_or_none() {
    assert_any_cut_is_one_publication_or_none(false, true);
}

/// Issue #121, what the digest leaves. The first writer's publication is
/// torn: its frame reaches the file but for its header. The open after the
/// crash shows the generation before, and the frame's body and check stay in
/// the ring. The second writer stages ranges of the same lengths at the same
/// places, so its frame header is byte for byte the one the first writer
/// lost, and its crash keeps that header and nothing else. A frame of the
/// first writer, whole, would then be in the ring, and the next open would
/// show a publication no `sync` published. A writer's open clears the free
/// ring space and pays a barrier before it stages anything, so the first
/// writer's frame is gone before the second writer's header can complete it.
#[test]
fn a_torn_publication_is_not_completed_by_the_next_writers_frame_header() {
    let f = run_file_with_ring(1 << 18, 62, 1 << 20);
    let published = f.w.engine.published();
    let mut one = f.reopened(&f.store);
    stage_two_checked(&mut one, &f.store, f.region, 0xA1);
    f.store.fail_sync_in(1);
    assert!(one.publish(&mut f.store.clone()).is_err());
    let [_, _, header] = pieces(&f.store, f.ring());
    let first = f.store.crashed_keeping(&|index| index != header.0);

    let mut two = f.reopened(&first);
    stage_two_checked(&mut two, &first, f.region, 0xB2);
    first.fail_sync_in(1);
    assert!(two.publish(&mut first.clone()).is_err());
    let again = pieces(&first, f.ring());
    assert_eq!(
        again[2].1, header.1,
        "the second header lies where the first did"
    );
    let shared = first.0.borrow();
    let lost = &f.store.0.borrow().since_sync[header.0].1;
    assert_eq!(
        &shared.since_sync[again[2].0].1, lost,
        "the second writer's header is the one the first writer lost"
    );
    drop(shared);
    let kept = first.crashed_keeping(&|index| index == again[2].0);
    assert_eq!(
        two_checked(&f, &kept),
        (published, [0, 0]),
        "a publication torn by a crash was completed by the next writer's frame header"
    );
}

// ---- frames that end exactly at the end of the ring ----

/// Where the ring's header says the next frame goes.
fn ring_head(f: &RunFile) -> u64 {
    f.w.engine.ring.read_header(&f.store).unwrap().head
}

/// Publishes one range of `frame - 52` bytes of `value`: a generation of
/// one commit frame `frame` bytes long (header, entry header, session
/// number and check take 52).
fn publish_frame(f: &mut RunFile, frame: u64, value: u8) {
    let before = ring_head(f);
    f.w.engine
        .stage(
            &mut f.store.clone(),
            f.region + WIDE_AT,
            &vec![value; (frame - 52) as usize],
        )
        .unwrap();
    f.w.engine.publish(&mut f.store.clone()).unwrap();
    let area = f.w.engine.ring.area();
    assert_eq!(
        ring_head(f),
        (before + frame) % area,
        "the frame is not {frame} bytes at the cursor"
    );
}

/// A file whose ring keeps frames from an offset past its start up to
/// `left` bytes before its end: the next frame of `left` bytes ends where
/// the ring ends. Returns the value the last publication staged.
fn ring_filled_to(id: u8, left: u64) -> (RunFile, u8) {
    let mut f = run_file(1 << 17, id);
    f.w.engine.set_max_segments(1);
    let area = f.w.engine.ring.area();
    // The frames kept begin past the ring's start: a frame may then take
    // the ring's last byte.
    publish_frame(&mut f, 4000, 1);
    f.w.engine.checkpoint_all(&mut f.store.clone()).unwrap();
    let header = f.w.engine.ring.read_header(&f.store).unwrap();
    assert!(header.tail > 0 && header.tail == header.head, "{header:?}");
    let mut value = 1;
    loop {
        let room = area - ring_head(&f) - left;
        if room == 0 {
            break;
        }
        value += 1;
        publish_frame(&mut f, if room > 12_000 { 4000 } else { room }, value);
    }
    assert_eq!(f.w.engine.stats.segments, 0);
    (f, value)
}

/// The first byte of the range [`publish_frame`] stages, as a writer that
/// opens `store` and a reader of it show it, with the generation.
fn frame_value(f: &RunFile, store: &MemStore) -> (u64, u8, u8) {
    let engine = f.reopened(store);
    let mut mine = [0u8; 1];
    engine.read(store, f.region + WIDE_AT, &mut mine).unwrap();
    let mut reader = crate::matrix_tiles::view::RingReader::open(store, f.ring()).unwrap();
    let mut seen = [0u8; 1];
    reader.read(store, f.region + WIDE_AT, &mut seen).unwrap();
    assert_eq!(reader.snapshot(), engine.published());
    (engine.published(), mine[0], seen[0])
}

/// The pending writes of `f` that are ring frames, as `(ring offset, length)`.
fn pending_ring_frames(f: &RunFile) -> Vec<(u64, u64)> {
    let ring_at = f.w.engine.ring.at(0);
    pending_frames(&f.store)
        .iter()
        .map(|(_, at, len)| (*at - ring_at, *len as u64))
        .collect()
}

/// The pending writes of `f` but the one at `at`, as a crash may leave them.
fn crashed_without_write_at(f: &RunFile, at: u64) -> MemStore {
    let pending: Vec<u64> = f
        .store
        .0
        .borrow()
        .since_sync
        .iter()
        .map(|(at, _)| *at)
        .collect();
    assert!(pending.contains(&at));
    f.store.crashed_keeping(&|index| pending[index] != at)
}

/// A commit frame that ends on the ring's last byte (the empty commit
/// frame a publication writes after its frame of checks): the header names
/// the ring's start as the place of the next frame, a recovery with or
/// without that header finds the publication, and the publications after
/// it go on from the start.
#[test]
fn a_commit_frame_that_ends_at_the_end_of_the_ring_is_followed_from_its_start() {
    // A frame of one range of 500 bytes (552), a frame of one check (56)
    // and an empty commit frame (40).
    let filled = || ring_filled_to(60, 552 + 56 + 40);
    let direct_and_staged = |f: &mut RunFile, value: u8| {
        assert!(
            f.w.engine
                .write_unreferenced(&mut f.store.clone(), f.page + 16, &[0xAB; 4080])
                .unwrap()
        );
        f.w.engine
            .stage(&mut f.store.clone(), f.region + WIDE_AT, &[value; 500])
            .unwrap();
    };
    let (mut f, value) = filled();
    let area = f.w.engine.ring.area();
    let published = f.w.engine.published();
    direct_and_staged(&mut f, value + 1);
    // The header does not reach the disk: the frames are the publication.
    f.publish_into_a_crash();
    assert_eq!(
        pending_ring_frames(&f),
        [(area - 648, 552), (area - 96, 56), (area - 40, 40)],
        "the commit frame does not end where the ring ends"
    );
    let crashed = f.store.crashed_keeping(&|_| true);
    assert_eq!(
        frame_value(&f, &crashed),
        (published + 1, value + 1, value + 1)
    );
    let mut page = [0u8; 4080];
    crashed.read_at(f.page + 16, &mut page).unwrap();
    assert_eq!(page, [0xAB; 4080]);
    // Without the page's bytes the checks fail: not adopted.
    let torn = crashed_without_write_at(&f, f.page + 16);
    assert_eq!(frame_value(&f, &torn), (published, value, value));

    // The same publication, whole.
    let (mut f, value) = filled();
    let frames = f.w.engine.stats.frames;
    direct_and_staged(&mut f, value + 1);
    f.w.engine.publish(&mut f.store.clone()).unwrap();
    assert_eq!(ring_head(&f), 0);
    assert_eq!(f.w.engine.stats.frames, frames + 3, "a wrap marker");
    let whole = f.store.crashed_keeping(&|_| true);
    assert_eq!(
        frame_value(&f, &whole),
        (published + 1, value + 1, value + 1)
    );
    // The next ones start at the ring's start, for this writer and for one
    // that opened the file.
    publish_frame(&mut f, 2000, value + 2);
    assert_eq!(ring_head(&f), 2000);
    assert_eq!(
        frame_value(&f, &f.store),
        (published + 2, value + 2, value + 2)
    );
    let mut second = f.reopened(&whole);
    second
        .stage(&mut whole.clone(), f.region + WIDE_AT, &[0xEE; 3000])
        .unwrap();
    second.publish(&mut whole.clone()).unwrap();
    drop(second);
    assert_eq!(frame_value(&f, &whole), (published + 2, 0xEE, 0xEE));
}

/// A frame of checks that ends on the ring's last byte: the commit frame
/// after it is at the ring's start, and a recovery that must verify the
/// checks (the header lost) finds both.
#[test]
fn a_frame_of_checks_that_ends_at_the_end_of_the_ring_is_followed_by_its_commit_frame() {
    // A frame of one range of 500 bytes (552), then one check: a frame of
    // 56 bytes.
    let (mut f, value) = ring_filled_to(61, 552 + 56);
    let area = f.w.engine.ring.area();
    let published = f.w.engine.published();
    let checked = f.w.engine.stats.checked_publications;
    assert!(
        f.w.engine
            .write_unreferenced(&mut f.store.clone(), f.page + 16, &[0xAB; 4080])
            .unwrap()
    );
    f.w.engine
        .stage(&mut f.store.clone(), f.region + WIDE_AT, &[value + 1; 500])
        .unwrap();
    // The publication's one barrier fails: every write is pending.
    f.publish_into_a_crash();
    assert_eq!(f.w.engine.stats.checked_publications, checked + 1);
    assert_eq!(
        pending_ring_frames(&f),
        [(area - 608, 552), (area - 56, 56), (0, 40)],
        "the staged range, the checks at the ring's end, the commit frame at its start"
    );
    let crashed = f.store.crashed_keeping(&|_| true);
    assert_eq!(
        frame_value(&f, &crashed),
        (published + 1, value + 1, value + 1)
    );
    let mut page = [0u8; 4080];
    crashed.read_at(f.page + 16, &mut page).unwrap();
    assert_eq!(page, [0xAB; 4080]);
    // Without the page's bytes the checks fail and the publication is not
    // adopted.
    let torn = crashed_without_write_at(&f, f.page + 16);
    assert_eq!(frame_value(&f, &torn), (published, value, value));
    // The writer that adopted it goes on from the frame at the start.
    let mut second = f.reopened(&crashed);
    second
        .stage(&mut crashed.clone(), f.region + WIDE_AT, &[0xEE; 3000])
        .unwrap();
    second.publish(&mut crashed.clone()).unwrap();
    drop(second);
    assert_eq!(frame_value(&f, &crashed), (published + 2, 0xEE, 0xEE));
}

/// The commit frame of a publication held in an index, ending on the ring's
/// last byte.
#[test]
fn an_index_frame_that_ends_at_the_end_of_the_ring_is_followed_from_its_start() {
    let (mut f, value) = ring_filled_to(62, crate::matrix_tiles::wal::INDEX_FRAME_LEN);
    let area = f.w.engine.ring.area();
    let published = f.w.engine.published();
    let indexed = f.w.engine.stats.indexed;
    // One range larger than any frame goes to an index.
    f.w.engine
        .stage(
            &mut f.store.clone(),
            f.region + WIDE_AT,
            &vec![value + 1; 20_000],
        )
        .unwrap();
    assert_eq!(f.w.engine.stats.indexed, indexed + 1);
    f.w.engine.publish(&mut f.store.clone()).unwrap();
    let header = f.w.engine.ring.read_header(&f.store).unwrap();
    assert_eq!(
        (header.tail, header.head),
        (area - crate::matrix_tiles::wal::INDEX_FRAME_LEN, 0),
        "the index frame is not the ring's last bytes"
    );
    let whole = f.store.crashed_keeping(&|_| true);
    assert_eq!(
        frame_value(&f, &whole),
        (published + 1, value + 1, value + 1)
    );
    // Every byte of the range, through a reader.
    let mut reader = crate::matrix_tiles::view::RingReader::open(&whole, f.ring()).unwrap();
    let mut bytes = vec![0u8; 20_000];
    reader.read(&whole, f.region + WIDE_AT, &mut bytes).unwrap();
    assert!(bytes.iter().all(|byte| *byte == value + 1));
    // The next publication is at the ring's start.
    publish_frame(&mut f, 2000, value + 2);
    assert_eq!(ring_head(&f), 2000);
    assert_eq!(
        frame_value(&f, &f.store),
        (published + 2, value + 2, value + 2)
    );
    let mut bytes = vec![0u8; 20_000];
    f.w.engine
        .read(&f.store, f.region + WIDE_AT, &mut bytes)
        .unwrap();
    assert!(bytes[..1948].iter().all(|byte| *byte == value + 2));
    assert!(bytes[1948..].iter().all(|byte| *byte == value + 1));
}

// ---- frames no writer writes, with checksums that agree ----

/// A copy of `store` in which each frame of the newest generation went
/// through `edit`, and the check of the first frame it changed and of every
/// frame after it is the one a writer that wrote those bytes stores.
fn with_edited_frames(
    store: &MemStore,
    ring: (u64, u64),
    edit: &dyn Fn(&Found, &mut Vec<u8>) -> bool,
) -> MemStore {
    let (ring, frames) = newest_frames(store, ring);
    let rule = rule_of(store, ring);
    let crafted = store.crashed_keeping(&|_| true);
    let mut link = None;
    let mut changed = false;
    for frame in &frames {
        let mut bytes = frame.bytes(store, ring);
        changed |= edit(frame, &mut bytes);
        if changed {
            let crc = check_after(rule, link, &bytes);
            let end = bytes.len();
            bytes[end - 4..].copy_from_slice(&crc.to_le_bytes());
            let at = ring.at(frame.at) as usize;
            crafted.0.borrow_mut().bytes[at..at + end].copy_from_slice(&bytes);
        }
        let end = bytes.len();
        link = rule.link(u32::from_le_bytes(bytes[end - 4..].try_into().unwrap()));
    }
    assert!(changed, "no frame was edited: {frames:?}");
    let bytes = crafted.0.borrow().bytes.clone();
    crafted.0.borrow_mut().durable = bytes;
    crafted
}

fn set_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// Asserts what a reader and the writer that opens the file show of the
/// newest generation of `f` (published, staging `value` at the place
/// [`publish_frame`] and [`stage_wide`] stage first) once `edit` changed
/// its frames: the generation with the frames made again as they were, the
/// generation before (which staged `before` there) with `edit`.
fn assert_edited_frames_are_not_adopted(
    f: &RunFile,
    (before, value): (u8, u8),
    shape: &str,
    edit: &dyn Fn(&Found, &mut Vec<u8>) -> bool,
) {
    let published = f.w.engine.published();
    let same = with_edited_frames(&f.store, f.ring(), &|_, _| true);
    assert_eq!(reader_sees(f, &same), (published, value), "{shape}");
    assert_eq!(writer_sees(f, &same), (published, value), "{shape}");
    let crafted = with_edited_frames(&f.store, f.ring(), edit);
    assert_eq!(reader_sees(f, &crafted), (published - 1, before), "{shape}");
    assert_eq!(writer_sees(f, &crafted), (published - 1, before), "{shape}");
    // Nothing of it was put in place.
    let mut in_place = [0u8; 1];
    crafted
        .read_at(f.region + STAGED_AT, &mut in_place)
        .unwrap();
    assert_ne!(in_place[0], value, "{shape}");
}

/// A frame of checks is only that: one that also claims to commit, or
/// whose check names bytes past the end of the file, is no frame, whatever
/// its checksum says.
#[test]
fn a_frame_of_checks_of_another_shape_is_not_adopted() {
    let mut f = run_file(1 << 16, 63);
    assert!(
        f.w.engine
            .write_unreferenced(&mut f.store.clone(), f.page + 16, &[0xAB; 4080])
            .unwrap()
    );
    stage_wide(&mut f, 0xE7);
    let checked = f.w.engine.stats.checked_publications;
    f.publish();
    assert_eq!(f.w.engine.stats.checked_publications, checked + 1);
    let len = f.store.len();
    let header = FRAME_HEADER as usize;
    let is_checks = |frame: &Found| frame.flags & wal::FRAME_CHECKS != 0;
    assert_edited_frames_are_not_adopted(&f, (0, 0xE7), "checks and commit", &|frame, bytes| {
        if is_checks(frame) {
            set_u32(bytes, 4, wal::FRAME_CHECKS | FRAME_COMMIT);
        }
        is_checks(frame)
    });
    assert_edited_frames_are_not_adopted(&f, (0, 0xE7), "checks and index", &|frame, bytes| {
        if is_checks(frame) {
            set_u32(bytes, 4, wal::FRAME_CHECKS | wal::FRAME_INDEX);
        }
        is_checks(frame)
    });
    // A check of no bytes holds wherever it is aimed: only its place tells.
    for target in [len + 1, u64::MAX] {
        assert_edited_frames_are_not_adopted(
            &f,
            (0, 0xE7),
            "a check past the end of the file",
            &|frame, bytes| {
                if is_checks(frame) {
                    bytes[header..header + 8].copy_from_slice(&target.to_le_bytes());
                    set_u32(bytes, header + 8, 0);
                    set_u32(bytes, header + 12, 0);
                }
                is_checks(frame)
            },
        );
    }
    // The same check of no bytes at the end of the file is one.
    let inside = with_edited_frames(&f.store, f.ring(), &|frame, bytes| {
        if is_checks(frame) {
            bytes[header..header + 8].copy_from_slice(&len.to_le_bytes());
            set_u32(bytes, header + 8, 0);
            set_u32(bytes, header + 12, 0);
        }
        is_checks(frame)
    });
    assert_eq!(
        writer_sees(&f, &inside),
        (f.w.engine.published(), 0xE7),
        "a check that ends where the file ends"
    );
}

/// A wrap marker holds nothing and is nothing else.
#[test]
fn a_wrap_marker_of_another_shape_is_not_adopted() {
    // 56 bytes left: the frame of the next publication goes to the ring's
    // start, after a marker.
    let (mut f, value) = ring_filled_to(64, 56);
    f.w.engine
        .stage(&mut f.store.clone(), f.region + WIDE_AT, &[value + 1; 500])
        .unwrap();
    f.publish();
    let (_, frames) = newest_frames(&f.store, f.ring());
    assert!(frames[0].is_marker(), "{frames:?}");
    let values = (value, value + 1);
    assert_edited_frames_are_not_adopted(&f, values, "a marker with entries", &|frame, bytes| {
        if frame.is_marker() {
            set_u32(bytes, 20, 1);
        }
        frame.is_marker()
    });
    for flags in [FRAME_COMMIT, wal::FRAME_INDEX, wal::FRAME_CHECKS] {
        assert_edited_frames_are_not_adopted(
            &f,
            values,
            "a marker that is another frame too",
            &|frame, bytes| {
                if frame.is_marker() {
                    set_u32(bytes, 4, FRAME_WRAP | flags);
                }
                frame.is_marker()
            },
        );
    }
}

/// The commit frame of an index is the index's root and nothing more.
#[test]
fn an_index_frame_of_another_shape_is_not_adopted() {
    let mut f = run_file(1 << 16, 65);
    publish_frame(&mut f, 1000, 0x11);
    f.w.engine
        .stage(&mut f.store.clone(), f.region + WIDE_AT, &[0x22; 20_000])
        .unwrap();
    f.publish();
    let (_, frames) = newest_frames(&f.store, f.ring());
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_ne!(frames[0].flags & wal::FRAME_INDEX, 0);
    type Edit = fn(&mut Vec<u8>);
    let edits: [(&str, Edit); 6] = [
        ("an index frame with entries", |bytes| set_u32(bytes, 20, 1)),
        ("an index frame eight bytes longer", |bytes| {
            let len = bytes.len() as u32 + 8;
            set_u32(bytes, 16, len);
            bytes.extend([0; 8]);
        }),
        ("an index frame eight bytes shorter", |bytes| {
            let len = bytes.len() as u32 - 8;
            set_u32(bytes, 16, len);
            bytes.truncate(len as usize);
        }),
        ("a root with a reserved field set", |bytes| {
            bytes[FRAME_HEADER as usize + 12] = 1
        }),
        ("a root higher than an index grows", |bytes| {
            set_u32(bytes, FRAME_HEADER as usize + 8, wal::MAX_INDEX_HEIGHT + 1)
        }),
        ("a root at no offset of a file", |bytes| {
            bytes[FRAME_HEADER as usize + 7] = 0x80
        }),
    ];
    for (shape, edit) in edits {
        assert_edited_frames_are_not_adopted(&f, (0x11, 0x22), shape, &|_, bytes| {
            edit(bytes);
            true
        });
    }
}
