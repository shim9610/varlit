//! The in-place storage engine of the single writer: stages byte ranges,
//! publishes them through the write-ahead ring, checkpoints them into place
//! when the ring needs room, and places records in overflow space. It knows
//! nothing of what the bytes mean: a matrix ([`super::writer::TileWriter`])
//! and keyed storage both own one.
//!
//! Every byte staged goes from the caller's buffer straight to the file: into
//! a record nothing published points at yet, into a ring frame, or, for a
//! publication too large for the ring, into overflow space recorded by an
//! on-disk index. The writer's memory is allocated when it is opened (the
//! overlay, the index page cache, two scan and copy buffers, the table of where
//! published generations end) and never grows:
//! staging, publishing and checkpointing allocate nothing.

use std::sync::Mutex;

use super::RecordKind;
use super::index::{self, Building, Io, PAGE, PageCache};
use super::store::{TileSource, TileStore};
use super::view::{Layers, MAX_INDEXES, OverlayEntry, scan_buffer};
use super::wal::{
    self, ENTRY_HEADER, FRAME_COMMIT, FRAME_HEADER, FRAME_MIN, FRAME_WRAP, FRAMES_AT, FramePlan,
    INDEX_FRAME_LEN, MIN_RING, Ring, RingHeader, RunStep, ScanEvent, frame_header,
};
use crate::{Error, Result};

/// Writes of ranges into place go through one buffer of this size: adjacent
/// ranges become one positional write. Between checkpoints the same buffer
/// holds the open frame's bytes not yet written, so a frame goes out in as
/// few writes as fit.
pub(crate) const COALESCE_BYTES: usize = 64 * 1024;

/// Direct writes one publication records as checks; past them it pays the
/// barrier before its commit frame instead.
const MAX_CHECKS: usize = 256;

/// Counters of one ring writer since it was opened. Hidden: for this
/// repository's tests and tools ([`crate::__private`]), not part of the API.
/// Runs of adjacent direct writes one generation keeps growing at a time.
/// A region appended to needs one: when its writes stop being adjacent (the
/// next region record, whose framing lies between), the earlier run is
/// complete. The first user is one shared log region; four leaves room for
/// a few regions appended to in turn. A run past this bound takes the place
/// of the one extended least recently, which stays in the publication as a
/// check of the bytes it had and grows no more: the bound limits how many
/// runs grow, never what is written. An open run is an index and a CRC
/// state, 24 bytes on a 64-bit host, held inline in the store.
const MAX_OPEN_RUNS: usize = 4;

/// The most bytes one publication puts under running checks. Past it the
/// publication pays the barrier before its commit frame instead, as it does
/// for any direct write it cannot check: nothing is refused.
///
/// A recovery that finds the newest publication unconfirmed reads every
/// checked byte back, 4 KiB at a time, before the writer opens. This bound
/// is what that read costs at most for runs: 32 MiB is a third of a second
/// at 100 MiB/s, the sequential speed of a slow disk, and about 8,000 reads.
/// A publication that writes more than this spends longer writing its
/// bytes than the barrier it then pays. The single direct writes of a
/// publication (keyed pages) are not counted: they are at most
/// [`MAX_CHECKS`] writes.
pub(crate) const RUN_READ_BACK_LIMIT: u64 = 32 * 1024 * 1024;

