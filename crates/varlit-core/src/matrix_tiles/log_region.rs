//! A shared log region: where its bytes are, and what a file says about it.
//!
//! The format and its decoding; [`super::log_io`] writes and reads the
//! region's bytes. See `docs/design/log-as-matrix.md`.
//!
//! A log region is a byte stream of records. Stream position `p` lies in a
//! **chunk**: chunk 0 holds the first `chunk0` bytes and chunk `k >= 1` holds
//! positions `[chunk0 * 2^(k-1), chunk0 * 2^k)`, as the chunks of a growing
//! matrix dimension hold tile rows. A chunk is region records
//! ([`super::RecordKind::LogRegion`]) appended back to back, each with
//! `per_record` stream bytes of payload, `stride` bytes from one payload to
//! the next. A record of the log may cross from one region record to the
//! next and from one chunk to the next.
//!
//! The file describes the region in a **log region area** of the metadata
//! record ([`LogLayout`]): a fixed part written once, then three things that
//! change only through the ring, each always the same range at the same
//! place: the file's next sequence, the **tail entry** ([`TailEntry`]) and
//! the 64 chunk offsets.
//!
//! Everything here works on the caller's bytes and on values held inline:
//! nothing allocates, and every loop runs over the 64 chunk offsets or over
//! a slice the caller holds in memory.

use super::geometry::{GROWING_CHUNKS, REGION_RECORD_BYTES, tile_offset};
use crate::file::RECORD_HEADER_LEN;
use crate::{Error, Result};

pub(crate) const LOG_REGION_MAGIC: &[u8; 4] = b"VLGR";
/// The version of the log region area of a file whose log blocks all share
/// one region.
pub(crate) const LOG_REGION_VERSION: u16 = 1;
/// The version of every log region area of a file where some blocks have a
/// region of their own: the fixed part then names how many own regions the
/// file has and which one the area describes, so a build that reads only
/// [`LOG_REGION_VERSION`] refuses the file instead of missing records.
pub(crate) const LOG_REGION_OWN_VERSION: u16 = 2;
/// How far into a record offset the number of its log region starts: a
/// record of own region `i` (1 to 7) has offset `i << 56 | position`, one
/// of the shared region (0) its position alone. Region ends stay below
/// `2^56` in a file with own regions.
pub(crate) const REGION_SHIFT: u32 = 56;
/// The stream position bits of a record offset.
pub(crate) const POSITION_MASK: u64 = (1u64 << REGION_SHIFT) - 1;
/// The most log regions a file has: the shared one and seven own ones.
pub(crate) const MAX_REGIONS: usize = 8;

/// The most log regions of their own a file's blocks can have.
const MAX_OWN_REGIONS: u8 = 7;
const _: () = assert!(MAX_OWN_REGIONS as usize + 1 == MAX_REGIONS);

/// The record offset of stream position `position` of region `region`.
/// `position` must be below `2^56`; [`TailEntry::check_own`] holds every
/// published end of a file with own regions there.
pub(crate) const fn region_offset(region: u8, position: u64) -> u64 {
    ((region as u64) << REGION_SHIFT) | (position & POSITION_MASK)
}

/// The log region a record offset names: 0 for the shared region.
pub(crate) const fn region_of(offset: u64) -> u8 {
    // At most eight bits remain after the shift.
    (offset >> REGION_SHIFT) as u8
}

/// The stream position a record offset names in its region.
pub(crate) const fn position_of(offset: u64) -> u64 {
    offset & POSITION_MASK
}
/// Chunk offsets of a log region: as many as a growing matrix dimension has.
pub(crate) const LOG_CHUNKS: u64 = GROWING_CHUNKS;
const CHUNKS: usize = crate::width::small(LOG_CHUNKS);
/// The fixed part of a log region area: magic, version, flags, the three
/// words of the geometry, their CRC32 and four zero bytes.
pub(crate) const LOG_FIXED_LEN: u64 = 40;
/// Flag of the fixed part: the tail entry carries a hash chain head.
pub(crate) const LOG_FLAG_CHAINED: u16 = 1;
/// Where in a log region area the file's next sequence is.
pub(crate) const LOG_NEXT_SEQUENCE_AT: u64 = LOG_FIXED_LEN;
/// Where in a log region area the tail entry is.
pub(crate) const LOG_TAIL_AT: u64 = LOG_NEXT_SEQUENCE_AT + 8;
/// A tail entry without a hash chain head:
/// `end u64 | records u64 | newest record start u64 | newest sequence u64`.
pub(crate) const TAIL_ENTRY_LEN: u64 = 32;
/// The hash chain head a chained file's tail entry carries after those.
pub(crate) const TAIL_HEAD_LEN: u64 = 32;
/// The most bytes of a log region area that change through the ring: the
/// next sequence, a tail entry with a head, and the chunk offsets.
pub(crate) const LOG_STAGED_MAX: usize =
    crate::width::small(8 + TAIL_ENTRY_LEN + TAIL_HEAD_LEN + 8 * LOG_CHUNKS);
