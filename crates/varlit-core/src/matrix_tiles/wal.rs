//! The write-ahead ring: a fixed-size internal record holding the byte ranges
//! of every publication not yet checkpointed into place.
//!
//! Layout of the ring record's payload:
//! - two header slots of [`HEADER_SLOT`] bytes at 0 and [`HEADER_SLOT`]; the
//!   valid one with the higher sequence is current, so a torn header write
//!   leaves the previous one in force;
//! - the segment table at [`TABLE_AT`]: where each later segment is;
//! - frames from [`FRAMES_AT`] to the end of the record, written circularly.
//!
//! The ring grows by segments: internal records appended later, each with
//! as many frame bytes as the first record has. Ring offsets run through
//! the segments in table order, and a frame never crosses from one segment
//! to the next; past the last segment the ring wraps to offset 0. A table
//! entry is written once, after its segment is durable in the file, and
//! never changed: the segments are the longest prefix of valid entries.
//!
//! A frame is a header, `count` entries of `(target, len, bytes)`, and a
//! CRC32 of all of it. A publication is one or more frames of one generation,
//! the last carrying [`FRAME_COMMIT`]. A frame that does not fit before the
//! end of the ring is preceded by a [`FRAME_WRAP`] marker, or, when not even
//! a marker fits, the scan wraps by itself.
//!
//! The frames of a generation are chained ([`FrameRule::Chained`], header
//! version 3, and [`FrameRule::Digested`], header version 4). The first
//! frame of a generation, whatever it is (entries, checks, an index, a wrap
//! marker), holds the session number of the writer that wrote it in the
//! four bytes before its CRC32: a number no other writer open is expected
//! to draw, which a scan never reads but every checksum of the generation
//! depends on. The CRC32 of every later frame of the generation, wrap
//! markers included, is computed over the stored CRC32 of the frame before
//! it (four little-endian bytes) followed by the frame's own bytes. The
//! commit frame's CRC so depends on every frame of its publication and on
//! who wrote them, and a scan that follows the chain adopts a generation
//! only when the frames it read were written as one sequence: a frame
//! another writer left in the place of a lost one breaks the chain at the
//! frame after it.
//!
//! The pieces of one frame are tied together by what the frame's check
//! covers. Under [`FrameRule::Digested`], what every ring created by this
//! build carries, a frame's check is the CRC32 of the link, its 32-byte
//! header and the XXH3-64 digest ([`super::digest`]) of everything after the
//! header up to the check: the body, padding and, in a first frame, the
//! session number. Under the earlier rules it is the CRC32 of those bytes
//! themselves. A CRC32 is affine over GF(2): ranges that end in their own
//! CRC32 (matrix cells, keyed pages) leave a CRC32 over them the same
//! whatever they hold, so under the earlier rules a frame written in
//! pieces (one larger than the 64 KiB buffer, its header last) checks out
//! over a stale piece of another frame of the same layout (issue #121).
//! The digest is not linear: no structure in the bytes cancels out of it,
//! and a stale piece passes only if its digest and the check collide.
//!
//! The session number is what tells two writers apart. The CRC32 of the
//! frames alone does not: under the earlier rules two writers that stage
//! self-checked ranges of the same lengths at the same places write frames
//! with the same CRC32s.
//!
//! A ring whose header says version 1 or 2 was written without the chain
//! ([`FrameRule::Separate`]), and one that says version 3 with the chain
//! but without the digest ([`FrameRule::Chained`]): each is read and
//! written by its rule for good.
//!
//! A publication too large for the ring streams the rest of its ranges
//! outside it: their bytes go to overflow records and an on-disk index (a
//! B+tree keyed by target) records where each is. The publication's commit
//! frame carries [`FRAME_INDEX`] and the index root instead of entries, so
//! the ring holds one small frame for it whatever its size, and it commits
//! atomically with the same barrier.

use super::digest::Digest64;
use super::store::TileSource;
use crate::{Error, Result};

