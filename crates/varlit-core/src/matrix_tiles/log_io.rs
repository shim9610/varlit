//! Writing and reading the bytes of a shared log region
//! ([`super::log_region`]).
//!
//! A log region is a byte stream. A range of it is split into **pieces**
//! ([`pieces`]): each lies in one region record of one chunk, so it is one
//! run of bytes in the file. Writes and reads both go piece by piece, from
//! and into the caller's buffer; a record of the log that crosses a region
//! record or a chunk is never held anywhere else.
//!
//! - [`LogWriter`] is the single writer's state of the region: fixed, held
//!   inline. It writes at the region's end, appends chunks as holes when the
//!   end reaches them (their offsets staged through the ring, as a growing
//!   matrix dimension stages its chunk offsets), and stages the tail entry
//!   for the next publication. Bytes past the published end are written in
//!   place, as runs the ring checks: no publication points at them, and
//!   after a crash the next writer continues at the published end and
//!   writes over them.
//! - [`StreamMap`] is what a handle reads the stream through: the region's
//!   shape and its 64 chunk offsets, allocated once when the handle opens.
//!   A chunk's offset is written once and never changes, so a map that
//!   learns of a new chunk stays right for every reader of the old ones.
//!
//! Experimental; see `docs/design/log-as-matrix.md`.

use super::RecordKind;
use super::log_region::{
    LOG_AREA_MAX_LEN, LOG_CHUNKS, LOG_NEXT_SEQUENCE_AT, LOG_TAIL_AT, LogGeom, LogLayout, LogPlace,
    LogRegion, TAIL_ENTRY_LEN, TAIL_HEAD_LEN, TailEntry,
};
use super::ring_store::RingStore;
#[cfg(test)]
use super::store::TileSource;
use super::store::TileStore;
use crate::{Error, Result};
use std::sync::atomic::{AtomicU64, Ordering};

/// The stream bytes chunk 0 of a new log region holds. Provisional: the
/// size is stored in the file, so a reader does not depend on it.
pub(crate) const LOG_CHUNK0_BYTES: u64 = 64 * 1024;

const CHUNKS: usize = crate::width::small(LOG_CHUNKS);

const fn damaged(what: &'static str) -> Error {
    Error::InvalidCanonicalEncoding(what)
}

/// Splits the stream range of `len` bytes at `position` into pieces, each
/// one run of bytes in the file: `visit(place, done, n)` is called for the
/// `n` bytes that start `done` bytes into the range and lie at `place`. A
/// piece ends where its region record's payload or its chunk ends, or with
/// the range. Nothing is refused for its length.
pub(crate) fn pieces(
    geom: &LogGeom,
    position: u64,
    len: u64,
    visit: &mut dyn FnMut(LogPlace, u64, u64) -> Result<()>,
) -> Result<()> {
    let mut done = 0u64;
    while done < len {
        let at = position
            .checked_add(done)
            .ok_or(damaged("log region position is past every stream position"))?;
        let place = geom
            .locate(at)
            .ok_or(damaged("log region position has no chunk"))?;
        // `run` is at least one byte, so the walk always advances.
        let n = place.run.min(len - done);
        visit(place, done, n)?;
        done += n;
    }
    Ok(())
}

/// The shape a new log region gets under a record payload limit of
/// `record_limit` bytes, its stride not yet known (0): a region record holds
/// as much as a record may, and chunk 0 [`LOG_CHUNK0_BYTES`].
pub(crate) fn new_geom(record_limit: u64) -> Result<LogGeom> {
    let per_record = record_limit.min(super::geometry::REGION_RECORD_BYTES);
    if per_record == 0 {
        return Err(Error::InvalidFormatSpec(
            "the record payload limit leaves no room for a log region record",
        ));
    }
    Ok(LogGeom {
        chunk0: LOG_CHUNK0_BYTES,
        per_record,
        stride: 0,
    })
}

