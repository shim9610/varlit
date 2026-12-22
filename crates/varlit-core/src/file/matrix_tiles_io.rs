//! The tile engine's store: this file's append log.
//!
//! Matrix storage records are appended through the ordinary record writer
//! (so they are framed, sequenced, anchored and counted like every record)
//! with [`RECORD_FLAG_IN_PLACE`], and then changed in place through the
//! primary handle, which steps around anchors.

use super::*;
use crate::matrix_tiles::RecordKind;
use crate::matrix_tiles::api::TiledMatrix;
use crate::matrix_tiles::store::{TileSource, TileStore};

/// The writer's store: appends records, overwrites them, syncs the file.
pub(super) struct FileTiles<'a> {
    file: &'a mut VarlitFile,
    /// Whether a record was appended since this store was handed out.
    pub(super) appended: bool,
}

impl<'a> FileTiles<'a> {
    /// The in-place storage engines' store over `file`.
    pub(super) const fn new(file: &'a mut VarlitFile) -> Self {
        Self {
            file,
            appended: false,
        }
    }
}

impl TileSource for FileTiles<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.file.file.read_logical_exact(offset, buf)
    }
    fn len(&self) -> Result<u64> {
        Ok(self.file.file.len()?)
    }
    fn will_need(&self, offset: u64, len: u64) {
        self.file.file.will_need(offset, len);
    }
}

#[cfg(feature = "__test-fault-injection")]
std::thread_local! {
    /// In-place writes of the storage engines that succeed before the next
    /// one fails: `None` when none is armed.
    static TILE_WRITE_FAILURE_AFTER: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// Arms (`Some(writes)`) or disarms an injected failure of the in-place
/// write that follows `writes` successful ones on this thread.
#[cfg(feature = "__test-fault-injection")]
pub(super) fn arm_tile_write_failure(after: Option<u64>) {
    TILE_WRITE_FAILURE_AFTER.with(|armed| armed.set(after));
}

/// Fails this in-place write when an injected failure is due. Inert without
/// the `__test-fault-injection` feature.
#[inline]
fn take_injected_tile_write_failure() -> Result<()> {
    #[cfg(feature = "__test-fault-injection")]
    {
        let fail = TILE_WRITE_FAILURE_AFTER.with(|armed| match armed.get() {
            Some(0) => {
                armed.set(None);
                true
            }
            Some(left) => {
                armed.set(Some(left - 1));
                false
            }
            None => false,
        });
        if fail {
            return Err(Error::Io(std::io::Error::other(
                "injected in-place write failure",
            )));
        }
    }
    Ok(())
}

impl TileStore for FileTiles<'_> {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.file.check_write()?;
        take_injected_tile_write_failure()?;
        self.file.file.overwrite_matrix_bytes(offset, bytes)
    }

    fn append_zeroed(&mut self, kind: RecordKind, prefix: &[u8], len: u64) -> Result<u64> {
        let info =
            self.file
                .ensure_write()?
                .append_zeroed_matrix_record(kind.version(), prefix, len)?;
        self.appended = true;
        Ok(info.payload_offset)
    }

    fn append_hole(&mut self, kind: RecordKind, len: u64) -> Result<(u64, u64)> {
        let info = self
            .file
            .ensure_write()?
            .append_hole_matrix_record(kind.version(), len)?;
        self.appended = true;
        let footer = if info.footer_offset.is_some() {
            crate::file::RECORD_FOOTER_LEN
        } else {
            0
        };
        Ok((
            info.payload_offset,
            info.payload_offset - info.record_offset + footer,
        ))
    }

    fn record_limit(&self) -> u64 {
        match self.file.spec.read_limits.max_record_payload_len {
            crate::format::ReadLimit::Finite(limit) => limit,
            _ => u64::MAX,
        }
    }

    fn sync(&mut self) -> Result<()> {
        // A marker format makes appended records part of the log only at a
        // commit point; matrix records must never sit past one, where a
        // recovery would cut them off from the ring that points at them.
        if self.appended {
            self.file.close_matrix_commit_point()?;
            self.appended = false;
        }
        // `sync_data`: it makes the data and everything needed to read it
        // back durable, a grown length included. Timestamps are not part of
        // what a publication promises, and a full `sync_all` would commit
        // them to the filesystem journal on every publication.
        self.file.file.sync_data()?;
        Ok(())
    }
}

/// A reader's source: positional reads of the primary handle.
pub(super) struct FileTilesRead<'a>(pub(super) &'a RecordFile);