pub(crate) const RING_MAGIC: &[u8; 4] = b"VRNG";
pub(crate) const FRAME_MAGIC: &[u8; 4] = b"VWFR";
pub(crate) const HEADER_SLOT: u64 = 128;
pub(crate) const FRAMES_AT: u64 = 4096;
/// Magic, flags, generation, length, entry count, and the logical file
/// length the frame depends on (`requires`).
pub(crate) const FRAME_HEADER: u64 = 32;
/// The smallest frame (a wrap marker): header, four bytes of padding (the
/// session number when the marker begins a generation of chained frames)
/// and CRC. Fewer bytes than this before the end of the ring wrap without
/// a marker.
pub(crate) const FRAME_MIN: u64 = 40;
pub(crate) const ENTRY_HEADER: u64 = 12;
pub(crate) const FRAME_COMMIT: u32 = 1;
pub(crate) const FRAME_WRAP: u32 = 2;
/// The frame names the root of the generation's on-disk index instead of
/// holding entries; its body is an [`IndexRoot`].
pub(crate) const FRAME_INDEX: u32 = 4;
/// A frame of checks: for bytes its generation wrote straight to the file
/// instead of through the ring, where they are and their CRC32. Each entry
/// is `target u64 | len u32 | crc u32`, with no bytes after it.
pub(crate) const FRAME_CHECKS: u32 = 8;
/// One check entry.
pub(crate) const CHECK_ENTRY: u64 = 16;
/// An index frame: header, descriptor, four bytes of padding (the session
/// number when the frame is the first of a generation of chained frames),
/// CRC.
pub(crate) const INDEX_FRAME_LEN: u64 = FRAME_HEADER + INDEX_DESCRIPTOR + 8;
/// Root page (u64), height (u32), zero (u32), range count (u64).
pub(crate) const INDEX_DESCRIPTOR: u64 = 24;
/// The tallest index a frame may name: far more levels than any file needs.
pub(crate) const MAX_INDEX_HEIGHT: u32 = 16;
/// The smallest ring: its header page and room for a few frames.
pub(crate) const MIN_RING: u64 = FRAMES_AT + 64 * 1024;
/// The largest ring a matrix may have: a format constant, so a ring length
/// read from a file is bounded without any limit the user declares.
pub(crate) const MAX_RING_BYTES: u64 = 64 << 20;
/// Where the segment table starts, after the two header slots.
pub(crate) const TABLE_AT: u64 = 2 * HEADER_SLOT;
/// One table entry: the segment's frame area offset `u64`, the CRC32 of the
/// entry's index and offset `u32`, four zero bytes.
pub(crate) const TABLE_ENTRY: u64 = 16;
/// The most segments a ring has, its first record included.
pub(crate) const MAX_SEGMENTS: usize = 32;
/// The stamp just before a later segment's frame area: magic `b"VRSG"`,
/// the segment's index `u32`, the ring record's payload offset `u64`, the
/// CRC32 of those 16 bytes `u32`, four zero bytes. A table entry counts only
/// when its segment carries this stamp, so an entry left naming space the
/// file was later cut back from and reused never passes for a segment.
pub(crate) const SEGMENT_STAMP: u64 = 24;
const SEGMENT_MAGIC: &[u8; 4] = b"VRSG";
const _: () = assert!(TABLE_AT + (MAX_SEGMENTS as u64 - 1) * TABLE_ENTRY <= FRAMES_AT);

/// The header version of a ring whose frames are checked one by one: 2
/// since rings grow by segments. A version 1 header is a ring of one
/// segment, read the same way. This build writes it only to rings that
/// already carry it (or version 1).
pub(crate) const VERSION_SEPARATE: u16 = 2;
/// The header version of a ring whose frames are chained within each
/// generation, each frame checked by a CRC32 of its bytes: what builds
/// before issue #121 was fixed gave every ring they created (never in a
/// release). This build writes it only to rings that already carry it.
pub(crate) const VERSION_CHAINED: u16 = 3;
/// The header version of a ring whose frames are chained within each
/// generation and checked over a digest of their bodies: what every ring
/// created by this build carries. A build that knows versions up to 2 only
/// believes neither header slot of such a ring and refuses the file
/// ([`Error::InvalidMatrixLayout`]); so does a build that knows versions up
/// to 3, instead of reading these frames by an earlier rule.
pub(crate) const VERSION_DIGESTED: u16 = 4;

/// How the frames of one generation are bound to each other and the pieces
/// of one frame to each other: a property of the ring, fixed when it is
/// created and named by its header version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FrameRule {
    /// Header versions 1 and 2: every frame's CRC32 covers that frame alone.
    /// Frames of one generation left by two writers can pass for one
    /// publication (issue #111); rings created by earlier builds stay so.
    Separate,
    /// Header version 3: the first frame of a generation holds its
    /// writer's session number, and the CRC32 of each later frame, wrap
    /// markers included, also covers the stored CRC32 of the frame before
    /// it. A frame's CRC32 is of its bytes, so a frame written in pieces can
    /// pass over a stale piece of self-checked ranges (issue #121).
    Chained,
    /// Header version 4: chained as version 3, and a frame's check covers
    /// the XXH3-64 digest of everything after its header instead of those
    /// bytes, so no structure in them cancels out of it.
    #[default]
    Digested,
}

impl FrameRule {
    /// The header version that names this rule.
    pub(crate) const fn version(self) -> u16 {
        match self {
            Self::Separate => VERSION_SEPARATE,
            Self::Chained => VERSION_CHAINED,
            Self::Digested => VERSION_DIGESTED,
        }
    }