/// Appends chunk `k` of a region shaped `geom` as hole records, one after
/// another, and returns its first record's payload offset and the stride. A
/// `geom.stride` of 0 is not known yet and is taken from the first record;
/// a chunk laid out otherwise is refused.
pub(crate) fn append_chunk(
    engine: &mut RingStore,
    store: &mut dyn TileStore,
    geom: &LogGeom,
    k: u64,
) -> Result<(u64, u64)> {
    let bytes = geom
        .chunk_bytes(k)
        .ok_or(damaged("log region chunk is past every stream position"))?;
    let records = bytes.div_ceil(geom.per_record);
    let mut base = 0;
    let mut stride = (geom.stride != 0).then_some(geom.stride);
    for j in 0..records {
        // The last record of a chunk holds what is left of the chunk.
        let len = geom.per_record.min(bytes - j * geom.per_record);
        let (at, framing) = engine.append_hole_record(store, RecordKind::LogRegion, len)?;
        let this = geom
            .per_record
            .checked_add(framing)
            .ok_or(Error::InvalidMatrixLayout)?;
        if *stride.get_or_insert(this) != this {
            return Err(Error::InvalidMatrixLayout);
        }
        if j == 0 {
            base = at;
        } else if Some(at) != j.checked_mul(this).and_then(|off| off.checked_add(base)) {
            return Err(Error::InvalidMatrixLayout);
        }
    }
    Ok((base, stride.ok_or(Error::InvalidMatrixLayout)?))
}

/// The file offset of the area of log region `index` (0 for the shared
/// one) of a file whose shared area is at `area`: own areas follow it, one
/// [`LOG_AREA_MAX_LEN`] apart.
pub(crate) const fn region_area(area: u64, index: u8) -> u64 {
    area + index as u64 * LOG_AREA_MAX_LEN
}

/// Lays the new, empty log regions of a file out in a metadata record: the
/// shared one at `area` and `own` regions of their own after it. Each gets
/// chunk 0, its area's fixed part and chunk 0's offset, written in place.
/// For a file being created, before its first sync: nothing is published
/// yet, so nothing goes through the ring. The next sequence and the tail
/// entry stay zero, which is an empty region. A `chained` file's shared
/// tail entry carries a hash chain head (see `crate::chain`).
pub(crate) fn lay_out(
    engine: &mut RingStore,
    store: &mut dyn TileStore,
    area: u64,
    chained: bool,
    own: u8,
) -> Result<()> {
    if usize::from(own) >= super::log_region::MAX_REGIONS {
        return Err(Error::InvalidMatrixLayout);
    }
    for index in 0..=own {
        let mut geom = new_geom(store.record_limit())?;
        let (base, stride) = append_chunk(engine, store, &geom, 0)?;
        geom.stride = stride;
        let layout = LogLayout {
            geom,
            chained: chained && index == 0,
            own,
            index,
        };
        if !geom.admitted() {
            return Err(Error::InvalidMatrixLayout);
        }
        let at = region_area(area, index);
        store.write_at(at, &layout.encode())?;
        store.write_at(at + layout.chunk_at(0), &base.to_le_bytes())?;
    }
    Ok(())
}

/// The writer's state of a shared log region: one region, held inline.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LogWriter {
    /// The file offset of the log region area.
    area: u64,
    /// The region as last published, with every chunk offset this writer
    /// staged since.
    region: LogRegion,
    /// The tail as written: what the next publication stages.
    tail: TailEntry,
    /// Whether records were written since the last staged tail.
    unstaged: bool,
}

impl LogWriter {
    /// Opens the region whose area is at `area` as the ring's writer shows
    /// it after its recovery: the last published tail entry and chunk
    /// offsets. Appending continues at that end. A file handle reads the
    /// region itself, through whichever engine owns the ring, and calls
    /// [`Self::resume`].
    #[cfg(test)]
    pub(crate) fn open(
        engine: &RingStore,
        store: &dyn TileSource,
        area: u64,
        taken: &[(u64, u64)],
    ) -> Result<Self> {
        use super::log_region::{LogBounds, read_log_region};
        let bounds = LogBounds {
            file_len: store.len()?,
            taken,
        };
        let region = read_log_region(area, &mut |at, buf| engine.read(store, at, buf), &bounds)?;
        Self::resume(area, region)
    }

