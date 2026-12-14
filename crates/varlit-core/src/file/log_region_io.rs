//! A shared log region on a native file: where the log records of a format
//! that declares `log_storage: region` go, and those of a new file of a
//! format that can hold one and declares nothing (see
//! `docs/design/log-as-matrix.md`).
//!
//! In such a file every log record is written into the region, a byte
//! stream published through the file's write-ahead ring, instead of at the
//! end of the file. The ring is the matrix's in a format with matrix
//! blocks, whose metadata record holds the region's area; in a format with
//! keyed storage and no matrix it is keyed storage's own ring, and the area
//! is the end of the keyed storage metadata record. Everything here works
//! from three things either gives: where the area is, the ring, and a read
//! of the file as the handle's generation shows it. The handle's record snapshot is then a **view of the stream**
//! ([`SnapshotFile::stream_view`]): record offsets are stream positions,
//! the snapshot's length is the region's end, and a read is split at region
//! record and chunk boundaries below every record read path, which stay as
//! they are. The file itself, where storage records (the matrix, the ring,
//! the region's chunks, keyed pages) are still appended, is kept as
//! [`LogHandle::linear`].
//!
//! A record is visible to readers when it is published: the handle's `sync`
//! stages the region's tail entry and the file's next sequence into the same
//! ring publication as matrix and keyed changes. A writer reads its own
//! records at once. After a crash the region ends at the last published
//! tail entry and the next writer writes over what lies past it.
//!
//! The handle's state for the region is fixed: the writer's
//! [`LogWriter`] inline, and one [`StreamMap`] allocated when the handle
//! attaches the region. Pushes, syncs and reads allocate nothing for it.

use super::matrix_tiles_io::{FileTiles, FileTilesRead};
use super::*;
use crate::matrix_tiles::log_io::{LogWriter, StreamMap};
use crate::matrix_tiles::log_region::{LogBounds, LogRegion, read_log_region};
use crate::matrix_tiles::ring_store::RingStore;
use crate::matrix_tiles::store::TileSource;
use crate::matrix_tiles::wal::{MAX_SEGMENTS, SEGMENT_STAMP};
use crate::snapshot::WrittenThrough;

/// Matrix blocks whose tiles a region's chunks are held clear of: the
/// first this many of a format's blocks.
const TAKEN_TILE_REGIONS: usize = 8;
/// Entries of the storage a region's chunks are held clear of: the metadata
/// record, two of keyed storage, the tile regions and the ring's records.
const TAKEN: usize = 3 + TAKEN_TILE_REGIONS + MAX_SEGMENTS;

/// A handle's state of its file's shared log region.
#[derive(Debug)]
pub(super) struct LogHandle {
    /// The single writer's state; `None` on a read-only handle.
    writer: Option<LogWriter>,
    /// The file itself, as far as this handle's storage records reach: what
    /// an append of a storage record extends.
    pub(super) linear: SnapshotFile,
    /// What the region's stream is read through. Allocated once, here.
    map: crate::fallible::Arc<StreamMap>,
}

/// What a region file answers a call it does not support with.
pub(super) const fn log_region_refusal(what: &'static str) -> Error {
    Error::InvalidFormatSpec(what)
}

impl VarlitFile {
    /// Whether this handle's log records live in a shared log region.
    pub(super) const fn has_log_region(&self) -> bool {
        self.log.is_some()
    }

    /// Refuses `what` on a file whose log is a region.
    pub(super) fn refuse_with_log_region(&self, what: &'static str) -> Result<()> {
        if matches!(self.spec.log_storage(), crate::LogStorage::Region) {
            return Err(log_region_refusal(what));
        }
        Ok(())
    }

    /// Where a walk of this handle's log records starts: the start of the
    /// append log, or stream position 0 of a log region.
    pub(super) fn record_log_start(&self) -> Result<u64> {
        if self.log.is_some() {
            Ok(0)
        } else {
            append_log_start_for_file(self)
        }
    }