    /// The rule a stored header version names, if this build reads it.
    pub(crate) const fn of_version(version: u16) -> Option<Self> {
        match version {
            1 | VERSION_SEPARATE => Some(Self::Separate),
            VERSION_CHAINED => Some(Self::Chained),
            VERSION_DIGESTED => Some(Self::Digested),
            _ => None,
        }
    }

    /// What the frame after one whose stored CRC32 is `crc` follows in the
    /// same generation: that CRC under a chained rule, nothing otherwise.
    pub(crate) const fn link(self, crc: u32) -> Option<u32> {
        match self {
            Self::Separate => None,
            Self::Chained | Self::Digested => Some(crc),
        }
    }

    /// Whether a frame's check covers a digest of the bytes after its
    /// header instead of those bytes.
    pub(crate) const fn digests(self) -> bool {
        matches!(self, Self::Digested)
    }
}

/// The checksum state a frame's header is added to: empty for the first
/// frame of a generation (and for every frame of a ring without the chain),
/// else holding the stored CRC32 of the frame before it in the generation,
/// as four little-endian bytes.
pub(crate) fn frame_hasher(link: Option<u32>) -> crc32fast::Hasher {
    let mut hasher = crc32fast::Hasher::new();
    if let Some(before) = link {
        hasher.update(&before.to_le_bytes());
    }
    hasher
}

/// What a writer sums of the bytes after a frame's header while it stages
/// them, before the header is known: their CRC32, or under
/// [`FrameRule::Digested`] their digest.
#[derive(Clone, Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "held inline in the open frame; boxing the digest would allocate on a data path"
)]
pub(crate) enum BodySum {
    Bytes(crc32fast::Hasher),
    Digest(Digest64),
}

impl BodySum {
    /// The sum of no bytes yet, as `rule` sums a body.
    pub(crate) fn new(rule: FrameRule) -> Self {
        if rule.digests() {
            Self::Digest(Digest64::new())
        } else {
            Self::Bytes(crc32fast::Hasher::new())
        }
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Bytes(crc) => crc.update(bytes),
            Self::Digest(digest) => digest.update(bytes),
        }
    }

    /// The check of a frame whose link and header `head` holds and whose
    /// bytes after the header, up to the check, this summed.
    pub(crate) fn check(&self, mut head: crc32fast::Hasher) -> u32 {
        match self {
            Self::Bytes(body) => head.combine(body),
            Self::Digest(digest) => head.update(&digest.finish().to_le_bytes()),
        }
        head.finalize()
    }
}

/// The bytes a frame keeps for a session number: the four before its CRC32.
pub(crate) const SESSION_BYTES: u64 = 4;

/// What a frame a writer is about to seal is bound to, and how its check
/// is computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bound {
    rule: FrameRule,
    /// The stored CRC32 of the frame before it in its generation, under a
    /// chained rule.
    link: Option<u32>,
    /// The session number it holds: the first frame of a generation under
    /// a chained rule.
    session: Option<u32>,
}

impl Bound {
    /// What the next frame of the open generation is bound to under `rule`,
    /// when the stored CRC32 of the frame written before it in the
    /// generation is `link` (`None`: it is the first) and the writer's
    /// session number is `session`.
    pub(crate) const fn next(rule: FrameRule, link: Option<u32>, session: u32) -> Self {
        match (rule, link) {
            (FrameRule::Separate, _) => Self {
                rule,
                link: None,
                session: None,
            },
            (FrameRule::Chained | FrameRule::Digested, None) => Self {
                rule,
                link: None,
                session: Some(session),
            },
            (FrameRule::Chained | FrameRule::Digested, Some(before)) => Self {
                rule,
                link: Some(before),
                session: None,
            },
        }
    }

    /// The session number the frame holds, if it holds one.
    pub(crate) const fn session(self) -> Option<u32> {
        self.session
    }

    /// The checksum state the frame's header is added to.
    pub(crate) fn hasher(self) -> crc32fast::Hasher {
        frame_hasher(self.link)
    }

    /// The sum the bytes after the frame's header are added to.
    pub(crate) fn body(self) -> BodySum {
        BodySum::new(self.rule)
    }

    /// Seals a whole frame held in `frame`, whose last eight bytes are four
    /// of padding and the place of its check: writes the session number, if
    /// the frame holds one, and the check, which it returns.
    pub(crate) fn seal(self, frame: &mut [u8]) -> u32 {
        let body = frame.len() - 4;
        if let Some(session) = self.session() {
            frame[body - 4..body].copy_from_slice(&session.to_le_bytes());
        }
        let header = crate::width::small(FRAME_HEADER);
        let mut head = self.hasher();
        head.update(&frame[..header]);
        let crc = if self.rule.digests() {
            let mut sum = self.body();
            sum.update(&frame[header..body]);
            sum.check(head)
        } else {
            head.update(&frame[header..body]);
            head.finalize()
        };
        frame[body..].copy_from_slice(&crc.to_le_bytes());
        crc
    }
}