    /// The writer of the region `region`, read from the area at `area` as
    /// the ring's writer shows it after its recovery. Whichever engine owns
    /// the ring (the matrix, or keyed storage in a file without one), the
    /// writer needs no more of it than that read.
    pub(crate) fn resume(area: u64, region: LogRegion) -> Result<Self> {
        Ok(Self {
            area,
            region,
            tail: region.tail,
            unstaged: false,
        })
    }

    /// The region as last published, with the chunks staged since.
    pub(crate) const fn region(&self) -> &LogRegion {
        &self.region
    }

    /// The tail as written, unpublished records included.
    #[cfg(test)]
    pub(crate) const fn tail(&self) -> &TailEntry {
        &self.tail
    }

    /// Whether records were written that no staged tail entry covers.
    pub(crate) const fn has_unstaged(&self) -> bool {
        self.unstaged
    }

    /// The payload offset of chunk `k`'s first region record, appending the
    /// chunk when the region does not have it yet: its offset is staged
    /// with the next publication.
    fn chunk_base(
        &mut self,
        engine: &mut RingStore,
        store: &mut dyn TileStore,
        k: u64,
    ) -> Result<u64> {
        match self.region.chunk(k) {
            0 => {
                let geom = self.region.layout.geom;
                let (base, _) = append_chunk(engine, store, &geom, k)?;
                let at = self.area + self.region.layout.chunk_at(k);
                engine.stage(store, at, &base.to_le_bytes())?;
                self.region
                    .set_chunk(crate::width::bounded(k, CHUNKS - 1), base);
                Ok(base)
            }
            base => Ok(base),
        }
    }

    /// Refuses `len` stream bytes at `position` that would end past the
    /// 56 bits a record offset gives a position in a file with own regions.
    fn check_room(&self, position: u64, len: u64) -> Result<()> {
        if self.region.layout.own > 0
            && position
                .checked_add(len)
                .is_none_or(|end| end > super::log_region::POSITION_MASK)
        {
            return Err(Error::ResourceArithmeticOverflow {
                resource: "log region length",
            });
        }
        Ok(())
    }

    /// Appends every chunk the `len` stream bytes at `position` reach and
    /// the region does not have yet. A chunk is a record of the file and
    /// takes one of its sequences, so a caller that frames a record with a
    /// sequence reserves the record's room first.
    pub(crate) fn reserve(
        &mut self,
        engine: &mut RingStore,
        store: &mut dyn TileStore,
        position: u64,
        len: u64,
    ) -> Result<()> {
        let geom = self.region.layout.geom;
        let Some(last) = len.checked_sub(1) else {
            return Ok(());
        };
        self.check_room(position, len)?;
        let chunk_of = |at: u64| {
            geom.locate(at)
                .map(|place| place.chunk)
                .ok_or(damaged("log region position has no chunk"))
        };
        let first = chunk_of(position)?;
        let last = chunk_of(
            position
                .checked_add(last)
                .ok_or(damaged("log region position is past every stream position"))?,
        )?;
        for k in first..=last {
            self.chunk_base(engine, store, k)?;
        }
        Ok(())
    }