/// A run of adjacent direct writes still growing: which entry of
/// [`RingStore::checks`] names its start and its length so far, and the
/// CRC32 state of the bytes written to it so far.
struct OpenRun {
    check: usize,
    hasher: crc32fast::Hasher,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriterStats {
    /// Durability barriers (`fdatasync` or the platform's equivalent).
    pub barriers: u64,
    /// Publications whose direct writes a frame of checks covered instead of
    /// a barrier before the commit frame.
    pub checked_publications: u64,
    /// Checkpoints of every kind; `lazy_checkpoints` of them settled on the
    /// barriers of later publications, the rest paid two barriers of their
    /// own.
    pub checkpoints: u64,
    pub lazy_checkpoints: u64,
    pub frames: u64,
    pub in_place_writes: u64,
    /// Overflow regions taken: reused ones and appended ones.
    pub overflow_reused: u64,
    pub overflow_appended: u64,
    /// Keyed heap pages placed in free overflow space instead of appended.
    pub carved: u64,
    /// Publications that streamed past the ring into an index.
    pub indexed: u64,
    /// Segments the ring grew by.
    pub segments: u64,
}

/// The header at the start of every overflow region's payload.
///
/// | Bytes | Field |
/// | --- | --- |
/// | 0..4 | magic `b"VOVF"` |
/// | 4..8 | zero |
/// | 8..16 | payload offset of the region appended before this one, `0` for none |
/// | 16..24 | payload length of this region, header included |
/// | 24..32 | bytes at the end of the region given to keyed heap pages |
/// | 32..36 | CRC32 of bytes 0..32 |
/// | 36..40 | zero |
///
/// The first two fields never change. The carved count changes through the
/// ring, with the publication whose directory first points into the space.
pub(crate) const OVERFLOW_HEADER: u64 = 40;
const OVERFLOW_MAGIC: &[u8; 4] = b"VOVF";
/// Overflow regions a writer keeps track of; regions past this are left
/// alone (they cost space, never correctness).
const MAX_REGIONS: usize = 64;
/// Regions are whole multiples of this, and at least this long.
const REGION_UNIT: u64 = 1 << 20;

fn encode_overflow_header(next: u64, len: u64, carved: u64) -> [u8; 40] {
    let mut out = [0u8; 40];
    out[..4].copy_from_slice(OVERFLOW_MAGIC);
    out[8..16].copy_from_slice(&next.to_le_bytes());
    out[16..24].copy_from_slice(&len.to_le_bytes());
    out[24..32].copy_from_slice(&carved.to_le_bytes());
    let crc = crc32fast::hash(&out[..32]);
    out[32..36].copy_from_slice(&crc.to_le_bytes());
    out
}

/// `(next, len, carved)` of a well-formed header.
fn decode_overflow_header(bytes: &[u8; 40]) -> Option<(u64, u64, u64)> {
    let field = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight"));
    let crc = u32::from_le_bytes(bytes[32..36].try_into().expect("four"));
    if &bytes[..4] != OVERFLOW_MAGIC || crc32fast::hash(&bytes[..32]) != crc {
        return None;
    }
    let (next, len, carved) = (field(8), field(16), field(24));
    (len >= OVERFLOW_HEADER && carved <= len - OVERFLOW_HEADER && carved % 8 == 0)
        .then_some((next, len, carved))
}

/// Zeros, written from here instead of from a buffer.
pub(crate) static ZEROS: [u8; 64 * 1024] = [0; 64 * 1024];

/// An overflow record: where its payload is, how long it is, the newest
/// generation whose index data it holds, and how many bytes at its end hold
/// keyed heap pages. Once that generation is checkpointed and reclaimed no
/// reader can need its data: a later large publication writes over it, and a
/// new heap page that fits is placed at the end of the free space instead of
/// being appended.
#[derive(Clone, Copy, Debug, Default)]
struct OverflowRegion {
    at: u64,
    len: u64,
    generation: u64,
    carved: u64,
    /// `carved` as of the last publication: space carved since is fresh.
    carved_published: u64,
    /// The region appended before this one, as its header records.
    next: u64,
}

impl OverflowRegion {
    /// Bytes between the header and the carved space.
    const fn free_room(&self) -> u64 {
        self.len - OVERFLOW_HEADER - self.carved
    }
}

/// Overflow space: the regions, newest first, and where the open
/// generation writes next.
struct Space {
    regions: [OverflowRegion; MAX_REGIONS],
    count: usize,
    /// The newest region as this writer sees it: the head of the list the
    /// metadata record points at, staged or published.
    head: u64,
    /// A region was appended whose place at the head is not staged yet.
    head_moved: bool,
    /// The region the open generation fills and the bytes it has used.
    filling: Option<(u64, u64)>,
    /// Bytes the open generation has put in overflow space.
    streamed: u64,
    /// The end of the furthest matrix record appended: what a frame the
    /// writer writes may point into.
    requires: u64,
    reused: u64,
    appended: u64,
}

impl Space {
    fn new() -> Self {
        Self {
            regions: [OverflowRegion::default(); MAX_REGIONS],
            count: 0,
            head: 0,
            head_moved: false,
            filling: None,
            streamed: 0,
            requires: 0,
            reused: 0,
            appended: 0,
        }
    }

    fn regions(&self) -> &[OverflowRegion] {
        &self.regions[..self.count]
    }

    fn find(&self, at: u64) -> Option<usize> {
        self.regions().iter().position(|region| region.at == at)
    }

    /// Keeps track of `region` as the newest; past [`MAX_REGIONS`] the oldest
    /// is forgotten.
    fn track_newest(&mut self, region: OverflowRegion) {
        let keep = self.count.min(MAX_REGIONS - 1);
        self.regions.copy_within(..keep, 1);
        self.regions[0] = region;
        self.count = keep + 1;
    }

    /// Keeps track of `region` as older than every region tracked so far.
    fn track_oldest(&mut self, region: OverflowRegion) -> bool {
        if self.count == MAX_REGIONS {
            return false;
        }
        self.regions[self.count] = region;
        self.count += 1;
        true
    }