/// The ring's state. Every generation number is a publication count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RingHeader {
    pub seq: u64,
    /// Every generation up to this is in place in the file and durable there.
    pub checkpointed: u64,
    /// The file may hold values of generations up to this: raised *before*
    /// a checkpoint writes in place, so a reader that read the file and then
    /// sees this at or below its snapshot read nothing newer than it.
    pub mark: u64,
    /// Frames of generations up to this may have been overwritten: raised
    /// before the ring reuses their space.
    pub reclaimed: u64,
    /// Ring offset (relative to the frames start) of the oldest frame kept.
    pub tail: u64,
    /// Generation of the frame at `tail` (when the ring is not empty).
    pub tail_gen: u64,
    /// Ring offset just past the newest committed frame.
    pub head: u64,
    /// The newest committed generation.
    pub published: u64,
    /// How the ring's frames are checked: stored as the header version, the
    /// same in every header a ring ever has.
    pub rule: FrameRule,
}

impl RingHeader {
    pub(crate) fn encode(&self) -> [u8; crate::width::small(HEADER_SLOT)] {
        let mut out = [0u8; crate::width::small(HEADER_SLOT)];
        out[0..4].copy_from_slice(RING_MAGIC);
        out[4..6].copy_from_slice(&self.rule.version().to_le_bytes());
        let fields = [
            self.seq,
            self.checkpointed,
            self.mark,
            self.reclaimed,
            self.tail,
            self.tail_gen,
            self.head,
            self.published,
        ];
        for (index, value) in fields.iter().enumerate() {
            out[8 + index * 8..16 + index * 8].copy_from_slice(&value.to_le_bytes());
        }
        let crc = crc32fast::hash(&out[..72]);
        out[72..76].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// [`Self::encode`] with `len`, a logical file length every byte before
    /// which was durable when this header was written, and past which
    /// nothing published by then lies: see [`acknowledged_len`]. `0`: not
    /// recorded. It is checked on its own, over the whole header: a header
    /// without it is one that does not say the length. It is kept out of
    /// `RingHeader`, which a reader decodes at every read.
    pub(crate) fn encode_with_len(&self, len: u64) -> [u8; crate::width::small(HEADER_SLOT)] {
        let mut out = self.encode();
        if len != 0 {
            out[76..84].copy_from_slice(&len.to_le_bytes());
            let crc = crc32fast::hash(&out[..84]);
            out[84..88].copy_from_slice(&crc.to_le_bytes());
        }
        out
    }

    /// The file length the header slot `bytes` records, `0` when it records
    /// none.
    pub(crate) fn recorded_len(bytes: &[u8]) -> u64 {
        if crc32fast::hash(&bytes[..84])
            == u32::from_le_bytes(bytes[84..88].try_into().expect("four"))
        {
            u64::from_le_bytes(bytes[76..84].try_into().expect("eight"))
        } else {
            0
        }
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let rule = FrameRule::of_version(u16::from_le_bytes([bytes[4], bytes[5]]))?;
        if &bytes[0..4] != RING_MAGIC
            || crc32fast::hash(&bytes[..72])
                != u32::from_le_bytes(bytes[72..76].try_into().expect("four"))
        {
            return None;
        }
        let field = |index: usize| {
            u64::from_le_bytes(
                bytes[8 + index * 8..16 + index * 8]
                    .try_into()
                    .expect("eight"),
            )
        };
        let header = Self::from_fields([
            field(0),
            field(1),
            field(2),
            field(3),
            field(4),
            field(5),
            field(6),
            field(7),
        ])?;
        Some(Self { rule, ..header })
    }

    /// The header these stored fields describe, if a writer could have
    /// written them. A checksum proves the fields were written together, not
    /// that they are sane: the generations must be ordered as every writer
    /// keeps them, and leave room for the next one. The frame rule is not
    /// among the fields: the caller sets it from the header version.
    pub(crate) const fn from_fields(fields: [u64; 8]) -> Option<Self> {
        let header = Self {
            seq: fields[0],
            checkpointed: fields[1],
            mark: fields[2],
            reclaimed: fields[3],
            tail: fields[4],
            tail_gen: fields[5],
            head: fields[6],
            published: fields[7],
            rule: FrameRule::Digested,
        };
        if header.reclaimed <= header.checkpointed
            && header.checkpointed <= header.mark
            && header.mark <= header.published
            && header.published < u64::MAX
            && header.seq < u64::MAX
        {
            Some(header)
        } else {
            None
        }
    }

    /// Whether the ring offsets lie inside a frame area of `area` bytes, on
    /// the 8-byte boundaries frames start on.
    pub(crate) const fn fits(&self, area: u64) -> bool {
        self.tail < area
            && self.head < area
            && self.tail.is_multiple_of(8)
            && self.head.is_multiple_of(8)
    }
}

/// Where the ring is and how big its frame area is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ring {
    /// Logical offset of the ring record's payload.
    pub base: u64,
    /// Payload length of the first record.
    pub len: u64,
    /// Segments in use, the first record included (at least 1).
    pub count: usize,
    /// Where the frame area of each segment after the first starts.
    pub segs: [u64; MAX_SEGMENTS],
}