/// The most bytes a log region area takes: its fixed part and
/// [`LOG_STAGED_MAX`] bytes after it.
pub(crate) const LOG_AREA_MAX_LEN: u64 = LOG_FIXED_LEN + LOG_STAGED_MAX as u64;
/// The fewest stream bytes chunk 0 holds. Provisional: how a format or a
/// writer chooses chunk 0's size is not decided; a reader takes the size
/// from the file and refuses one below this.
pub(crate) const LOG_CHUNK0_MIN: u64 = 4096;

/// Damage in a log region area, named.
const fn damaged(what: &'static str) -> Error {
    Error::InvalidCanonicalEncoding(what)
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight"))
}

/// The shape of a log region: three words, written once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LogGeom {
    /// Stream bytes chunk 0 holds.
    pub chunk0: u64,
    /// Stream bytes one region record's payload holds; a chunk's last
    /// record holds what is left of the chunk.
    pub per_record: u64,
    /// Bytes from one region record's payload to the next.
    pub stride: u64,
}

/// Where a stream position is: its chunk, the region record of the chunk,
/// the byte of that record's payload, and how many stream bytes from the
/// position on lie one after another in the file (to the end of the record's
/// payload or of the chunk, whichever comes first; at least one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LogPlace {
    pub chunk: u64,
    pub record: u64,
    pub within: u64,
    pub run: u64,
}

impl LogGeom {
    /// Whether a file may declare this shape: a chunk 0 of at least
    /// [`LOG_CHUNK0_MIN`] bytes, region records of 1 to
    /// [`REGION_RECORD_BYTES`] payload bytes, and room for a record header
    /// between one payload and the next.
    pub(crate) fn admitted(&self) -> bool {
        self.chunk0 >= LOG_CHUNK0_MIN
            && (1..=REGION_RECORD_BYTES).contains(&self.per_record)
            && self
                .per_record
                .checked_add(RECORD_HEADER_LEN)
                .is_some_and(|least| self.stride >= least)
    }

    /// The stream position chunk `k` starts at, or `None` when that is not a
    /// `u64` position (no byte of the stream is in such a chunk).
    pub(crate) fn chunk_start(&self, k: u64) -> Option<u64> {
        if k == 0 {
            return Some(0);
        }
        // Chunk k >= 1 starts at chunk0 * 2^(k-1): a shift, which loses
        // nothing exactly when the bits it pushes out are zero.
        let shift = u32::try_from(k - 1).ok()?;
        if shift >= u64::BITS || self.chunk0.leading_zeros() < shift {
            return None;
        }
        Some(self.chunk0 << shift)
    }

    /// The stream bytes chunk `k` holds, or `None` when it would start past
    /// every `u64` position. Chunk `k >= 1` holds as many bytes as all the
    /// chunks before it together.
    pub(crate) fn chunk_bytes(&self, k: u64) -> Option<u64> {
        if k == 0 {
            Some(self.chunk0)
        } else {
            self.chunk_start(k)
        }
    }

    /// The stream bytes the first `chunks` chunks hold together, `u64::MAX`
    /// when they hold every `u64` position.
    pub(crate) fn capacity(&self, chunks: u64) -> u64 {
        if chunks == 0 {
            0
        } else {
            // Chunks 0..n end where chunk n would start.
            self.chunk_start(chunks).unwrap_or(u64::MAX)
        }
    }