    /// `len` bytes of overflow space for `generation`'s index: next in the
    /// region it is filling, else in a reclaimed region with room, else in a
    /// new region appended at least as long as what the generation has
    /// streamed so far (regions of a long publication double), within the
    /// store's record limit.
    fn reserve(
        &mut self,
        store: &mut dyn TileStore,
        len: u64,
        generation: u64,
        reclaimed: u64,
    ) -> Result<u64> {
        let taken = len.next_multiple_of(8);
        if let Some((region_at, used)) = self.filling
            && let Some(index) = self.find(region_at)
            && self.regions[index].free_room() - used >= taken
        {
            self.filling = Some((region_at, used + taken));
            self.streamed += taken;
            return Ok(region_at + OVERFLOW_HEADER + used);
        }
        let reusable = self
            .regions()
            .iter()
            .enumerate()
            .filter(|(_, region)| region.generation <= reclaimed && region.free_room() >= taken)
            .min_by_key(|(_, region)| region.free_room())
            .map(|(index, _)| index);
        if let Some(index) = reusable {
            let region = &mut self.regions[index];
            region.generation = generation;
            self.filling = Some((region.at, taken));
            self.streamed += taken;
            self.reused += 1;
            return Ok(region.at + OVERFLOW_HEADER);
        }
        let least = OVERFLOW_HEADER + taken;
        let limit = store.record_limit() / REGION_UNIT * REGION_UNIT;
        let capacity = least
            .max(self.streamed)
            .next_multiple_of(REGION_UNIT)
            .min(limit)
            .max(least);
        let next = self.head;
        let at = store.append_zeroed(
            RecordKind::Overflow,
            &encode_overflow_header(next, capacity, 0),
            capacity,
        )?;
        self.requires = self.requires.max(at + capacity);
        self.track_newest(OverflowRegion {
            at,
            len: capacity,
            generation,
            carved: 0,
            carved_published: 0,
            next,
        });
        self.head = at;
        self.head_moved = true;
        self.filling = Some((at, taken));
        self.streamed += taken;
        self.appended += 1;
        Ok(at + OVERFLOW_HEADER)
    }

    /// Whether `[target, target + len)` lies in space carved since the last
    /// publication.
    fn is_carved_fresh(&self, target: u64, len: u64) -> bool {
        self.regions().iter().any(|region| {
            let end = region.at + region.len;
            target >= end - region.carved && target + len <= end - region.carved_published
        })
    }

    fn published(&mut self) {
        for region in &mut self.regions[..self.count] {
            region.carved_published = region.carved;
        }
        self.filling = None;
        self.streamed = 0;
    }
}

/// A ring frame being filled: its entries are buffered as they are staged
/// (written whenever the buffer fills), its header and checksum added when it
/// is closed, and what is still buffered written then.
struct OpenFrame {
    /// Ring offset of the frame.
    at: u64,
    /// Bytes so far, header included.
    len: u64,
    /// Contiguous ring bytes it may take.
    reserved: u64,
    count: u32,
    /// Sum of everything after the header so far, as the ring's frame rule
    /// sums a frame's body.
    sum: wal::BodySum,
}

/// Ranges written in place go out through one buffer: adjacent ones become
/// one write.
struct Coalescer<'b> {
    buf: &'b mut [u8],
    at: u64,
    len: usize,
    writes: u64,
}

impl Coalescer<'_> {
    /// Copies `len` bytes at `from` to `target`.
    fn copy(&mut self, store: &mut dyn TileStore, target: u64, from: u64, len: u64) -> Result<()> {
        let mut done = 0u64;
        while done < len {
            let at = target.checked_add(done).ok_or(Error::InvalidMatrixLayout)?;
            let source = from.checked_add(done).ok_or(Error::InvalidMatrixLayout)?;
            if self.len > 0 && self.end() != Some(at) {
                self.flush(store)?;
            }
            if self.len == 0 {
                self.at = at;
            }
            let room = self.buf.len() - self.len;
            let n = crate::width::bounded(len - done, room);
            store.read_at(source, &mut self.buf[self.len..self.len + n])?;
            self.len += n;
            done += n as u64;
            if self.len == self.buf.len() {
                self.flush(store)?;
            }
        }
        Ok(())
    }

    /// Writes `bytes` to `target`, after what is buffered when it follows on.
    fn write(&mut self, store: &mut dyn TileStore, target: u64, bytes: &[u8]) -> Result<()> {
        let mut done = 0usize;
        while done < bytes.len() {
            let at = target
                .checked_add(done as u64)
                .ok_or(Error::InvalidMatrixLayout)?;
            if self.len > 0 && self.end() != Some(at) {
                self.flush(store)?;
            }
            if self.len == 0 {
                self.at = at;
            }
            let n = (bytes.len() - done).min(self.buf.len() - self.len);
            self.buf[self.len..self.len + n].copy_from_slice(&bytes[done..done + n]);
            self.len += n;
            done += n;
            if self.len == self.buf.len() {
                self.flush(store)?;
            }
        }
        Ok(())
    }

    /// Where what is buffered ends in the file: `None` past the last
    /// offset there is.
    fn end(&self) -> Option<u64> {
        self.at.checked_add(self.len as u64)
    }

    fn flush(&mut self, store: &mut dyn TileStore) -> Result<()> {
        if self.len > 0 {
            let end = self.end().ok_or(Error::InvalidMatrixLayout)?;
            store.write_at(self.at, &self.buf[..self.len])?;
            self.writes += 1;
            self.at = end;
            self.len = 0;
        }
        Ok(())
    }
}