impl Ring {
    /// The ring a metadata record names, once it is known to lie inside the
    /// file: every offset computed from it afterwards stays in range.
    pub(crate) fn within(base: u64, len: u64, source: &dyn TileSource) -> Result<Self> {
        let end = base.checked_add(len).ok_or(Error::InvalidMatrixLayout)?;
        if !(MIN_RING..=MAX_RING_BYTES).contains(&len) || end > source.len()? {
            return Err(Error::InvalidMatrixLayout);
        }
        let mut ring = Self::single(base, len);
        ring.load_segments(source)?;
        Ok(ring)
    }

    /// A ring of its first record only, as created.
    pub(crate) const fn single(base: u64, len: u64) -> Self {
        Self {
            base,
            len,
            count: 1,
            segs: [0; MAX_SEGMENTS],
        }
    }

    /// The table entry naming segment `index` at `at`.
    pub(crate) fn table_entry(index: usize, at: u64) -> [u8; crate::width::small(TABLE_ENTRY)] {
        let mut out = [0u8; crate::width::small(TABLE_ENTRY)];
        out[..8].copy_from_slice(&at.to_le_bytes());
        let mut crc = crc32fast::Hasher::new();
        crc.update(&(index as u64).to_le_bytes());
        crc.update(&at.to_le_bytes());
        out[8..12].copy_from_slice(&crc.finalize().to_le_bytes());
        out
    }