    /// Where stream position `position` is. `None` only for a shape no file
    /// may declare: with a chunk 0 of two bytes or more and a region record
    /// of one byte or more, every `u64` position is in one of the
    /// [`LOG_CHUNKS`] chunks.
    pub(crate) fn locate(&self, position: u64) -> Option<LogPlace> {
        if self.chunk0 == 0 || self.per_record == 0 {
            return None;
        }
        let (chunk, start, bytes) = if position < self.chunk0 {
            (0, 0, self.chunk0)
        } else {
            // The largest `d` with `chunk0 * 2^d <= position`, found without
            // dividing: shifted to the position's bit length, `chunk0` is
            // either at or below the position or one doubling too far.
            let lift = self.chunk0.leading_zeros() - position.leading_zeros();
            let doublings = if self.chunk0 << lift <= position {
                lift
            } else {
                lift - 1
            };
            // Chunk k >= 1 starts at chunk0 * 2^(k-1) and holds as many
            // bytes as all the chunks before it.
            let k = u64::from(doublings) + 1;
            if k >= LOG_CHUNKS {
                return None;
            }
            let start = self.chunk0 << doublings;
            (k, start, start)
        };
        let offset = position - start;
        let within = offset % self.per_record;
        // `offset < bytes`: the position is inside its chunk.
        let left = bytes - offset;
        let room = self.per_record - within;
        Some(LogPlace {
            chunk,
            record: offset / self.per_record,
            within,
            run: left.min(room),
        })
    }

    /// The file offset of `place` in a chunk whose first region record's
    /// payload is at `base`, or `None` when the place's run would end past
    /// `i64::MAX` (no file offset does) or `base` is zero (no chunk).
    pub(crate) fn offset(&self, base: u64, place: LogPlace) -> Option<u64> {
        if base == 0 {
            return None;
        }
        // A byte is a tile of one byte: the tile offset arithmetic and its
        // proofs apply as they are.
        let at = tile_offset(base, self.stride, 1, place.record, place.within)?;
        match at.checked_add(place.run) {
            Some(end) if end <= i64::MAX as u64 => Some(at),
            _ => None,
        }
    }

    /// The file offset just past the last payload byte of chunk `k` whose
    /// first region record's payload is at `base`, or `None` when the chunk
    /// does not fit a file.
    pub(crate) fn chunk_end(&self, k: u64, base: u64) -> Option<u64> {
        if self.per_record == 0 {
            return None;
        }
        let last = self.chunk_bytes(k)?.checked_sub(1)?;
        let place = LogPlace {
            chunk: k,
            record: last / self.per_record,
            within: last % self.per_record,
            run: 1,
        };
        self.offset(base, place)?.checked_add(1)
    }
}

/// The published end of a log region and what a reader needs of its newest
/// record. Staged whole by every publication that appended to the region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TailEntry {
    /// The stream position just past the newest published record.
    pub end: u64,
    /// Published records of the region.
    pub records: u64,
    /// The stream position of the newest published record's header.
    pub newest_start: u64,
    /// The sequence of the newest published record.
    pub newest_sequence: u64,
    /// The hash chain head covering the records below `end`, in a file with
    /// the chain; staged with the rest of the entry, so the published end
    /// and the head covering it never disagree.
    pub head: Option<[u8; 32]>,
}

impl TailEntry {
    /// An empty region's entry.
    pub(crate) const fn empty(head: Option<[u8; 32]>) -> Self {
        Self {
            end: 0,
            records: 0,
            newest_start: 0,
            newest_sequence: 0,
            head,
        }
    }

    /// The bytes this entry takes: 32, or 64 with a head.
    pub(crate) const fn len(&self) -> u64 {
        if self.head.is_some() {
            TAIL_ENTRY_LEN + TAIL_HEAD_LEN
        } else {
            TAIL_ENTRY_LEN
        }
    }

    /// Writes the entry to the first [`Self::len`] bytes of `out`.
    pub(crate) fn encode(&self, out: &mut [u8]) {
        out[0..8].copy_from_slice(&self.end.to_le_bytes());
        out[8..16].copy_from_slice(&self.records.to_le_bytes());
        out[16..24].copy_from_slice(&self.newest_start.to_le_bytes());
        out[24..32].copy_from_slice(&self.newest_sequence.to_le_bytes());
        if let Some(head) = &self.head {
            out[32..64].copy_from_slice(head);
        }
    }