/// A source that shows the file with the open frame's buffered bytes over it:
/// the writer reading what it staged sees them before they are written.
struct Buffered<'a> {
    file: &'a dyn TileSource,
    at: u64,
    bytes: &'a [u8],
}

impl TileSource for Buffered<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.file.read_at(offset, buf)?;
        if let Some((dst, src, n)) = wal::overlap(offset, buf.len(), self.at, self.bytes.len()) {
            buf[dst..dst + n].copy_from_slice(&self.bytes[src..src + n]);
        }
        Ok(())
    }
    fn len(&self) -> Result<u64> {
        self.file.len()
    }
    fn will_need(&self, offset: u64, len: u64) {
        self.file.will_need(offset, len);
    }
}

/// What a staged range holds: bytes from the caller.
#[derive(Clone, Copy)]
enum Src<'a> {
    Bytes(&'a [u8]),
}

impl Src<'_> {
    const fn len(&self) -> u64 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u64,
        }
    }
}

pub(crate) struct RingStore {
    /// Where the newest overflow region's payload offset is kept (`0`: none),
    /// a field of the owner's metadata changed through the ring.
    head_at: u64,
    pub(crate) ring: Ring,
    header: RingHeader,
    /// Ring offset where the next frame goes (past any frames of the open
    /// generation already written).
    cursor: u64,
    /// Ranges in the ring not yet in place (published and open), and the
    /// published indexes.
    layers: Layers,
    /// Index pages; behind a lock so `&self` reads can use it.
    cache: Mutex<PageCache>,
    scratch: Box<[u8]>,
    /// The checkpoint's coalescing buffer, and between checkpoints the open
    /// frame's bytes not yet written: `copy[..held]` belongs at `held_at`.
    copy: Box<[u8]>,
    held_at: u64,
    held: usize,
    frame: Option<OpenFrame>,
    /// The open generation's index, once it streams past the ring.
    building: Option<Building>,
    /// Whether the open generation staged anything through the ring or an
    /// index.
    spilled: bool,
    /// Records appended, or bytes written directly with no check, since the
    /// last barrier: they must be durable before a frame that points at
    /// them, so the publication pays a barrier before its commit frame.
    appended: bool,
    /// Bytes the open generation wrote straight into space the file already
    /// held, each `(target, len, crc32)`: a frame of checks before the commit
    /// frame records them, and a recovery that finds the publication
    /// unconfirmed reads them back, so they need no barrier of their own.
    checks: [(u64, u32, u32); MAX_CHECKS],
    checked: usize,
    /// The file's logical length at the last publication: records appended
    /// since lie at or past it. Nothing published points at them, so no
    /// reader can reach them, and bytes staged into them are written in place
    /// at once instead of through the ring.
    fresh_floor: u64,
    /// Ring bytes the open generation's frames take: past half the ring the
    /// rest of the publication streams into an index.
    open_ring_bytes: u64,
    space: Space,
    /// A checkpoint whose pages are in place but whose header may not be
    /// durable yet.
    settling: Option<Settling>,
    /// Where the published generations not yet in place end in the ring.
    ends: Ends,
    /// Ring bytes the newest publication's frames took.
    newest_bytes: u64,
    /// Checkpoint choices that read the ring because `ends` did not hold
    /// their generations (tests).
    #[cfg(test)]
    pub(crate) ends_missed: u64,
    pub(crate) stats: WriterStats,
    /// The share of the file, in percent, the ring may grow to.
    growth_percent: u64,
    /// The entries of `checks` that are runs still growing, the one
    /// extended last first and the free places last. Such a check's CRC is
    /// not in `checks` until the run is sealed: when the generation is
    /// published, or when another run takes its place here.
    runs: [Option<OpenRun>; MAX_OPEN_RUNS],
    /// Bytes the open generation wrote as pieces of runs: past
    /// [`RUN_READ_BACK_LIMIT`] it pays the barrier instead of recording
    /// checks a recovery would read back.
    run_bytes: u64,
    /// What the open generation's next frame follows in a ring of chained
    /// frames ([`wal::FrameRule::Chained`], [`wal::FrameRule::Digested`]):
    /// the stored CRC32 of the frame it wrote last, `None` before its first
    /// frame and in a ring without the chain.
    link: Option<u32>,
    /// This writer's session number: what the first frame of each
    /// generation it writes holds in a ring of chained frames, so that
    /// frames another writer left never follow on from this writer's.
    session: u32,
    /// A fixed most of segments instead (tests).
    #[cfg(test)]
    fixed_max: Option<usize>,
    /// Lazy checkpoints are skipped (tests: publications as a matrix makes
    /// them, which checkpoint only when a frame finds no room).
    #[cfg(test)]
    no_lazy: bool,
    /// Another bound in place of [`RUN_READ_BACK_LIMIT`] (tests).
    #[cfg(test)]
    fixed_read_back: Option<u64>,
}