    /// The end of the file as this handle's own appends left it: where the
    /// next storage record goes.
    pub(super) fn linear_len(&self) -> u64 {
        self.log
            .as_ref()
            .map_or(self.snapshot.len(), |log| log.linear.len())
    }

    /// Where the file's log region area is, and the metadata record that
    /// holds it as `[start, end)` file offsets with its record header:
    /// storage no chunk of the region may share a byte with. The matrix's
    /// metadata record in a format with matrix blocks, else keyed
    /// storage's.
    fn log_region_place(&self) -> Result<(u64, (u64, u64))> {
        if self.log_region_in_keyed_meta() {
            return self.keyed_log_area();
        }
        let tiles = self.tiles.get().ok_or(Error::MatrixLayoutMissing)?;
        let area = tiles.log_area().ok_or(Error::InvalidMatrixLayout)?;
        Ok((area, tiles.meta_extent()))
    }

    /// The storage this handle knows the place of without reading the
    /// file, as `[start, end)` file offsets: what no chunk of the region
    /// may share a byte with. `record` is the metadata record that holds
    /// the region's area. With it: the write-ahead ring's first record and
    /// every segment it grew by, the tiles the first
    /// [`TAKEN_TILE_REGIONS`] matrix blocks were created with, and what
    /// open keyed storage knows (its metadata record and the block its
    /// pages are carved from). Unused entries are `(0, 0)`, which no chunk
    /// overlaps. Fixed size, on the stack.
    fn log_region_taken(&self, record: (u64, u64)) -> Result<[(u64, u64); TAKEN]> {
        let mut taken = [(0u64, 0u64); TAKEN];
        taken[0] = record;
        let (keyed, keyed_ring) = self.keyed_known_extents();
        taken[1..3].copy_from_slice(&keyed);
        let ring = match self.tiles.get() {
            Some(tiles) if !self.log_region_in_keyed_meta() => {
                for (block, slot) in taken[3..3 + TAKEN_TILE_REGIONS].iter_mut().enumerate() {
                    *slot = tiles.tile_region_extent(block).unwrap_or((0, 0));
                }
                Some(tiles.ring_place()?)
            }
            _ => keyed_ring,
        };
        if let Some(ring) = ring {
            let segments = &mut taken[3 + TAKEN_TILE_REGIONS..];
            segments[0] = (
                ring.base.saturating_sub(RECORD_HEADER_LEN),
                ring.base.saturating_add(ring.len),
            );
            for index in 1..ring.count.min(MAX_SEGMENTS) {
                let at = ring.segs[index];
                segments[index] = (
                    at.saturating_sub(SEGMENT_STAMP),
                    at.saturating_add(ring.seg_area()),
                );
            }
        }
        Ok(taken)
    }

    /// Reads `buf.len()` bytes at `at` as the generation of the ring that
    /// publishes the region shows them: this handle's writer's own view,
    /// or its reader's snapshot.
    fn read_log_generation(&self, at: u64, buf: &mut [u8]) -> Result<()> {
        if self.log_region_in_keyed_meta() {
            return self.read_keyed_generation(at, buf);
        }
        let tiles = self.tiles.get().ok_or(Error::MatrixLayoutMissing)?;
        tiles.read_generation(&FileTilesRead(&self.file), at, buf)
    }