    /// Writes `bytes` at stream position `position`, at or past the
    /// published end, in place: split at region record and chunk
    /// boundaries, appending the chunks the range reaches. The bytes are
    /// there for no reader until a publication's tail entry covers them.
    ///
    /// Each piece is the next piece of a run of the ring
    /// ([`RingStore::append_run`]): adjacent pieces in one region record
    /// are one check of the publication, and a run ends where a region
    /// record's payload or a chunk ends, since the framing between two
    /// payloads is not written here. A publication whose log bytes all went
    /// into chunks the file held at the last publication pays one barrier;
    /// recovery reads the runs of an unconfirmed publication back and
    /// adopts the end before it when one does not match. A chunk appended
    /// since, more checks than a publication records, or more bytes than
    /// it lets a recovery read back cost the barrier before the commit
    /// frame, as before; nothing is refused.
    pub(crate) fn write(
        &mut self,
        engine: &mut RingStore,
        store: &mut dyn TileStore,
        position: u64,
        bytes: &[u8],
    ) -> Result<()> {
        if position < self.region.tail.end {
            return Err(damaged("log region write below the published end"));
        }
        self.check_room(position, bytes.len() as u64)?;
        let geom = self.region.layout.geom;
        pieces(
            &geom,
            position,
            bytes.len() as u64,
            &mut |place, done, n| {
                let base = self.chunk_base(engine, store, place.chunk)?;
                let at = geom
                    .offset(base, place)
                    .ok_or(damaged("log region position is not in the file"))?;
                let from = crate::width::index(done)?;
                let to = from + crate::width::index(n)?;
                engine.append_run(store, at, &bytes[from..to])
            },
        )
    }

    /// Records that `records` whole records now end at stream position
    /// `end`, the newest starting at `newest_start` with sequence
    /// `newest_sequence`: the tail the next publication stages.
    pub(crate) fn note_appended(
        &mut self,
        end: u64,
        records: u64,
        newest_start: u64,
        newest_sequence: u64,
    ) -> Result<()> {
        let tail = TailEntry {
            end,
            records: self.tail.records.checked_add(records).ok_or(
                Error::ResourceArithmeticOverflow {
                    resource: "record count",
                },
            )?,
            newest_start,
            newest_sequence,
            head: None,
        };
        self.tail = tail;
        self.unstaged = true;
        Ok(())
    }

    /// Whether the region's tail entry carries a hash chain head.
    #[cfg(test)]
    pub(crate) const fn chained(&self) -> bool {
        self.region.layout.chained
    }

    /// The hash chain head the tail entry carries: the published one, or
    /// the one set since.
    #[cfg(test)]
    pub(crate) const fn head(&self) -> Option<[u8; 32]> {
        self.tail.head
    }

    /// Sets the head the next staged tail entry carries: the chain over
    /// every record below the tail's end. Refused on a region without one.
    pub(crate) fn set_head(&mut self, head: [u8; 32]) -> Result<()> {
        if !self.region.layout.chained {
            return Err(Error::InvalidFormatSpec(
                "the file's log region carries no hash chain head",
            ));
        }
        // A head that changed is staged even when this region took no
        // record: the file's one chain also covers its own regions'.
        if self.tail.head != Some(head) {
            self.unstaged = true;
        }
        self.tail.head = Some(head);
        Ok(())
    }

    /// Stages the tail entry and the file's next sequence for the next
    /// publication, when records were written since the last one staged.
    /// Both are always the same range at the same place.
    pub(crate) fn stage_tail(
        &mut self,
        engine: &mut RingStore,
        store: &mut dyn TileStore,
        next_sequence: u64,
    ) -> Result<()> {
        if !self.unstaged {
            return Ok(());
        }
        self.tail.check(next_sequence)?;
        // 32 bytes, or 64 with the chain head; the area reserves both.
        let mut entry = [0u8; crate::width::small(TAIL_ENTRY_LEN + TAIL_HEAD_LEN)];
        let entry = &mut entry[..crate::width::small(self.tail.len())];
        self.tail.encode(entry);
        engine.stage(
            store,
            self.area + LOG_NEXT_SEQUENCE_AT,
            &next_sequence.to_le_bytes(),
        )?;
        engine.stage(store, self.area + LOG_TAIL_AT, entry)?;
        self.region.tail = self.tail;
        self.region.next_sequence = next_sequence;
        self.unstaged = false;
        Ok(())
    }
}