/// A checkpoint that finishes on later barriers instead of its own two: its
/// pages become durable with the next barrier, the header that frees their
/// ring space is written after it and becomes durable with the one after.
/// Until then a crash may still show the header from before, which replays
/// the checkpointed generations from the ring over the pages put in place
/// (the same bytes, in order), so everything that header guards is kept as
/// it was: the ring space from its tail, the overflow regions it has not
/// reclaimed, and the ranges staged since its checkpoint, which keep pages
/// from being written in place.
#[derive(Clone, Copy)]
struct Settling {
    stage: Settle,
    /// The generation put in place, and where its frames end.
    target: u64,
    tail: u64,
    /// The header fields a crash may still show.
    before: RingHeader,
}

/// Published generations whose ring ends [`Ends`] holds: enough for every
/// generation a lazy checkpoint keeps in the ring unless publications are
/// tiny. 16 KiB, taken when the writer opens.
const MAX_ENDS: usize = 1024;

/// Where the frames of each published generation end in the ring, oldest
/// first, for the newest [`MAX_ENDS`] consecutive generations: what a
/// checkpoint chooses its generations by, without reading the ring to find
/// them. A cache of what the frames say, and the frames stay the authority:
/// a recovery reads them, and a choice whose generations the table does not
/// all hold scans the ring instead.
struct Ends {
    slots: Box<[(u64, u64)]>,
    /// Index of the oldest held, and how many are held.
    first: usize,
    len: usize,
}

impl Ends {
    fn new() -> Result<Self> {
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(MAX_ENDS)
            .map_err(|_| Error::AllocationFailed {
                resource: "matrix ring generation ends",
                requested: (MAX_ENDS * std::mem::size_of::<(u64, u64)>()) as u64,
            })?;
        slots.resize(MAX_ENDS, (0, 0));
        Ok(Self {
            slots: slots.into_boxed_slice(),
            first: 0,
            len: 0,
        })
    }

    fn clear(&mut self) {
        self.first = 0;
        self.len = 0;
    }

    fn get(&self, index: usize) -> (u64, u64) {
        self.slots[(self.first + index) % self.slots.len()]
    }

    /// Records that `generation`'s frames end at ring offset `end`. A gap
    /// after the newest held forgets them all; past [`MAX_ENDS`] the oldest
    /// is forgotten.
    fn push(&mut self, generation: u64, end: u64) {
        if self.len > 0 && self.get(self.len - 1).0.checked_add(1) != Some(generation) {
            self.clear();
        }
        if self.len == self.slots.len() {
            self.first = (self.first + 1) % self.slots.len();
            self.len -= 1;
        }
        let at = (self.first + self.len) % self.slots.len();
        self.slots[at] = (generation, end);
        self.len += 1;
    }

    /// Forgets the generations up to `checkpointed`, which are in place.
    fn forget_through(&mut self, checkpointed: u64) {
        while self.len > 0 && self.get(0).0 <= checkpointed {
            self.first = (self.first + 1) % self.slots.len();
            self.len -= 1;
        }
    }

    /// Whether it holds every generation from `from` to `to`, none other.
    fn holds(&self, from: u64, to: u64) -> bool {
        self.len > 0 && self.get(0).0 == from && self.get(self.len - 1).0 == to
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// The pages are written, no barrier since.
    Copied,
    /// The pages are durable; the header that frees the ring is not written.
    Durable,
    /// That header is written, no barrier since.
    Written,
}

impl RingStore {
    /// Appends a ring of `ring_len` bytes (at least [`MIN_RING`]) and returns
    /// the engine over it. The owner records the ring's place and keeps the
    /// overflow list head at `head_at`, zero for now.
    pub(crate) fn create(store: &mut dyn TileStore, ring_len: u64, head_at: u64) -> Result<Self> {
        let ring_len = ring_len.max(MIN_RING).next_multiple_of(8);
        // A longer ring would be refused when the file is opened again.
        if ring_len > wal::MAX_RING_BYTES {
            return Err(Error::LimitExceeded {
                resource: "write-ahead ring",
                actual: ring_len,
                limit: wal::MAX_RING_BYTES,
            });
        }
        // A new ring chains the frames of each generation and checks each
        // frame over a digest of its body.
        let header = RingHeader {
            seq: 1,
            rule: wal::FrameRule::Digested,
            ..RingHeader::default()
        };
        let mut slots = [0u8; 2 * crate::width::small(wal::HEADER_SLOT)];
        slots[HEADER_SLOT_FOR_SEQ1..HEADER_SLOT_FOR_SEQ1 + crate::width::small(wal::HEADER_SLOT)]
            .copy_from_slice(&header.encode());
        let base = store.append_zeroed(RecordKind::Ring, &slots, ring_len)?;
        let ring = Ring::single(base, ring_len);
        Self::with_parts(store, head_at, ring, header)
    }
    /// Opens the engine over the ring at `ring` (payload offset, length).
    /// Publications the ring still holds are adopted as an overlay, not
    /// written in place; a publication whose frames are torn or uncommitted
    /// never happened. The ring header is rewritten only when the frames show
    /// a newer publication than the header records.
    ///
    /// The newest publication, when the header does not confirm it, counts
    /// only if the bytes it wrote in place match the checks its frames
    /// record. One that does not is rejected for good: its frames are made
    /// unreadable and a barrier is paid before this returns, so nothing the
    /// writer does afterwards can make a later recovery adopt it. An open
    /// that rejects nothing writes no frame and pays no barrier.
    pub(crate) fn open(store: &mut dyn TileStore, ring: (u64, u64), head_at: u64) -> Result<Self> {
        let ring = Ring::within(ring.0, ring.1, store)?;
        let header = ring.read_header(store)?;
        // The header names offsets only in segments the table held before
        // it was written: anything else is a damaged file, and writing there
        // would land outside the ring.
        if !header.fits(ring.area()) {
            return Err(Error::InvalidMatrixLayout);
        }
        let mut engine = Self::with_parts(store, head_at, ring, header)?;
        engine.recover(store)?;
        engine.adopt_overflow(store)?;
        Ok(engine)
    }