    /// Runs `op` on the ring that publishes the region, with this file as
    /// its store: the matrix writer's ring, or keyed storage's own.
    fn with_log_ring<R>(
        &mut self,
        op: impl FnOnce(&mut RingStore, &mut FileTiles<'_>) -> Result<R>,
    ) -> Result<R> {
        if self.log_region_in_keyed_meta() {
            return self.with_keyed_ring(op);
        }
        let mut tiles = self.tiles.take().ok_or(Error::MatrixLayoutMissing)?;
        let result = match tiles.ring_mut() {
            Ok(ring) => op(ring, &mut FileTiles::new(self)),
            Err(error) => Err(error),
        };
        let _ = self.tiles.set(tiles);
        result
    }

    /// The file's log region as this handle's generation shows it, read
    /// from the region area: what an open attaches, a follow adopts and
    /// `diagnose_file` reports. Two reads into buffers on the stack.
    fn read_log_region_now(&self) -> Result<LogRegion> {
        let (area, extent) = self.log_region_place()?;
        let taken = self.log_region_taken(extent)?;
        let bounds = LogBounds {
            file_len: FileTilesRead(&self.file).len()?,
            taken: &taken,
        };
        read_log_region(
            area,
            &mut |at, buf| self.read_log_generation(at, buf),
            &bounds,
        )
    }

    /// Attaches the file's log region once the engine whose ring publishes
    /// it is open (the matrix, or keyed storage in a file without one):
    /// reads the region area as this handle's generation shows it and turns
    /// the record snapshot into a view of the region's stream. A writer
    /// continues at the published end; a reader sees up to it.
    pub(super) fn attach_log_region(&mut self) -> Result<()> {
        if !matches!(self.spec.log_storage(), crate::LogStorage::Region) || self.log.is_some() {
            return Ok(());
        }
        let (area, _) = self.log_region_place()?;
        let region = self.read_log_region_now()?;
        // The schema hash already tells a chained format from one without;
        // the area's own flag must say the same.
        if region.layout.chained != self.spec.hash_chain().is_some() {
            return Err(log_region_refusal(
                "the file's log region and the format disagree on a hash chain",
            ));
        }
        let writer = if self.mode == OpenMode::ReadWrite {
            Some(LogWriter::resume(area, region)?)
        } else {
            None
        };
        let map = crate::fallible::try_arc(StreamMap::new(&region))?;
        let linear = self.snapshot.clone();
        let view = linear.stream_view(&map, region.tail.end);
        let records = crate::width::index(region.tail.records)?;
        self.spec
            .read_limits
            .check(ReadLimitKey::Records, region.tail.records)?;
        self.index = ResidentIndex::none_retained_counting(view.clone(), self.spec, records);
        self.snapshot = view;
        // The file's next sequence is the larger of what its storage
        // records reached and what the region published: a chunk appended
        // by a publication that never committed took a sequence too.
        if writer.is_some()
            && let SequenceState::Available(linear_next) = self.sequence_state
        {
            self.sequence_state = SequenceState::Available(linear_next.max(region.next_sequence));
        }
        self.block_tails_for_log_region();
        self.log = Some(LogHandle {
            writer,
            linear,
            map,
        });
        Ok(())
    }

    /// The block tails of a region file name no log record: the region
    /// keeps no per-block chain. Only storage records keep theirs.
    fn block_tails_for_log_region(&mut self) {
        self.last_resident_block_id = None;
    }

    /// Runs `op` on the region's writer with the ring that publishes it and
    /// this file as its store. The writer is held inline and copied out for the
    /// call, so the handle still knows its file has a region while a chunk
    /// is appended.
    fn with_log_writer<R>(
        &mut self,
        op: impl FnOnce(&mut LogWriter, &mut RingStore, &mut FileTiles<'_>) -> Result<R>,
    ) -> Result<R> {
        let mut writer = self
            .log
            .as_ref()
            .and_then(|log| log.writer)
            .ok_or_else(|| {
                // Built only when refused: an I/O error with a message
                // allocates.
                Error::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "file was opened read-only",
                ))
            })?;
        let result = self.with_log_ring(|ring, store| op(&mut writer, ring, store));
        if let Some(log) = self.log.as_mut() {
            // A chunk the call appended is one the handle's reads may reach.
            log.map.adopt(writer.region());
            log.writer = Some(writer);
        }
        result
    }

    /// Stages the region's tail entry and the file's next sequence into the
    /// ring's open generation, when records were written since the last
    /// one staged: the publication that follows publishes them with every
    /// matrix and keyed change, or none of it.
    pub(super) fn stage_log_region_tail(&mut self) -> Result<()> {
        let unstaged = self
            .log
            .as_ref()
            .and_then(|log| log.writer.as_ref())
            .is_some_and(LogWriter::has_unstaged);
        if !unstaged {
            return Ok(());
        }
        let next_sequence = match self.sequence_state {
            SequenceState::Available(next) => next,
            SequenceState::Exhausted => return Err(Error::SequenceExhausted),
        };
        self.with_log_writer(|writer, ring, store| writer.stage_tail(ring, store, next_sequence))
    }