    /// Reads an entry of the form `chained` says from exactly its bytes, and
    /// checks it against itself and against the file's `next_sequence`.
    pub(crate) fn decode(bytes: &[u8], chained: bool, next_sequence: u64) -> Result<Self> {
        let len = if chained {
            TAIL_ENTRY_LEN + TAIL_HEAD_LEN
        } else {
            TAIL_ENTRY_LEN
        };
        if bytes.len() != crate::width::small(len) {
            return Err(damaged("log region tail entry has the wrong length"));
        }
        let entry = Self {
            end: word(bytes, 0),
            records: word(bytes, 8),
            newest_start: word(bytes, 16),
            newest_sequence: word(bytes, 24),
            head: chained.then(|| bytes[32..64].try_into().expect("thirty-two")),
        };
        entry.check(next_sequence)?;
        Ok(entry)
    }

    /// Whether the entry is one a writer could have published, given the
    /// file's next sequence. Whether its head is the chain's head is for the
    /// chain's verifier: nothing here hashes.
    pub(crate) fn check(&self, next_sequence: u64) -> Result<()> {
        if self.end > i64::MAX as u64 {
            return Err(damaged("log region end is past every file offset"));
        }
        if self.records == 0 {
            // An empty region: nothing is published, so nothing is newest.
            if self.end != 0 || self.newest_start != 0 || self.newest_sequence != 0 {
                return Err(damaged("an empty log region names a record"));
            }
            return Ok(());
        }
        // The newest record lies below the end and is at least a header.
        if self.newest_start >= self.end || self.end - self.newest_start < RECORD_HEADER_LEN {
            return Err(damaged(
                "log region newest record does not end at the region's end",
            ));
        }
        // Each earlier record is at least a header below the newest one, and
        // only the first record starts at position 0.
        let earlier = self.records - 1;
        if earlier > self.newest_start / RECORD_HEADER_LEN
            || (earlier == 0) != (self.newest_start == 0)
        {
            return Err(damaged(
                "log region record count does not fit below its newest record",
            ));
        }
        // Sequences rise by record, and the newest is one the file gave out.
        if earlier > self.newest_sequence {
            return Err(damaged(
                "log region record count is past its newest sequence",
            ));
        }
        if self.newest_sequence >= next_sequence {
            return Err(damaged(
                "log region newest sequence is not below the file's next sequence",
            ));
        }
        Ok(())
    }
}

/// The log region area of a metadata record, as its fixed part declares it.
/// Offsets are from the start of the area.
///
/// | at | bytes | field |
/// | --- | --- | --- |
/// | 0 | 4 | magic `VLGR` |
/// | 4 | 2 | version ([`LOG_REGION_VERSION`]) |
/// | 6 | 2 | flags ([`LOG_FLAG_CHAINED`]) |
/// | 8 | 8 | stream bytes of chunk 0 |
/// | 16 | 8 | stream bytes per region record |
/// | 24 | 8 | stride |
/// | 32 | 4 | CRC32 of bytes 0 to 32 |
/// | 36 | 1 | own regions of the file; 0 in version 1 |
/// | 37 | 1 | the own region this area describes, 0 for the shared one; 0 in version 1 |
/// | 38 | 2 | zero |
/// | 40 | 8 | the file's next sequence |
/// | 48 | 32 or 64 | tail entry |
/// | 80 or 112 | 512 | 64 chunk offsets, 0 where a chunk is not in the file |
///
/// A file with own regions keeps their areas right after the shared one,
/// own region `i` at `i * LOG_AREA_MAX_LEN` bytes past it, every area in
/// version [`LOG_REGION_OWN_VERSION`], whose CRC also covers bytes 36 to
/// 40 (a version 1 area's covers bytes 0 to 32 alone, as it always did).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LogLayout {
    pub geom: LogGeom,
    /// Whether the tail entry carries a hash chain head. Only the shared
    /// region's does: the file has one chain, over every region's records
    /// in sequence order.
    pub chained: bool,
    /// How many own regions the file has.
    pub own: u8,
    /// The own region this area describes; 0 for the shared one.
    pub index: u8,
}

impl LogLayout {
    pub(crate) const fn tail_len(&self) -> u64 {
        if self.chained {
            TAIL_ENTRY_LEN + TAIL_HEAD_LEN
        } else {
            TAIL_ENTRY_LEN
        }
    }
    /// Where in the area chunk `k`'s offset is.
    pub(crate) const fn chunk_at(&self, k: u64) -> u64 {
        LOG_TAIL_AT + self.tail_len() + 8 * k
    }
    /// The bytes of the area.
    pub(crate) const fn len(&self) -> u64 {
        self.chunk_at(LOG_CHUNKS)
    }
    /// The bytes of the area that change through the ring: everything after
    /// the fixed part.
    pub(crate) const fn staged_len(&self) -> u64 {
        self.len() - LOG_FIXED_LEN
    }