    /// The stamp segment `index` of this ring carries.
    pub(crate) fn segment_stamp(&self, index: usize) -> [u8; crate::width::small(SEGMENT_STAMP)] {
        let mut out = [0u8; crate::width::small(SEGMENT_STAMP)];
        out[..4].copy_from_slice(SEGMENT_MAGIC);
        #[allow(clippy::cast_possible_truncation, reason = "below MAX_SEGMENTS")]
        let index = index as u32;
        out[4..8].copy_from_slice(&index.to_le_bytes());
        out[8..16].copy_from_slice(&self.base.to_le_bytes());
        let crc = crc32fast::hash(&out[..16]);
        out[16..20].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// Where the table entry of segment `index` is.
    pub(crate) const fn table_slot(&self, index: usize) -> u64 {
        self.base + TABLE_AT + (index as u64 - 1) * TABLE_ENTRY
    }

    /// Reads the segment table: the segments are the longest prefix of
    /// entries that check out and whose frame area lies inside the file,
    /// after the first record.
    pub(crate) fn load_segments(&mut self, source: &dyn TileSource) -> Result<()> {
        let mut table = [0u8; crate::width::small((MAX_SEGMENTS as u64 - 1) * TABLE_ENTRY)];
        source.read_at(self.base + TABLE_AT, &mut table)?;
        let file_len = source.len()?;
        let first_end = self.base + self.len;
        let mut count = 1;
        for index in 1..MAX_SEGMENTS {
            let entry = &table[(index - 1) * crate::width::small(TABLE_ENTRY)..]
                [..crate::width::small(TABLE_ENTRY)];
            let at = u64::from_le_bytes(entry[..8].try_into().expect("eight"));
            let fits = at >= first_end + SEGMENT_STAMP
                && at
                    .checked_add(self.seg_area())
                    .is_some_and(|end| end <= file_len);
            if !fits || entry != Self::table_entry(index, at) {
                break;
            }
            // A segment already checked keeps its place: entries never
            // change, so only a new one is read for its stamp.
            if !(index < self.count && self.segs[index] == at) {
                let mut stamp = [0u8; crate::width::small(SEGMENT_STAMP)];
                source.read_at(at - SEGMENT_STAMP, &mut stamp)?;
                if stamp != self.segment_stamp(index) {
                    break;
                }
            }
            self.segs[index] = at;
            count = index + 1;
        }
        self.count = count;
        Ok(())
    }

    /// Frame bytes of one segment.
    pub(crate) const fn seg_area(&self) -> u64 {
        self.len - FRAMES_AT
    }
    /// Frame bytes of all segments in use.
    pub(crate) const fn area(&self) -> u64 {
        self.seg_area() * self.count as u64
    }
    /// Logical offset of ring offset `at`.
    pub(crate) const fn at(&self, at: u64) -> u64 {
        // Callers pass offsets inside the segments in use (checked against
        // `area`), so the segment index is below MAX_SEGMENTS.
        #[allow(clippy::cast_possible_truncation, reason = "below MAX_SEGMENTS")]
        let seg = (at / self.seg_area()) as usize;
        let within = at % self.seg_area();
        if seg == 0 {
            self.base + FRAMES_AT + within
        } else {
            self.segs[seg] + within
        }
    }
    /// Ring offset where the segment holding `at` ends.
    pub(crate) const fn seg_end(&self, at: u64) -> u64 {
        (at / self.seg_area() + 1) * self.seg_area()
    }
    /// Where the ring goes on after the segment holding `at`: the next
    /// segment's start, or 0 after the last.
    pub(crate) const fn next_start(&self, at: u64) -> u64 {
        let end = self.seg_end(at);
        if end >= self.area() { 0 } else { end }
    }
    /// Bytes the frames between `tail` and `head` occupy. `full` tells an
    /// empty ring (tail == head) from a full one, which the writer never
    /// lets happen: it always keeps one byte free.
    pub(crate) const fn used(&self, tail: u64, head: u64) -> u64 {
        if head >= tail {
            head - tail
        } else {
            self.area() - tail + head
        }
    }

    /// The current header: the valid slot with the higher sequence. Retries a
    /// few times when both slots read torn (a writer in the middle of one).
    pub(crate) fn read_header(&self, source: &dyn TileSource) -> Result<RingHeader> {
        let mut bytes = [0u8; 2 * crate::width::small(HEADER_SLOT)];
        for _ in 0..8 {
            source.read_at(self.base, &mut bytes)?;
            // Offsets anywhere the ring may grow to: a reader that has not
            // read the segment table since the writer grew still believes
            // the header, and a scan stops at the end of the segments it
            // knows.
            let area = self.seg_area() * MAX_SEGMENTS as u64;
            let valid = |slot: &[u8]| RingHeader::decode(slot).filter(|header| header.fits(area));
            let first = valid(&bytes[..crate::width::small(HEADER_SLOT)]);
            let second = valid(&bytes[crate::width::small(HEADER_SLOT)..]);
            match (first, second) {
                (Some(a), Some(b)) => return Ok(if a.seq >= b.seq { a } else { b }),
                (Some(a), None) | (None, Some(a)) => return Ok(a),
                (None, None) => std::hint::spin_loop(),
            }
        }
        Err(Error::InvalidMatrixLayout)
    }

    /// [`Self::read_header`] with the file length that header records
    /// ([`RingHeader::recorded_len`]), for a writer's open and for recovery:
    /// callers no writer runs beside, so the slots read here are the ones
    /// the header came from.
    pub(crate) fn read_header_with_len(
        &self,
        source: &dyn TileSource,
    ) -> Result<(RingHeader, u64)> {
        let header = self.read_header(source)?;
        let mut bytes = [0u8; 2 * crate::width::small(HEADER_SLOT)];
        source.read_at(self.base, &mut bytes)?;
        let (first, second) = bytes.split_at(crate::width::small(HEADER_SLOT));
        let recorded = [first, second]
            .into_iter()
            .find(|slot| RingHeader::decode(slot).is_some_and(|read| read.seq == header.seq))
            .map_or(0, RingHeader::recorded_len);
        Ok((header, recorded))
    }

    /// Where the frame after one of `len` bytes at ring offset `at` starts,
    /// if such a frame fits there: a whole number of 8-byte words, at least
    /// a header and a checksum, ending inside the frame area. A frame ending
    /// exactly at the end of the area is followed by offset 0.
    pub(crate) const fn after_frame(&self, at: u64, len: u64) -> Option<u64> {
        let area = self.area();
        if at >= area
            || len < FRAME_HEADER + 4
            || len > self.seg_end(at) - at
            || !len.is_multiple_of(8)
        {
            return None;
        }
        let next = at + len;
        Some(if next == area { 0 } else { next })
    }

    /// The logical offset of the frame header at ring offset `at`, when a
    /// frame may start there: inside the frame area, with room for the
    /// smallest frame before the end of its segment. `None` otherwise: the
    /// ring goes on at [`Self::next_start`], as a scan does there.
    pub(crate) const fn frame_at(&self, at: u64) -> Option<u64> {
        if at < self.area() && self.seg_end(at) - at >= FRAME_MIN {
            Some(self.at(at))
        } else {
            None
        }
    }

    /// Where a walk over the frames of a rejected publication goes after
    /// the frame at ring offset `at`, whose header says it is `len` bytes
    /// long and a wrap marker or not: after a marker where the ring goes on
    /// after `at`'s segment, else just past the frame. `None` when the
    /// header describes no frame that fits there.
    pub(crate) const fn after_retired(&self, at: u64, wrap: bool, len: u64) -> Option<u64> {
        if wrap {
            if at < self.area() {
                Some(self.next_start(at))
            } else {
                None
            }
        } else {
            self.after_frame(at, len)
        }
    }

    /// The logical offset of the check of the frame at ring offset `at`,
    /// whose header says it is `len` bytes long and a wrap marker or not:
    /// its last four bytes, a marker being [`FRAME_MIN`] bytes long. `None`
    /// when no such frame fits there.
    pub(crate) const fn check_at(&self, at: u64, wrap: bool, len: u64) -> Option<u64> {
        let len = if wrap { FRAME_MIN } else { len };
        match self.after_frame(at, len) {
            Some(_) => Some(self.at(at) + len - 4),
            None => None,
        }
    }

    /// Contiguous room for one frame from ring offset `from` while the
    /// frames from `tail` up to `cursor` are kept: up to the end of `from`'s
    /// segment and short of the kept frames, 0 inside them. One byte always
    /// stays free before the tail, so `tail == cursor` only ever means an
    /// empty ring.
    const fn room_from(&self, tail: u64, cursor: u64, from: u64) -> u64 {
        let area = self.area();
        let limit = if tail <= cursor {
            // Kept: [tail, cursor). Free: [cursor, area) and [0, tail).
            if from >= cursor {
                if tail == 0 { area - 1 } else { area }
            } else if from < tail {
                tail - 1
            } else {
                return 0;
            }
        } else if from >= cursor && from < tail {
            // Wrapped. Kept: [tail, area) and [0, cursor).
            tail - 1
        } else {
            return 0;
        };
        let end = self.seg_end(from);
        let end = if end < limit { end } else { limit };
        end.saturating_sub(from)
    }

    /// Contiguous room for one frame while the frames from `tail` up to
    /// `cursor` are kept: at the cursor, and where the ring goes on after
    /// the cursor's segment (the next segment, or the ring's start).
    pub(crate) const fn room(&self, tail: u64, cursor: u64) -> (u64, u64) {
        let next = self.next_start(cursor);
        let at_next = if next == 0 && tail == 0 {
            0
        } else {
            self.room_from(tail, cursor, next)
        };
        (self.room_from(tail, cursor, cursor), at_next)
    }

    /// Where a frame of `len` bytes goes, given the frames kept.
    pub(crate) const fn plan_frame(&self, tail: u64, cursor: u64, len: u64) -> FramePlan {
        let (at_cursor, at_next) = self.room(tail, cursor);
        if len <= at_cursor {
            FramePlan::AtCursor
        } else if tail == cursor {
            // Nothing is kept: the whole first segment is available.
            if len > self.seg_area() - 1 {
                FramePlan::TooLarge
            } else {
                FramePlan::Restart
            }
        } else if len <= at_next {
            FramePlan::AtStart
        } else if tail <= cursor && self.next_start(cursor) == 0 {
            // At the last segment and not wrapped: another segment after it
            // would take the frame, if the writer may add one.
            FramePlan::Grow
        } else {
            FramePlan::Checkpoint
        }
    }

    /// The logical offset of the slot a header of sequence `seq` goes to.
    pub(crate) const fn slot_for(&self, seq: u64) -> u64 {
        self.base + (seq % 2) * HEADER_SLOT
    }
}

/// What a writer does to find room for its next frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FramePlan {
    /// The frame fits at the cursor.
    AtCursor,
    /// The frame fits where the ring goes on after the cursor's segment
    /// (the next segment, or the start before the oldest kept frame): write
    /// a wrap marker, then the frame there.
    AtStart,
    /// The frame fits nowhere, the cursor is in the last segment and the
    /// ring is not wrapped: a new segment after it takes the frame, else
    /// checkpoint.
    Grow,
    /// The ring is empty: move tail and cursor to offset 0 and plan again.
    Restart,
    /// Kept frames are in the way: checkpoint the oldest and plan again.
    Checkpoint,
    /// The frame is larger than the ring can ever hold.
    TooLarge,
}