/// What a handle reads a log region's stream through: the region's shape
/// and its chunk offsets. Allocated once when the handle opens; a chunk a
/// later publication (or this writer) adds is set in place.
#[derive(Debug)]
pub(crate) struct StreamMap {
    geom: LogGeom,
    /// The payload offset of each chunk's first region record, 0 where the
    /// handle does not know the chunk.
    chunks: [AtomicU64; CHUNKS],
}

impl StreamMap {
    /// A map of `region`'s chunks.
    pub(crate) fn new(region: &LogRegion) -> Self {
        let map = Self {
            geom: region.layout.geom,
            chunks: [const { AtomicU64::new(0) }; CHUNKS],
        };
        map.adopt(region);
        map
    }

    /// Takes every chunk offset `region` has. An offset is written once, so
    /// this never changes one the map already holds.
    pub(crate) fn adopt(&self, region: &LogRegion) {
        for (k, slot) in (0u64..).zip(self.chunks.iter()) {
            let base = region.chunk(k);
            if base != 0 {
                slot.store(base, Ordering::Relaxed);
            }
        }
    }

    /// Fills `buf` with the stream bytes at `position`, reading the file
    /// through `read_at` a piece at a time. The caller bounds the range by
    /// the end its snapshot shows.
    pub(crate) fn read(
        &self,
        read_at: &mut dyn FnMut(u64, &mut [u8]) -> Result<()>,
        position: u64,
        buf: &mut [u8],
    ) -> Result<()> {
        pieces(
            &self.geom,
            position,
            buf.len() as u64,
            &mut |place, done, n| {
                let base = usize::try_from(place.chunk)
                    .ok()
                    .and_then(|k| self.chunks.get(k))
                    .map_or(0, |slot| slot.load(Ordering::Relaxed));
                let at = self
                    .geom
                    .offset(base, place)
                    .ok_or(damaged("log region position is not in the file"))?;
                let from = crate::width::index(done)?;
                let to = from + crate::width::index(n)?;
                read_at(at, &mut buf[from..to])
            },
        )
    }
}

/// The stream maps of every log region of a file: the shared one first,
/// then one per own region. Allocated once when the handle opens, sized by
/// the format's declared own regions.
#[derive(Debug)]
pub(crate) struct LogMaps {
    maps: Box<[StreamMap]>,
}

impl LogMaps {
    /// The maps of `regions`, the shared region first.
    pub(crate) fn new(regions: &[LogRegion]) -> Result<Self> {
        let mut maps = Vec::new();
        maps.try_reserve_exact(regions.len())
            .map_err(|_| Error::AllocationFailed {
                resource: "log region maps",
                requested: (regions.len() * std::mem::size_of::<StreamMap>()) as u64,
            })?;
        maps.extend(regions.iter().map(StreamMap::new));
        Ok(Self {
            maps: maps.into_boxed_slice(),
        })
    }

    /// How many regions the file has.
    pub(crate) fn len(&self) -> usize {
        self.maps.len()
    }

    /// The map of region `index`.
    pub(crate) fn map(&self, index: u8) -> Result<&StreamMap> {
        self.maps
            .get(usize::from(index))
            .ok_or(damaged("record offset names no log region of the file"))
    }

    /// Takes every chunk offset `region` (region `index`) has.
    pub(crate) fn adopt(&self, index: u8, region: &LogRegion) {
        if let Some(map) = self.maps.get(usize::from(index)) {
            map.adopt(region);
        }
    }

    /// Fills `buf` with the bytes at record offset `offset`: the region it
    /// names, at the position it names. The caller bounds the range by the
    /// end its snapshot shows for that region.
    pub(crate) fn read(
        &self,
        read_at: &mut dyn FnMut(u64, &mut [u8]) -> Result<()>,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<()> {
        use super::log_region::{position_of, region_of};
        self.map(region_of(offset))?
            .read(read_at, position_of(offset), buf)
    }
}

#[cfg(test)]
#[path = "log_io_tests.rs"]
mod tests;