    /// The version of the area: [`LOG_REGION_OWN_VERSION`] in a file with
    /// own regions.
    pub(crate) const fn version(&self) -> u16 {
        if self.own > 0 {
            LOG_REGION_OWN_VERSION
        } else {
            LOG_REGION_VERSION
        }
    }

    /// The fixed part of the area.
    pub(crate) fn encode(&self) -> [u8; crate::width::small(LOG_FIXED_LEN)] {
        let mut out = [0u8; crate::width::small(LOG_FIXED_LEN)];
        out[0..4].copy_from_slice(LOG_REGION_MAGIC);
        out[4..6].copy_from_slice(&self.version().to_le_bytes());
        let flags = if self.chained { LOG_FLAG_CHAINED } else { 0 };
        out[6..8].copy_from_slice(&flags.to_le_bytes());
        out[8..16].copy_from_slice(&self.geom.chunk0.to_le_bytes());
        out[16..24].copy_from_slice(&self.geom.per_record.to_le_bytes());
        out[24..32].copy_from_slice(&self.geom.stride.to_le_bytes());
        out[36] = self.own;
        out[37] = self.index;
        let crc = fixed_crc(&out);
        out[32..36].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// Reads the fixed part of an area from its first [`LOG_FIXED_LEN`]
    /// bytes.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < crate::width::small(LOG_FIXED_LEN)
            || &bytes[0..4] != LOG_REGION_MAGIC
            || fixed_crc(bytes) != u32::from_le_bytes(bytes[32..36].try_into().expect("four"))
            || bytes[38..40] != [0; 2]
        {
            return Err(damaged("log region area is damaged"));
        }
        // An intact area of another version is not damage.
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        let (own, index) = (bytes[36], bytes[37]);
        match version {
            LOG_REGION_VERSION if own == 0 && index == 0 => {}
            LOG_REGION_OWN_VERSION if (1..=MAX_OWN_REGIONS).contains(&own) && index <= own => {}
            LOG_REGION_VERSION | LOG_REGION_OWN_VERSION => {
                return Err(damaged("log region area names no region of the file"));
            }
            _ => {
                return Err(Error::StorageVersionMismatch {
                    storage: "log region",
                    expected: LOG_REGION_VERSION,
                    actual: version,
                });
            }
        }
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        if flags & !LOG_FLAG_CHAINED != 0 {
            return Err(damaged("log region area has unknown flags"));
        }
        let geom = LogGeom {
            chunk0: word(bytes, 8),
            per_record: word(bytes, 16),
            stride: word(bytes, 24),
        };
        if !geom.admitted() {
            return Err(damaged("log region shape is not one a file may declare"));
        }
        let chained = flags & LOG_FLAG_CHAINED != 0;
        // The file's one chain head is in the shared region's tail entry.
        if chained && index != 0 {
            return Err(damaged("an own log region carries a hash chain head"));
        }
        Ok(Self {
            geom,
            chained,
            own,
            index,
        })
    }
}

/// The CRC32 of a fixed part: of bytes 0 to 32, and in an area of a file
/// with own regions (a nonzero byte 36) of bytes 36 to 40 after them, so a
/// version 1 area's checksum is what it always was.
fn fixed_crc(bytes: &[u8]) -> u32 {
    if bytes[36] == 0 && bytes[37] == 0 {
        return crc32fast::hash(&bytes[..32]);
    }
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[..32]);
    hasher.update(&bytes[36..40]);
    hasher.finalize()
}

/// What a file's chunks must stay inside and clear of.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LogBounds<'a> {
    /// The logical length of the file.
    pub file_len: u64,
    /// Other storage of the file, as `[start, end)` file offsets: the
    /// metadata record, the ring's records and whatever else the caller
    /// knows the place of. No chunk may share a byte with any of them.
    pub taken: &'a [(u64, u64)],
}

/// A log region as one snapshot of its file shows it: fixed state of one
/// region, held inline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LogRegion {
    pub layout: LogLayout,
    /// The sequence the file's next record gets.
    pub next_sequence: u64,
    pub tail: TailEntry,
    /// The payload offset of each chunk's first region record, 0 where the
    /// chunk is not in the file.
    chunks: [u64; CHUNKS],
}