/// The scratch a scan streams frames through: allocated once by its owner.
pub(crate) const SCAN_BUFFER: usize = 64 * 1024;

/// The root of a generation's on-disk index: a B+tree of the ranges it
/// staged outside the ring (see `index.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IndexRoot {
    /// Logical offset of the root page.
    pub root: u64,
    /// Levels below the root; `0` when the root is a leaf.
    pub height: u32,
    /// Ranges the index holds.
    pub count: u64,
}

impl IndexRoot {
    fn encode(&self) -> [u8; crate::width::small(INDEX_DESCRIPTOR)] {
        let mut out = [0u8; crate::width::small(INDEX_DESCRIPTOR)];
        out[0..8].copy_from_slice(&self.root.to_le_bytes());
        out[8..12].copy_from_slice(&self.height.to_le_bytes());
        out[16..24].copy_from_slice(&self.count.to_le_bytes());
        out
    }

    fn decode(bytes: &[u8; crate::width::small(INDEX_DESCRIPTOR)]) -> Option<Self> {
        let root = u64::from_le_bytes(bytes[0..8].try_into().expect("eight"));
        let height = u32::from_le_bytes(bytes[8..12].try_into().expect("four"));
        let count = u64::from_le_bytes(bytes[16..24].try_into().expect("eight"));
        (bytes[12..16] == [0; 4] && height <= MAX_INDEX_HEIGHT && root <= i64::MAX as u64)
            .then_some(Self {
                root,
                height,
                count,
            })
    }
}