    fn with_parts(
        store: &dyn TileSource,
        head_at: u64,
        ring: Ring,
        header: RingHeader,
    ) -> Result<Self> {
        let mut copy = Vec::new();
        copy.try_reserve_exact(COALESCE_BYTES)
            .map_err(|_| Error::AllocationFailed {
                resource: "matrix copy buffer",
                requested: COALESCE_BYTES as u64,
            })?;
        copy.resize(COALESCE_BYTES, 0);
        Ok(Self {
            head_at,
            ring,
            cursor: header.head,
            header,
            layers: Layers::new(ring)?,
            cache: Mutex::new(PageCache::with_pages(index::DEFAULT_CACHE_PAGES)?),
            scratch: scan_buffer()?,
            copy: copy.into_boxed_slice(),
            held_at: 0,
            held: 0,
            frame: None,
            building: None,
            spilled: false,
            appended: false,
            checks: [(0, 0, 0); MAX_CHECKS],
            checked: 0,
            fresh_floor: store.len()?,
            open_ring_bytes: 0,
            space: Space::new(),
            settling: None,
            ends: Ends::new()?,
            newest_bytes: 0,
            #[cfg(test)]
            ends_missed: 0,
            stats: WriterStats::default(),
            growth_percent: u64::from(crate::FormatSpec::DEFAULT_RING_GROWTH_PERCENT),
            runs: [const { None }; MAX_OPEN_RUNS],
            run_bytes: 0,
            link: None,
            session: Self::new_session(),
            #[cfg(test)]
            fixed_max: None,
            #[cfg(test)]
            no_lazy: false,
            #[cfg(test)]
            fixed_read_back: None,
        })
    }

    /// The newest published generation.
    pub(crate) const fn published(&self) -> u64 {
        self.header.published
    }

    /// Whether anything is staged and not yet published.
    pub(crate) fn is_dirty(&self) -> bool {
        self.spilled
    }

    fn cache(&self) -> Result<std::sync::MutexGuard<'_, PageCache>> {
        self.cache.lock().map_err(|_| Error::InvalidMatrixLayout)
    }

    // ---- reading this writer's own state ----

    /// Reads `buf.len()` bytes at `offset` as this writer sees them: what it
    /// staged over what it published over the file.
    pub(crate) fn read(&self, store: &dyn TileSource, offset: u64, buf: &mut [u8]) -> Result<()> {
        let open = self.building.map(|b| (b.generation, b.root));
        let mut cache = self.cache()?;
        let buffered = Buffered {
            file: store,
            at: self.held_at,
            bytes: &self.copy[..self.held],
        };
        self.layers
            .fill(
                &mut cache,
                &buffered,
                offset,
                buf,
                self.checkpointed(),
                open,
            )
            .map(drop)
    }

    // ---- publication ----