impl LogRegion {
    /// A region with no record and no chunk.
    pub(crate) const fn empty(layout: LogLayout, next_sequence: u64) -> Self {
        Self {
            layout,
            next_sequence,
            tail: TailEntry::empty(if layout.chained { Some([0; 32]) } else { None }),
            chunks: [0; CHUNKS],
        }
    }

    /// The payload offset of chunk `k`'s first region record, 0 when the
    /// chunk is not in the file.
    pub(crate) fn chunk(&self, k: u64) -> u64 {
        usize::try_from(k)
            .ok()
            .and_then(|k| self.chunks.get(k).copied())
            .unwrap_or(0)
    }

    /// Names chunk `k`'s place, for building a region to encode.
    pub(crate) fn set_chunk(&mut self, k: usize, base: u64) {
        self.chunks[k] = base;
    }

    /// Writes the staged part of the area (everything after the fixed part)
    /// to the first [`LogLayout::staged_len`] bytes of `out`.
    #[cfg(test)]
    pub(crate) fn encode_staged(&self, out: &mut [u8]) {
        out[0..8].copy_from_slice(&self.next_sequence.to_le_bytes());
        let tail = crate::width::small(self.layout.tail_len());
        self.tail.encode(&mut out[8..8 + tail]);
        for (k, base) in self.chunks.iter().enumerate() {
            let at = 8 + tail + 8 * k;
            out[at..at + 8].copy_from_slice(&base.to_le_bytes());
        }
    }

    /// Reads the staged part of an area laid out as `layout` from exactly
    /// its bytes, as one snapshot shows them, and checks it: the tail entry
    /// against itself and the next sequence, and the chunks against the
    /// file, each other, `bounds.taken` and the published end.
    pub(crate) fn decode(layout: LogLayout, staged: &[u8], bounds: &LogBounds<'_>) -> Result<Self> {
        if staged.len() as u64 != layout.staged_len() {
            return Err(damaged("log region area has the wrong length"));
        }
        let next_sequence = word(staged, 0);
        let tail_len = crate::width::small(layout.tail_len());
        let tail = TailEntry::decode(&staged[8..8 + tail_len], layout.chained, next_sequence)?;
        let mut chunks = [0u64; CHUNKS];
        for (k, base) in chunks.iter_mut().enumerate() {
            *base = word(staged, 8 + tail_len + 8 * k);
        }
        // A record offset of a file with own regions has 56 bits for the
        // position.
        if layout.own > 0 && tail.end > POSITION_MASK {
            return Err(damaged("log region end is past every position of a region"));
        }
        let region = Self {
            layout,
            next_sequence,
            tail,
            chunks,
        };
        region.check_chunks(bounds)?;
        Ok(region)
    }

    /// Checks the chunk offsets: the chunks in the file are the first ones
    /// of the region with none missing between them, each lies whole inside
    /// the file, each starts after the one before it ends (a chunk is
    /// appended after every chunk before it), none shares a byte with
    /// `bounds.taken`, and together they hold every published byte.
    fn check_chunks(&self, bounds: &LogBounds<'_>) -> Result<()> {
        let geom = &self.layout.geom;
        // Between two payloads there is at least the framing between two
        // region records of one chunk.
        let framing = geom.stride - geom.per_record;
        let mut present = 0u64;
        let mut missing = false;
        let mut before = 0u64;
        for (k, &base) in (0u64..).zip(self.chunks.iter()) {
            if base == 0 {
                missing = true;
                continue;
            }
            if missing {
                return Err(damaged("log region has a chunk after a missing one"));
            }
            let end = geom
                .chunk_end(k, base)
                .filter(|end| *end <= bounds.file_len)
                .ok_or(damaged("log region chunk is not inside the file"))?;
            // A payload follows its record's header.
            if base < RECORD_HEADER_LEN
                || before
                    .checked_add(framing)
                    .is_none_or(|least| k > 0 && base < least)
            {
                return Err(damaged(
                    "log region chunk does not start after the one before it",
                ));
            }
            if bounds
                .taken
                .iter()
                .any(|&(start, taken_end)| base - RECORD_HEADER_LEN < taken_end && start < end)
            {
                return Err(damaged("log region chunk overlaps other storage"));
            }
            before = end;
            present = k + 1;
        }
        if self.tail.end > geom.capacity(present) {
            return Err(damaged("log region end is past its chunks"));
        }
        Ok(())
    }