include!("wal/scan.rs");

/// Encodes a frame header in place; the caller appends entries and the CRC.
/// A frame's header. `requires` is the logical length the file had when the
/// frame was written: everything the frame's entries point into (region
/// chunks and heap pages appended for it) lies before it.
pub(crate) fn frame_header(
    flags: u32,
    generation: u64,
    len: u64,
    count: u32,
    requires: u64,
) -> [u8; crate::width::small(FRAME_HEADER)] {
    let mut out = [0u8; crate::width::small(FRAME_HEADER)];
    out[0..4].copy_from_slice(FRAME_MAGIC);
    out[4..8].copy_from_slice(&flags.to_le_bytes());
    out[8..16].copy_from_slice(&generation.to_le_bytes());
    // A frame is at most a quarter of the ring, and a ring at most
    // MAX_RING_BYTES (64 MiB).
    #[allow(
        clippy::cast_possible_truncation,
        reason = "bounded by the ring, see above"
    )]
    let len = len as u32;
    out[16..20].copy_from_slice(&len.to_le_bytes());
    out[20..24].copy_from_slice(&count.to_le_bytes());
    out[24..32].copy_from_slice(&requires.to_le_bytes());
    out
}

/// A whole index frame naming `root`, sealed as `bound` says, and its
/// CRC32.
pub(crate) fn index_frame(
    flags: u32,
    generation: u64,
    requires: u64,
    root: &IndexRoot,
    bound: Bound,
) -> ([u8; crate::width::small(INDEX_FRAME_LEN)], u32) {
    let mut out = [0u8; crate::width::small(INDEX_FRAME_LEN)];
    let header = crate::width::small(FRAME_HEADER);
    out[..header].copy_from_slice(&frame_header(
        flags | FRAME_INDEX,
        generation,
        INDEX_FRAME_LEN,
        0,
        requires,
    ));
    out[header..header + crate::width::small(INDEX_DESCRIPTOR)].copy_from_slice(&root.encode());
    let crc = bound.seal(&mut out);
    (out, crc)
}

/// Where a read of `len` bytes at `offset` overlaps `held` bytes buffered
/// for `held_at`: `(at in the read, at in the buffer, length)`, or `None`
/// when they do not overlap (or a range's end would not fit a `u64`). The
/// writer serves its own reads of an open frame's buffered bytes with it.
pub(crate) fn overlap(
    offset: u64,
    len: usize,
    held_at: u64,
    held: usize,
) -> Option<(usize, usize, usize)> {
    let end = offset.checked_add(len as u64)?;
    let held_end = held_at.checked_add(held as u64)?;
    let from = offset.max(held_at);
    let to = end.min(held_end);
    if from >= to {
        return None;
    }
    // Each difference is at most `len` or `held`, both `usize`.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "each difference is at most `len` or `held`, which are `usize`"
    )]
    Some((
        (from - offset) as usize,
        (from - held_at) as usize,
        (to - from) as usize,
    ))
}

/// What `add` bytes written at `target` are to the `len` bytes a check
/// names at `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunStep {
    /// They begin where the checked bytes end, and one check of this many
    /// bytes at `start` names both.
    Extends(u32),
    /// They begin where the checked bytes end, but the two together are
    /// longer than a check's length field holds.
    Full,
    /// They share a byte with the checked bytes, or one of the two ranges
    /// ends past the last offset a file has.
    Overlaps,
    /// Neither: they lie before the checked bytes, or after a gap.
    Apart,
}

/// How a direct write of `add` bytes at `target` relates to the check
/// `(start, len)`: whether a run of adjacent writes that the check names so
/// far grows by it.
pub(crate) fn run_step(start: u64, len: u32, target: u64, add: u64) -> RunStep {
    let (Some(end), Some(written_end)) =
        (start.checked_add(u64::from(len)), target.checked_add(add))
    else {
        return RunStep::Overlaps;
    };
    if target == end {
        // `written_end - start` is `len + add`, which did not wrap.
        return u32::try_from(written_end - start).map_or(RunStep::Full, RunStep::Extends);
    }
    if target < end && start < written_end {
        RunStep::Overlaps
    } else {
        RunStep::Apart
    }
}

#[cfg(kani)]
#[path = "../verification/matrix_ring.rs"]
mod ring_proofs;

/// What [`copy_committed`] passes each piece of an entry to: the source, the
/// piece's target offset and its bytes.
pub(crate) type CopyPiece<'c, S> = dyn FnMut(&mut S, u64, &[u8]) -> Result<()> + 'c;

include!("wal/copy.rs");