    /// Sets the hash chain head the region's next tail entry carries.
    pub(super) fn set_log_region_head(&mut self, head: [u8; 32]) -> Result<()> {
        self.log
            .as_mut()
            .and_then(|log| log.writer.as_mut())
            .ok_or(Error::InvalidFormatSpec(
                "the file has no log region writer",
            ))?
            .set_head(head)
    }

    /// The log region of this handle's file, `None` when the file has none:
    /// the region as last published for a reader, and with the chunks staged
    /// since for the writer. For reports; nothing is kept.
    pub(crate) fn log_region_state(&self) -> Result<Option<LogRegion>> {
        match self.log.as_ref() {
            None => Ok(None),
            Some(log) => match log.writer.as_ref() {
                Some(writer) => Ok(Some(*writer.region())),
                None => self.read_log_region_now().map(Some),
            },
        }
    }

    /// Moves a reader's view of the region to the generation of the ring
    /// that publishes it, after that followed a publication. Returns the stream bytes the view grew
    /// by.
    /// The records and bytes the newest published log region holds past
    /// this handle's end: what [`Self::follow_log_region`] would adopt.
    pub(super) fn log_region_behind(&self) -> Result<(u64, u64)> {
        if self.log.is_none() {
            return Ok((0, 0));
        }
        let region = self.read_log_region_now()?;
        let from = self.snapshot.len();
        if region.tail.end < from {
            return Err(Error::InvalidCanonicalEncoding("log region end moved back"));
        }
        let held = u64::try_from(self.index.len()).unwrap_or(u64::MAX);
        Ok((
            region.tail.records.saturating_sub(held),
            region.tail.end - from,
        ))
    }

    pub(super) fn follow_log_region(&mut self) -> Result<u64> {
        let Some(log) = self.log.as_ref() else {
            return Ok(0);
        };
        let region = self.read_log_region_now()?;
        let from = self.snapshot.len();
        if region.tail.end < from {
            return Err(Error::InvalidCanonicalEncoding("log region end moved back"));
        }
        log.map.adopt(&region);
        if region.tail.end == from {
            return Ok(0);
        }
        self.spec
            .read_limits
            .check(ReadLimitKey::Records, region.tail.records)?;
        let view = log.linear.stream_view(&log.map, region.tail.end);
        let records = crate::width::index(region.tail.records)?;
        self.index = ResidentIndex::none_retained_counting(view.clone(), self.spec, records);
        self.snapshot = view;
        Ok(region.tail.end - from)
    }
}