    /// The file offset of published stream position `position` and how many
    /// published bytes from it on lie one after another in the file. `None`
    /// at or past the published end: those bytes are not there for anyone.
    #[cfg(test)]
    pub(crate) fn file_offset(&self, position: u64) -> Result<Option<(u64, u64)>> {
        if position >= self.tail.end {
            return Ok(None);
        }
        let geom = &self.layout.geom;
        let place = geom
            .locate(position)
            .ok_or(damaged("log region position has no chunk"))?;
        let at = geom
            .offset(self.chunk(place.chunk), place)
            .ok_or(damaged("log region position is not in the file"))?;
        Ok(Some((at, place.run.min(self.tail.end - position))))
    }
}

/// Reads and checks the log region area at file offset `at` through `read`,
/// which fills a buffer from a file offset as the caller's snapshot shows
/// it (the fixed part is the same in every snapshot). Two reads, into
/// buffers on the stack.
pub(crate) fn read_log_region(
    at: u64,
    read: &mut dyn FnMut(u64, &mut [u8]) -> Result<()>,
    bounds: &LogBounds<'_>,
) -> Result<LogRegion> {
    let mut fixed = [0u8; crate::width::small(LOG_FIXED_LEN)];
    read(at, &mut fixed)?;
    let layout = LogLayout::decode(&fixed)?;
    let mut staged = [0u8; LOG_STAGED_MAX];
    let staged = &mut staged[..crate::width::bounded(layout.staged_len(), LOG_STAGED_MAX)];
    let staged_at = at
        .checked_add(LOG_FIXED_LEN)
        .ok_or(damaged("log region area is not inside the file"))?;
    read(staged_at, staged)?;
    LogRegion::decode(layout, staged, bounds)
}

/// The part of a log region a refusal is about, for reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogDamage {
    /// The fixed part of the area: magic, checksum, padding, flags, shape.
    Area,
    /// An intact area of a version this build does not read.
    Version,
    /// The tail entry or the next sequence.
    Tail,
    /// The chunk offsets, or a published end the chunks do not hold.
    Chunks,
    /// The newest record the tail entry names, read at open: it does not
    /// frame, or does not end at the published end with the newest sequence.
    Record,
}

/// The open's refusal of a newest record that does not frame.
pub(crate) const NEWEST_RECORD_UNFRAMED: &str =
    "the newest record a log region's tail entry names does not frame";
/// The open's refusal of a newest record that is not the one the tail entry
/// describes.
pub(crate) const NEWEST_RECORD_MISPLACED: &str =
    "the newest record a log region's tail entry names does not end at its published end";

/// Which part of a log region `error` refuses, `None` for an error that is
/// not a refusal of [`read_log_region`]. Every refusal of the decoders above
/// is named here; the test beside them holds the two together.
pub(crate) fn damage_of(error: &Error) -> Option<LogDamage> {
    match error {
        Error::StorageVersionMismatch {
            storage: "log region",
            ..
        } => Some(LogDamage::Version),
        Error::InvalidCanonicalEncoding(what) => match *what {
            "log region area is damaged"
            | "log region area has unknown flags"
            | "log region shape is not one a file may declare"
            | "log region area has the wrong length"
            | "log region area is not inside the file"
            | "log region area names no region of the file"
            | "an own log region carries a hash chain head"
            | "log region area is not the one the file names there" => Some(LogDamage::Area),
            "log region tail entry has the wrong length"
            | "log region end is past every file offset"
            | "an empty log region names a record"
            | "log region newest record does not end at the region's end"
            | "log region record count does not fit below its newest record"
            | "log region record count is past its newest sequence"
            | "log region newest sequence is not below the file's next sequence"
            | "log region end is past every position of a region" => Some(LogDamage::Tail),
            "log region has a chunk after a missing one"
            | "log region chunk is not inside the file"
            | "log region chunk does not start after the one before it"
            | "log region chunk overlaps other storage"
            | "log region end is past its chunks" => Some(LogDamage::Chunks),
            NEWEST_RECORD_UNFRAMED | NEWEST_RECORD_MISPLACED => Some(LogDamage::Record),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(kani)]
#[path = "../verification/log_region.rs"]
mod log_region_proofs;

#[cfg(test)]
#[path = "log_region_tests.rs"]
mod tests;