    /// Publishes everything staged as the next generation and returns it.
    /// One barrier, two when this generation appended records (which must be
    /// durable before a frame that points at them).
    pub(crate) fn publish(&mut self, store: &mut dyn TileStore) -> Result<u64> {
        if !self.is_dirty() {
            return Ok(self.header.published);
        }
        let generation = self.header.published + 1;
        if self.building.is_some() {
            self.cache
                .get_mut()
                .map_err(|_| Error::InvalidMatrixLayout)?
                .flush(store)?;
        }
        // Everything a commit frame points at, appended records, overflow
        // data and index pages alike, is durable before it is written, or
        // checked: bytes written straight into space the file held are named
        // with their CRCs in a frame before the commit frame, and a recovery
        // that finds this publication unconfirmed verifies them. A run of
        // adjacent writes is one such check, of all its bytes.
        self.seal_runs();
        if !self.appended && self.checked > 0 && !self.write_checks(store)? {
            self.appended = true;
        }
        if self.appended {
            self.barrier(store)?;
            self.appended = false;
        }
        self.checked = 0;
        self.run_bytes = 0;
        if let Some(building) = self.building.take() {
            let at = self.place(store, INDEX_FRAME_LEN)?;
            // Its place may have called for a wrap marker, which the frame
            // then follows: what it is bound to is known only now.
            let (frame, crc) = wal::index_frame(
                FRAME_COMMIT,
                generation,
                self.space.requires,
                &building.root,
                self.bound(),
            );
            store.write_at(self.ring.at(at), &frame)?;
            self.link = self.header.rule.link(crc);
            self.stats.frames += 1;
            self.cursor = at + INDEX_FRAME_LEN;
            if self.cursor == self.ring.area() {
                self.cursor = 0;
            }
            self.layers.push_index(generation, building.root)?;
        } else {
            if self.frame.is_none() {
                self.open_frame(store, FRAME_MIN)?;
            }
            self.close_frame(store, true)?;
        }
        // The generation's frames are all written: the next frame is the
        // first of another generation.
        self.link = None;
        self.barrier(store)?;
        let mut header = self.header;
        self.newest_bytes = self.ring.used(header.head, self.cursor);
        header.published = generation;
        header.head = self.cursor;
        self.write_header(store, header)?;
        self.ends.push(generation, self.cursor);
        self.spilled = false;
        self.open_ring_bytes = 0;
        // Published now: later changes to them must not reach a reader early.
        self.fresh_floor = store.len()?;
        self.space.published();
        Ok(generation)
    }

    /// Finds ring room for a frame of `len` bytes at the cursor, writing a
    /// wrap marker or checkpointing as needed. Returns its ring offset.
    fn place(&mut self, store: &mut dyn TileStore, len: u64) -> Result<u64> {
        for _ in 0..5 {
            let plan = self.ring.plan_frame(self.kept_tail(), self.cursor, len);
            // Room at the cursor and at the start is counted from the tail a
            // crash may still show. More room, or a ring restarted from its
            // start, needs the space a settling checkpoint frees: it settles
            // first.
            if self.settling.is_some() && matches!(plan, FramePlan::Checkpoint | FramePlan::Restart)
            {
                self.settle(store)?;
                continue;
            }
            match plan {
                FramePlan::AtCursor => return Ok(self.cursor),
                // At the end of the last segment of a ring that may still
                // grow, a segment is added instead of wrapping to the start:
                // a wrapped ring cannot grow until its frames are put in
                // place, and the lazy checkpoint's threshold counts on the
                // ring growing while it may (see `checkpoint_after`).
                FramePlan::AtStart
                    if self.ring.next_start(self.cursor) == 0 && self.can_grow_now() =>
                {
                    self.grow(store)?;
                }
                FramePlan::AtStart => {
                    self.wrap(store)?;
                    return Ok(self.cursor);
                }
                FramePlan::Restart => {
                    let mut header = self.header;
                    header.tail = 0;
                    header.head = 0;
                    self.write_header(store, header)?;
                    self.cursor = 0;
                }
                FramePlan::Grow if self.may_grow() => self.grow(store)?,
                FramePlan::Grow | FramePlan::Checkpoint => self.checkpoint(store, len)?,
                FramePlan::TooLarge => break,
            }
        }
        Err(Error::LimitExceeded {
            resource: "matrix ring",
            actual: len,
            limit: self.ring.area(),
        })
    }

    /// Makes this ring one whose frames follow `rule`, as a ring created
    /// by a build of that rule is. Everything published is put in place
    /// first, so the ring keeps no frame sealed by the rule before. Only
    /// with nothing staged (tests).
    #[cfg(test)]
    pub(crate) fn set_frame_rule(
        &mut self,
        store: &mut dyn TileStore,
        rule: wal::FrameRule,
    ) -> Result<()> {
        self.checkpoint(store, u64::MAX)?;
        self.settle(store)?;
        self.header.rule = rule;
        self.write_header(store, self.header)?;
        store.sync()
    }

    /// Lets the ring grow to a fixed `max_segments` segments (at most
    /// [`wal::MAX_SEGMENTS`]) instead of a share of the file.
    #[cfg(test)]
    pub(crate) fn set_max_segments(&mut self, max_segments: usize) {
        self.fixed_max = Some(max_segments.clamp(1, wal::MAX_SEGMENTS));
    }

    /// Skips lazy checkpoints while `off`.
    #[cfg(test)]
    pub(crate) fn set_lazy_off(&mut self, off: bool) {
        self.no_lazy = off;
    }

    /// Whether the frames kept wrap past the end of the ring: no segment can
    /// be added until they are checkpointed.
    #[cfg(test)]
    pub(crate) fn is_wrapped(&self) -> bool {
        self.kept_tail() > self.cursor
    }

    /// Bounds the bytes a publication puts under running checks by `limit`
    /// instead of [`RUN_READ_BACK_LIMIT`].
    #[cfg(test)]
    pub(crate) fn set_run_read_back_limit(&mut self, limit: u64) {
        self.fixed_read_back = Some(limit);
    }