impl FileMutationPermit<'_> {
    /// Appends one framed user record to the log region, at its end: the
    /// header and footer the append log would have written, with the
    /// record's stream position where that has its file offset. The bytes
    /// go from the caller's buffer into the region, split at region record
    /// and chunk boundaries; a record of any length is written.
    ///
    /// Nothing is rolled back when the write fails: the region's end does
    /// not move, and what was written lies past it, where the next append
    /// writes over it.
    pub(super) fn write_log_region_record(
        &mut self,
        block_id: u32,
        block_version: u16,
        flags: u16,
        uncompressed_len_hint: u32,
        payload: &[u8],
    ) -> Result<AppendInfo> {
        let payload_len = payload.len() as u64;
        let overflow = Error::ResourceArithmeticOverflow {
            resource: "log region length",
        };
        let record_count =
            self.index
                .len()
                .checked_add(1)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "record count",
                })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::Records, record_count as u64)?;
        let index_slot = self.index.reserve(|| index_bytes_for_count(record_count))?;
        let record_offset = self.snapshot.len();
        let payload_offset = record_offset
            .checked_add(RECORD_HEADER_LEN)
            .ok_or(overflow)?;
        let overflow = Error::ResourceArithmeticOverflow {
            resource: "log region length",
        };
        let payload_end = payload_offset.checked_add(payload_len).ok_or(overflow)?;
        let overflow = Error::ResourceArithmeticOverflow {
            resource: "log region length",
        };
        let footer_len = record_footer_len(self.spec);
        let end = payload_end.checked_add(footer_len).ok_or(overflow)?;
        // The chunks the record reaches, before its sequence is taken: a
        // chunk is a record of the file and takes a sequence of its own.
        self.reserve_log_region(record_offset, end - record_offset)?;
        let sequence = self.sequence_state.available()?;
        // The region keeps no per-block or per-key chain: a format that
        // asks for one is refused when it is validated.
        let footer = if self.spec.spec_needs_record_footer() {
            Some(encode_record_footer(RecordFooterFields {
                prev_same_block_offset: None,
                prev_same_key_offset: None,
                mutable_flags: 0,
            })?)
        } else {
            None
        };
        let header = RecordHeaderFields {
            block_id,
            block_version,
            flags,
            sequence,
            payload_len,
            checksum: 0,
            uncompressed_len_hint,
        };
        let footer_bytes = footer.as_ref().map_or(&[][..], |bytes| &bytes[..]);
        let checksum =
            checksum_record_fields(self.spec, record_offset, header, payload, footer_bytes)?;
        let header_bytes = encode_native_record_header(
            RecordHeaderFields { checksum, ..header },
            record_offset,
            footer_len,
        )?;
        let writer: &mut VarlitFile = &mut *self;
        writer.with_log_writer(|log, ring, store| {
            log.write(ring, store, record_offset, &header_bytes)?;
            log.write(ring, store, payload_offset, payload)?;
            log.write(ring, store, payload_end, footer_bytes)?;
            log.note_appended(end, 1, record_offset, sequence)
        })?;
        let entry = RecordIndexEntry {
            block_id,
            block_version,
            flags,
            sequence,
            record_offset,
            payload_offset,
            payload_len,
            checksum,
            uncompressed_len_hint,
            footer_offset: footer.is_some().then_some(payload_end),
            prev_same_block_offset: None,
            prev_same_key_offset: None,
            mutable_flags: 0,
            committed: true,
        };
        let info = AppendInfo::from(&entry);
        self.note_log_region_appended(end)?;
        self.index.install(index_slot, &entry);
        self.immediate_state.note_unsynced();
        self.publish_sequence(sequence);
        Ok(info)
    }

    /// Appends the chunks the `len` stream bytes at `position` reach.
    pub(super) fn reserve_log_region(&mut self, position: u64, len: u64) -> Result<()> {
        let writer: &mut VarlitFile = &mut *self;
        writer.with_log_writer(|log, ring, store| log.reserve(ring, store, position, len))
    }

    /// Extends this writer's own view of the region to `end`, the stream
    /// position its newest record ends at.
    fn note_log_region_appended(&mut self, end: u64) -> Result<()> {
        let view = self
            .snapshot
            .with_written_len(WrittenThrough::after_write(end))?;
        self.snapshot = view;
        let snapshot = self.snapshot.clone();
        self.index.rebind(snapshot);
        Ok(())
    }

    /// Appends a staged chunk of `records` framed records (`bytes`, laid
    /// out for stream position `start`) to the log region with one pass
    /// over the caller's buffer. The newest record starts at
    /// `newest_start` and carries `newest_sequence`.
    pub(super) fn write_log_region_chunk(
        &mut self,
        start: u64,
        bytes: &[u8],
        records: u64,
        newest_start: u64,
        newest_sequence: u64,
    ) -> Result<()> {
        let end =
            start
                .checked_add(bytes.len() as u64)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "log region length",
                })?;
        let writer: &mut VarlitFile = &mut *self;
        writer.with_log_writer(|log, ring, store| {
            log.write(ring, store, start, bytes)?;
            log.note_appended(end, records, newest_start, newest_sequence)
        })?;
        self.note_log_region_appended(end)
    }
}