impl TileSource for FileTilesRead<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.0.read_logical_exact(offset, buf)
    }
    fn len(&self) -> Result<u64> {
        Ok(self.0.len()?)
    }
    fn will_need(&self, offset: u64, len: u64) {
        self.0.will_need(offset, len);
    }
}

impl VarlitFile {
    /// Runs `op` on the tiled matrix with this file as its store. A writer
    /// that has not opened its matrix yet opens it here.
    pub(super) fn with_tiles<R>(
        &mut self,
        op: impl FnOnce(&mut TiledMatrix, &mut FileTiles<'_>) -> Result<R>,
    ) -> Result<R> {
        self.ensure_tiles_writer()?;
        let mut tiles = self.tiles.take().ok_or(Error::MatrixLayoutMissing)?;
        let mut store = FileTiles {
            file: self,
            appended: false,
        };
        let result = op(&mut tiles, &mut store);
        let _ = self.tiles.set(tiles);
        result
    }

    /// The tiled matrix and a source to read it through. A handle that has
    /// not opened its matrix yet opens it for reading here.
    pub(super) fn tiles_read(&self) -> Result<(&TiledMatrix, FileTilesRead<'_>)> {
        if !self.spec.has_matrix_blocks() {
            return Err(Error::MatrixLayoutMissing);
        }
        if self.tiles.get().is_none() {
            let (meta, record_len) = self.matrix_meta_record()?;
            let opened =
                TiledMatrix::open_reader(self.spec, &FileTilesRead(&self.file), meta, record_len)?;
            let _ = self.tiles.set(opened);
        }
        let tiles = self.tiles.get().ok_or(Error::MatrixLayoutMissing)?;
        Ok((tiles, FileTilesRead(&self.file)))
    }

    /// Opens this handle's matrix now: a writer for a writable handle, a
    /// reader whose snapshot is the generation published at this moment.
    pub(super) fn open_tiles_now(&mut self) -> Result<()> {
        self.check_keyed_storage_created()?;
        if !self.spec.has_matrix_blocks() {
            // Without a matrix a log region is published through keyed
            // storage's ring: that opens now, and the region is read as
            // its generation shows it.
            if self.log_region_in_keyed_meta() {
                self.open_keyed_now()?;
                return self.attach_log_region();
            }
            // A writable handle opens keyed storage's writer now, replaying
            // the ring, so that its reads show what the ring published: a
            // publication whose barrier passed and whose ring header a crash
            // lost is adopted before the first read, not at the first write
            // (a reader's view of the file would show the one before, and a
            // value read through it and written back would undo the
            // adopted one).
            if self.mode == OpenMode::ReadWrite && self.spec.keyed_storage.is_some() {
                self.open_keyed_now()?;
            }
            return Ok(());
        }
        if self.mode == OpenMode::ReadWrite {
            self.ensure_tiles_writer()?;
            // Keyed storage on the matrix's ring is opened with it: a
            // writer's keyed reads go through the ring it shares.
            self.ensure_keyed_writer_on_matrix()?;
        } else {
            self.tiles_read().map(drop)?;
        }
        // A log region is read as the matrix's generation shows it.
        self.attach_log_region()
    }

    /// Writes zeros over the free space of each write-ahead ring this
    /// writable handle opened a writer of, once its open has checked
    /// everything else, so that an open it refuses leaves the file as it
    /// was (issue #121). A ring whose writer opens later is cleared before
    /// its first frame instead. Does nothing on a read-only handle.
    pub(super) fn clear_ring_free_space(&mut self) -> Result<()> {
        if self.mode != OpenMode::ReadWrite {
            return Ok(());
        }
        if self.tiles.get().is_some_and(TiledMatrix::is_writer)
            && let Some(mut tiles) = self.tiles.take()
        {
            let result = match tiles.ring_mut() {
                Ok(ring) => ring.clear_free_space(&mut FileTiles::new(self)),
                Err(error) => Err(error),
            };
            let _ = self.tiles.set(tiles);
            result?;
        }
        self.clear_keyed_ring_free_space()
    }

    /// Records the file's length in the write-ahead ring when the log holds
    /// records the ring does not know of, so that the sync that acknowledges
    /// them leaves a ring header past them: recovery cuts what a power loss
    /// tore past the length the ring names. Does nothing in a file whose ring
    /// does not bound its log ([`FormatSpec::ring_bounds_the_log`]) or that
    /// appended nothing but storage since. Costs one barrier when it writes.
    pub(super) fn cover_log_records(&mut self) -> Result<()> {
        let newest = self
            .block_tails
            .as_slice()
            .iter()
            .filter(|(block_id, _)| *block_id != MATRIX_TILE_BLOCK_ID)
            .map(|(_, offset)| *offset)
            .max();
        let Some(newest) = newest else {
            return Ok(());
        };
        if !self.spec.ring_bounds_the_log() {
            return Ok(());
        }
        if self.spec.has_matrix_blocks() {
            return self.with_tiles(|tiles, store| {
                let ring = tiles.ring_mut()?;
                if newest < ring.recorded_len() {
                    return Ok(());
                }
                ring.record_len(store)
            });
        }
        self.with_keyed_writer(|_, ring, store| {
            if newest < ring.recorded_len() {
                return Ok(());
            }
            ring.record_len(store)
        })
    }

    /// Opens the matrix as its writer, replaying the ring, when this is a
    /// writable handle that has not yet.
    pub(super) fn ensure_tiles_writer(&mut self) -> Result<()> {
        if !self.spec.has_matrix_blocks() || self.mode != OpenMode::ReadWrite {
            return Ok(());
        }
        if self.tiles.get().is_some_and(TiledMatrix::is_writer) {
            return Ok(());
        }
        let _ = self.tiles.take();
        let spec = self.spec;
        let (meta, record_len) = self.matrix_meta_record()?;
        let mut store = FileTiles {
            file: self,
            appended: false,
        };
        let tiles = TiledMatrix::open_writer(spec, &mut store, meta, record_len)?;
        let _ = self.tiles.set(tiles);
        Ok(())
    }

    /// The payload offset of a matrix's metadata record: the first record
    /// of the append log.
    pub(super) fn matrix_meta_offset(&self) -> Result<u64> {
        Ok(append_log_start_for_file(self)? + RECORD_HEADER_LEN)
    }

    /// The matrix metadata record of an existing file: its payload offset
    /// and the payload length its record header gives. An open holds the
    /// layout it computes from the stored extents to that length, so no
    /// flag or aux offset it derives lies past the record.
    pub(super) fn matrix_meta_record(&self) -> Result<(u64, u64)> {
        let meta = self.matrix_meta_offset()?;
        let mut header = [0u8; crate::width::small(RECORD_HEADER_LEN)];
        self.file
            .read_logical_exact(meta - RECORD_HEADER_LEN, &mut header)?;
        let entry = read_record_header(
            &mut std::io::Cursor::new(&header[..]),
            self.spec,
            meta - RECORD_HEADER_LEN,
        )?;
        validate_record_entry(&self.spec, &entry)?;
        if entry.block_id != MATRIX_TILE_BLOCK_ID {
            return Err(Error::InvalidMatrixLayout);
        }
        Ok((meta, entry.payload_len))
    }

    /// Lays out a new tiled matrix as the first records of this file's log.
    pub(super) fn create_tiles(
        &mut self,
        dims: &MatrixDimensions,
        creation_id: [u8; MATRIX_CREATION_NONCE_LEN],
    ) -> Result<()> {
        let spec = self.spec;
        let expected = self.matrix_meta_offset()?;
        let mut store = FileTiles {
            file: self,
            appended: false,
        };
        let tiles = TiledMatrix::create(spec, dims, creation_id, &mut store)?;
        if tiles.meta != expected {
            return Err(Error::InvalidMatrixLayout);
        }
        let _ = self.tiles.set(tiles);
        Ok(())
    }

    /// Whether this writer holds matrix changes not yet published.
    pub(super) fn matrix_is_dirty(&self) -> bool {
        self.tiles.get().is_some_and(TiledMatrix::is_dirty)
    }

    /// Publishes staged matrix changes, if any: one barrier.
    pub(super) fn publish_tiles(&mut self) -> Result<()> {
        if !self.tiles.get().is_some_and(TiledMatrix::is_dirty) {
            return Ok(());
        }
        self.with_tiles(|tiles, store| tiles.publish(store).map(drop))
    }

    /// Closes a commit point before matrix records become durable, so a
    /// marker format never leaves them past its last marker.
    pub(super) fn close_matrix_commit_point(&mut self) -> Result<()> {
        if self.spec.commit_policy.is_transaction_marker()
            && self.has_uncommitted_since_last_commit()
        {
            self.write_commit_marker()?;
            self.close_commit_point();
        }
        Ok(())
    }
}