    /// The most bytes the open generation puts under running checks.
    fn run_read_back_limit(&self) -> u64 {
        #[cfg(test)]
        if let Some(fixed) = self.fixed_read_back {
            return fixed;
        }
        RUN_READ_BACK_LIMIT
    }

    /// Lets the ring grow to `percent` of what the file holds.
    pub(crate) fn set_growth_percent(&mut self, percent: u8) {
        self.growth_percent = u64::from(percent.min(100));
    }

    /// The most segments the ring may have now: as many as fit the share of
    /// the file it may grow to (the file as of the last publication), at
    /// least its first record. A file that shrinks lowers it; segments past
    /// it stay and are reused, but the ring takes no more.
    fn max_segments(&self) -> usize {
        #[cfg(test)]
        if let Some(fixed) = self.fixed_max {
            return fixed;
        }
        let share = self.fresh_floor / 100 * self.growth_percent;
        crate::width::bounded(share / self.ring.seg_area(), wal::MAX_SEGMENTS).max(1)
    }

    /// The ring bytes the published generations may take before a lazy
    /// checkpoint puts them in place: half of what the ring may grow to,
    /// while it may grow now; half of the ring it has otherwise. A ring that
    /// wrapped cannot take a segment until its frames are checkpointed, so a
    /// threshold counted from segments it may never get would never be
    /// reached, and every frame that found no room would checkpoint
    /// synchronously, in the middle of staging, with two barriers of its own.
    pub(crate) fn checkpoint_after(&self) -> u64 {
        if self.can_grow_now() {
            self.ring.seg_area() * self.max_segments() as u64 / 2
        } else {
            self.ring.area() / 2
        }
    }

    /// Whether the ring may take another segment: below its most, and the
    /// overlay (sized by the first segment, as every reader's is) has room
    /// for the ranges another segment holds.
    fn may_grow(&self) -> bool {
        let overlay = &self.layers.overlay;
        self.ring.count < self.max_segments() && overlay.len() < overlay.capacity() / 4 * 3
    }

    /// Appends a segment after the last one. It is made durable before the
    /// table names it, so an entry that checks out always names a segment
    /// the file holds; the entry itself becomes durable with the barrier
    /// before the commit frame of the first publication that writes in the
    /// segment (an appended record calls for one).
    fn grow(&mut self, store: &mut dyn TileStore) -> Result<()> {
        let area = self.ring.seg_area();
        let room = wal::SEGMENT_STAMP + area + (PAGE_ALIGN - 1);
        let (payload, _) = self.append_hole_record(store, RecordKind::Ring, room)?;
        let at = (payload + wal::SEGMENT_STAMP).next_multiple_of(PAGE_ALIGN);
        let index = self.ring.count;
        store.write_at(at - wal::SEGMENT_STAMP, &self.ring.segment_stamp(index))?;
        store.sync()?;
        store.write_at(self.ring.table_slot(index), &Ring::table_entry(index, at))?;
        self.ring.segs[index] = at;
        self.ring.count += 1;
        self.stats.segments += 1;
        Ok(())
    }

    fn wrap(&mut self, store: &mut dyn TileStore) -> Result<()> {
        let remaining = self.ring.seg_end(self.cursor) - self.cursor;
        if remaining >= FRAME_MIN {
            let generation = self.header.published + 1;
            let mut marker = [0u8; crate::width::small(FRAME_MIN)];
            marker[..crate::width::small(FRAME_HEADER)]
                .copy_from_slice(&frame_header(FRAME_WRAP, generation, FRAME_MIN, 0, 0));
            let crc = self.bound().seal(&mut marker);
            store.write_at(self.ring.at(self.cursor), &marker)?;
            self.link = self.header.rule.link(crc);
        }
        self.cursor = self.ring.next_start(self.cursor);
        Ok(())
    }

    /// What the next frame of the open generation is bound to: nothing in a
    /// ring without the chain, this writer's session when it is the first
    /// frame of the generation, else the frame written before it.
    fn bound(&self) -> wal::Bound {
        wal::Bound::next(self.header.rule, self.link, self.session)
    }

    /// A session number for a writer: the upper half of a number no other
    /// writer open is expected to draw.
    fn new_session() -> u32 {
        #[allow(clippy::cast_possible_truncation, reason = "the upper half fits")]
        let session = (super::fresh::new_session() >> 32) as u32;
        session
    }

    /// Gives this writer the session number `session` (tests).
    #[cfg(test)]
    pub(crate) fn set_session(&mut self, session: u32) {
        self.session = session;
    }
}

/// Where the first header goes in a new ring payload: the slot for sequence 1.
const HEADER_SLOT_FOR_SEQ1: usize = crate::width::small(wal::HEADER_SLOT);
#[allow(dead_code)]
const _: () = assert!(FRAMES_AT >= 2 * wal::HEADER_SLOT);
#[allow(dead_code)]
const _: () = assert!(PAGE.is_multiple_of(8));

// The implementation is split by concern across these files, included here
// so they share this module.
include!("ring_store/checkpoint.rs");
include!("ring_store/staging.rs");
