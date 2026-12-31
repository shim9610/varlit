//! Bounded keyed storage on a native file: keyed blocks stored once per key
//! in the file's record heap (see `crate::keyed_heap`), for formats that
//! declare [`KeyedStorage`](crate::KeyedStorage).
//!
//! The heap's metadata is the first record of the log. A writable handle
//! opens the heap as its writer; a read-only handle as a reader of the
//! generation published when it first reads. What a writer puts is visible
//! to itself at once and to readers once it is published: by
//! [`VarlitFile::sync`], or earlier by a put or remove that ends a round
//! (one that filled the change budget or the ring), which publishes
//! everything staged up to and including it. A file with a shared log
//! region ends no round: the ring also publishes the region's records,
//! which only `sync` stages, so `sync` alone publishes.
//!
//! In a format that also declares matrix blocks, the heap's metadata follows
//! the matrix's (the matrix metadata records its offset) and the heap uses
//! the matrix's ring: its writer borrows the matrix writer's ring, its reader
//! the matrix reader's ring reader, and only `sync` publishes, both engines
//! in one generation.
//!
//! In a format with keyed storage, no matrix and a shared log region
//! (`log_storage: region`), the heap's metadata record ends in the region's
//! area and the region is published through the heap's own ring
//! (`log_region_io.rs`): the keyed writer, or a reader of the generation
//! published then, opens with the handle.

use super::matrix_tiles_io::{FileTiles, FileTilesRead};
use super::*;
use crate::keyed_heap::DEFAULT_RING_BYTES;
use crate::keyed_heap::heap::{KeyedHeap, Tuning};
use crate::keyed_heap::reader::KeyedReader;
use crate::matrix_tiles::ring_store::RingStore;
use crate::matrix_tiles::store::{TileSource, TileStore};
use crate::matrix_tiles::view::RingReader;
use crate::matrix_tiles::wal::Ring;

/// Keyed storage's writer: the heap and, unless the format also declares a
/// matrix whose ring it shares, its own ring.
pub(super) struct KeyedWriter {
    heap: KeyedHeap,
    ring: Option<RingStore>,
    /// The order a batch put or remove is applied in, a chunk of the batch
    /// at a time: each entry a key's first 12 bytes above the item's index
    /// in its chunk. Reserved when the writer opens, sized by
    /// `KeyedStorage::batch_order`; empty when that is 0.
    order: Box<[u128]>,
}

/// The order buffer a keyed writer reserves when it opens: `entries`
/// entries, nothing when 0.
fn order_buffer(entries: usize) -> Result<Box<[u128]>> {
    let mut order = Vec::new();
    order
        .try_reserve_exact(entries)
        .map_err(|_| Error::AllocationFailed {
            resource: "keyed batch order",
            requested: (entries as u64).saturating_mul(16),
        })?;
    order.resize(entries, 0);
    Ok(order.into_boxed_slice())
}

/// What [`apply_in_order`] asks of its caller for the batch item at an
/// index.
enum BatchStep {
    /// Encode its key and return [`key_prefix`] of it.
    Key(usize),
    /// Store (or remove) it.
    Apply(usize),
}

/// The order key of an encoded internal key: its first 12 bytes, zero
/// padded, in the high 96 bits.
fn key_prefix(key: &[u8]) -> u128 {
    let mut bytes = [0u8; 16];
    let n = key.len().min(12);
    bytes[..n].copy_from_slice(&key[..n]);
    u128::from_be_bytes(bytes)
}

/// Applies the `len` items of a batch a chunk of `order.len()` at a time,
/// each chunk sorted by its keys' first 12 bytes and, among equal
/// prefixes, by place in the batch: items whose keys are equal keep their
/// order, so the later of a repeated key is applied last. Chunks go in the
/// batch's order. An empty `order` applies the batch as given.
fn apply_in_order(
    len: usize,
    order: &mut [u128],
    step: &mut dyn FnMut(BatchStep) -> Result<u128>,
) -> Result<()> {
    if order.is_empty() {
        for index in 0..len {
            step(BatchStep::Apply(index))?;
        }
        return Ok(());
    }
    let mut first = 0usize;
    while first < len {
        let count = order.len().min(len - first);
        let entries = &mut order[..count];
        for (at, entry) in entries.iter_mut().enumerate() {
            let prefix = step(BatchStep::Key(first + at))?;
            *entry = (prefix & !u128::from(u32::MAX)) | at as u128;
        }
        // Unstable: it sorts in place, where a stable sort allocates. The
        // entries differ in their low 32 bits, so the order is total.
        entries.sort_unstable();
        for entry in entries.iter() {
            let [.., a, b, c, d] = entry.to_be_bytes();
            let at = crate::width::index(u64::from(u32::from_be_bytes([a, b, c, d])))?;
            step(BatchStep::Apply(first + at))?;
        }
        first += count;
    }
    Ok(())
}

/// Keyed storage's reader: its snapshot and, unless the matrix's ring reader
/// is shared, its own ring reader.
pub(super) struct KeyedRead {
    keyed: KeyedReader,
    ring: Option<RingReader>,
    /// On a shared ring, the generation the keyed state was last read at.
    adopted: u64,
}

/// One part of a keyed value read in parts (see
/// [`VarlitFile::read_keyed_value_parts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyedValuePart<'a> {
    /// The length of the whole encoded value.
    pub value_len: u64,
    /// Where this part starts in the value.
    pub offset: u64,
    /// The part's bytes: the value's bytes from `offset` on, in the
    /// caller's buffer.
    pub bytes: &'a [u8],
}

pub(super) enum KeyedEngine {
    Writer(Box<KeyedWriter>),
    Reader(Box<std::cell::RefCell<KeyedRead>>),
}

impl std::fmt::Debug for KeyedEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Writer(_) => "KeyedEngine::Writer",
            Self::Reader(_) => "KeyedEngine::Reader",
        })
    }
}

impl VarlitFile {
    /// Lays out empty keyed storage as the first record of a new file, when
    /// the format declares it and no matrix.
    pub(super) fn create_keyed_storage(&mut self) -> Result<()> {
        let Some(keyed) = self.spec.keyed_storage else {
            return Ok(());
        };
        if self.spec.has_matrix_blocks() {
            return Ok(());
        }
        let expected = self.keyed_meta_offset()?;
        // The ring is one record: the default fits the record payload limit
        // (a declared ring past it is refused by `FormatSpec::validate`).
        let ring = self
            .spec
            .ring_bytes()
            .unwrap_or(DEFAULT_RING_BYTES.min(keyed_value_limit(self.spec) / 8 * 8));
        let tuning = self.keyed_tuning();
        let order = order_buffer(tuning.batch_order)?;
        let mut store = FileTiles::new(self);
        let (heap, mut ring) = KeyedHeap::create(
            &mut store,
            ring,
            keyed.free_space_permille,
            keyed.change_budget(),
            fresh_matrix_creation_nonce(),
            tuning,
        )?;
        if heap.meta != expected {
            return Err(Error::InvalidCanonicalEncoding(
                "keyed storage metadata is not the first record",
            ));
        }
        ring.set_growth_percent(self.spec.ring_growth_percent());
        ring.set_checkpoint_bytes(self.spec.checkpoint_bytes());
        let _ = self.keyed.set(KeyedEngine::Writer(Box::new(KeyedWriter {
            heap,
            ring: Some(ring),
            order,
        })));
        Ok(())
    }

    /// Lays out empty keyed storage on a new file's matrix ring, when the
    /// format declares both, and records its metadata offset in the
    /// matrix's metadata record.
    pub(super) fn create_keyed_storage_on_matrix(&mut self) -> Result<()> {
        let Some(keyed) = self.spec.keyed_storage else {
            return Ok(());
        };
        let tuning = self.keyed_tuning();
        let order = order_buffer(tuning.batch_order)?;
        let mut tiles = self.tiles.take().ok_or(Error::MatrixLayoutMissing)?;
        let result = (|| -> Result<KeyedHeap> {
            let field = tiles.keyed_meta_field().ok_or(Error::InvalidMatrixLayout)?;
            let mut store = FileTiles::new(self);
            let heap = KeyedHeap::create_on(
                &mut store,
                tiles.ring_mut()?,
                keyed.free_space_permille,
                keyed.change_budget(),
                tuning,
            )?;
            store.write_at(tiles.meta + field, &heap.meta.to_le_bytes())?;
            tiles.ring_mut()?.finish_creation(&mut store)?;
            Ok(heap)
        })();
        let _ = self.tiles.set(tiles);
        let heap = result?;
        let _ = self.keyed.set(KeyedEngine::Writer(Box::new(KeyedWriter {
            heap,
            ring: None,
            order,
        })));
        Ok(())
    }

    /// Whether keyed storage publishes through the matrix's ring.
    fn keyed_shares_ring(&self) -> bool {
        self.spec.keyed_storage.is_some() && self.spec.has_matrix_blocks()
    }

    /// Whether the file's log region area is in the keyed storage metadata
    /// record: a format with keyed storage, no matrix and
    /// `log_storage: region`. The region is then published through keyed
    /// storage's own ring.
    pub(super) fn log_region_in_keyed_meta(&self) -> bool {
        self.spec.keyed_storage.is_some()
            && !self.spec.has_matrix_blocks()
            && matches!(self.spec.log_storage(), crate::LogStorage::Region)
    }

    /// The file offset of the log region area in the keyed storage metadata
    /// record, and the record itself as `[start, end)` file offsets with
    /// its record header: storage no log region chunk may share a byte
    /// with.
    pub(super) fn keyed_log_area(&self) -> Result<(u64, (u64, u64))> {
        let meta = self.keyed_meta_offset()?;
        Ok((
            meta + crate::keyed_heap::META_LOG_AREA_AT,
            (
                meta.saturating_sub(RECORD_HEADER_LEN),
                meta.saturating_add(self.keyed_log_meta_len()),
            ),
        ))
    }

    /// The length of a keyed storage metadata record that ends in the
    /// file's log region areas: one per region.
    fn keyed_log_meta_len(&self) -> u64 {
        crate::keyed_heap::LOG_META_LEN.saturating_add(
            (self.spec.own_log_regions() as u64)
                .saturating_mul(crate::matrix_tiles::log_region::LOG_AREA_MAX_LEN),
        )
    }

    /// What this handle's open keyed storage knows the place of, as
    /// `[start, end)` file offsets: its metadata record, the block its
    /// pages are being carved from and, when it has a ring of its own, that
    /// ring. `(0, 0)` where it knows none: keyed storage not opened yet, or
    /// in use by the call this one is part of.
    pub(super) fn keyed_known_extents(&self) -> ([(u64, u64); 2], Option<Ring>) {
        let extents = |meta: u64, state: &crate::keyed_heap::State| {
            let record = (
                meta.saturating_sub(RECORD_HEADER_LEN),
                meta.saturating_add(crate::keyed_heap::META_LEN),
            );
            let block = match state.block_pages {
                0 => (0, 0),
                pages => (
                    state.block_at,
                    state
                        .block_at
                        .saturating_add(pages.saturating_mul(crate::keyed_heap::PAGE_BYTES)),
                ),
            };
            [record, block]
        };
        match self.keyed.get() {
            Some(KeyedEngine::Writer(writer)) => (
                extents(writer.heap.meta, writer.heap.state()),
                writer.ring.as_ref().map(|ring| ring.ring),
            ),
            Some(KeyedEngine::Reader(read)) => match read.try_borrow() {
                Ok(read) => (
                    extents(read.keyed.meta, read.keyed.state()),
                    read.ring.as_ref().map(|ring| ring.ring),
                ),
                Err(_) => ([(0, 0); 2], None),
            },
            None => ([(0, 0); 2], None),
        }
    }

    /// Opens keyed storage that has its own ring now: its writer, replaying
    /// the ring, on a writable handle, and on a read-only one a reader of
    /// the generation published at this moment. For a file whose log region
    /// is published through that ring.
    pub(super) fn open_keyed_now(&mut self) -> Result<()> {
        if self.mode == OpenMode::ReadWrite {
            if !matches!(self.keyed.get(), Some(KeyedEngine::Writer(_))) {
                let meta = self.keyed_meta_offset()?;
                let writer = self.open_keyed_writer(meta)?;
                let _ = self.keyed.take();
                let _ = self.keyed.set(KeyedEngine::Writer(Box::new(writer)));
            }
            Ok(())
        } else {
            self.keyed_engine().map(drop)
        }
    }

    /// Runs `op` on the ring keyed storage owns, with this file as its
    /// store: what a log region in a file without a matrix is written
    /// through. The keyed writer is open (see [`Self::open_keyed_now`]).
    pub(super) fn with_keyed_ring<R>(
        &mut self,
        op: impl FnOnce(&mut RingStore, &mut FileTiles<'_>) -> Result<R>,
    ) -> Result<R> {
        let Some(KeyedEngine::Writer(mut writer)) = self.keyed.take() else {
            return Err(Error::InvalidCanonicalEncoding(
                "keyed storage is not open for writing",
            ));
        };
        let result = match writer.ring.as_mut() {
            Some(ring) => op(ring, &mut FileTiles::new(self)),
            None => Err(Error::MatrixLayoutMissing),
        };
        let _ = self.keyed.set(KeyedEngine::Writer(writer));
        result
    }

    /// Reads `buf.len()` bytes at `at` as this handle's keyed storage
    /// generation shows them: the writer's own view, or the reader's
    /// snapshot. Keyed storage is open and has its own ring.
    pub(super) fn read_keyed_generation(&self, at: u64, buf: &mut [u8]) -> Result<()> {
        let source = FileTilesRead(&self.file);
        match self.keyed.get() {
            Some(KeyedEngine::Writer(writer)) => {
                self.keyed_writer_ring(writer)?.read(&source, at, buf)
            }
            Some(KeyedEngine::Reader(read)) => {
                self.with_keyed_read(read, |_, ring| ring.read(&source, at, buf))
            }
            None => Err(Error::InvalidCanonicalEncoding("keyed storage is not open")),
        }
    }

    /// [`Self::read_keyed_generation`] at the newest publication, without
    /// adopting it.
    pub(super) fn read_keyed_newest(&self, at: u64, buf: &mut [u8]) -> Result<()> {
        let source = FileTilesRead(&self.file);
        match self.keyed.get() {
            Some(KeyedEngine::Writer(writer)) => {
                self.keyed_writer_ring(writer)?.read(&source, at, buf)
            }
            Some(KeyedEngine::Reader(read)) => {
                self.with_keyed_read(read, |_, ring| ring.read_newest(&source, at, buf))
            }
            None => Err(Error::InvalidCanonicalEncoding("keyed storage is not open")),
        }
    }

    /// The payload offset of the keyed storage metadata: the first record,
    /// or, in a file with a matrix, the offset the matrix's metadata keeps.
    fn keyed_meta_offset(&self) -> Result<u64> {
        if !self.keyed_shares_ring() {
            return Ok(append_log_start_for_file(self)? + RECORD_HEADER_LEN);
        }
        let (tiles, source) = self.tiles_read()?;
        let field = tiles.keyed_meta_field().ok_or(Error::InvalidMatrixLayout)?;
        let mut bytes = [0u8; 8];
        source.read_at(tiles.meta + field, &mut bytes)?;
        match u64::from_le_bytes(bytes) {
            0 => Err(Error::InvalidCanonicalEncoding(
                "the matrix names no keyed storage metadata",
            )),
            at => {
                // A value of the file: every offset the metadata is read at
                // is derived from it by addition.
                crate::keyed_heap::check_offset(
                    at,
                    crate::width::index(self.keyed_log_meta_len())?,
                )?;
                Ok(at)
            }
        }
    }

    /// Refuses, when the file is opened, a keyed-storage file whose
    /// creation stopped before its keyed storage metadata was written (the
    /// create failed or the process died after the file header): it holds
    /// no data, and every keyed call on it would fail. Create it again. A
    /// matrix format is checked by opening its matrix.
    pub(super) fn check_keyed_storage_created(&self) -> Result<()> {
        if self.spec.keyed_storage.is_none() && !self.spec.has_matrix_blocks() {
            return self.refuse_unexpected_ring_host();
        }
        if self.spec.keyed_storage.is_none() || self.spec.has_matrix_blocks() {
            return Ok(());
        }
        let at = self.keyed_meta_offset()?;
        // The metadata's fixed part checks out and names a ring the file
        // holds: a create that stopped wrote the record but not the ring.
        let len = self.file.len()?;
        let mut fixed = [0u8; crate::width::small(crate::keyed_heap::META_FIXED_LEN)];
        let read = at
            .checked_add(fixed.len() as u64)
            .is_some_and(|end| end <= len);
        if read {
            self.file.read_logical_exact(at, &mut fixed)?;
        }
        let decoded = read.then(|| crate::keyed_heap::Fixed::decode(&fixed));
        // An intact record of another layout is not an unfinished create:
        // one of a version this build does not read, or one with a log
        // region area where the format declares none (or the reverse).
        let decoded = match decoded {
            Some(Err(error @ Error::StorageVersionMismatch { .. })) => return Err(error),
            Some(Ok(fixed)) => Some(fixed.require_log(self.log_region_in_keyed_meta())?),
            _ => None,
        };
        let present = decoded.is_some_and(|fixed| {
            fixed
                .ring
                .0
                .checked_add(fixed.ring.1)
                .is_some_and(|end| end <= len)
        });
        if present {
            Ok(())
        } else {
            Err(Error::InvalidCanonicalEncoding(
                "keyed storage metadata is missing: the file's creation did not finish; create it again",
            ))
        }
    }

    /// Refuses a file whose log is a region, opened by a spec that resolved
    /// to the append log of a log-only format: one that does not pin its
    /// schema hash, so the hash cannot tell the two forms apart. Such a
    /// file starts with the keyed storage metadata record that hosts its
    /// ring, a storage record no append-log file of a log-only format
    /// has; read as the append log, the file would show no log records.
    fn refuse_unexpected_ring_host(&self) -> Result<()> {
        if self.has_log_region() {
            return Ok(());
        }
        let at = append_log_start_for_file(self)?;
        let len = self.file.len()?;
        let mut bytes = [0u8; crate::width::small(RECORD_HEADER_LEN)];
        let fits = at
            .checked_add(RECORD_HEADER_LEN)
            .is_some_and(|end| end <= len);
        if !fits {
            return Ok(());
        }
        self.file.read_logical_exact(at, &mut bytes)?;
        let header = crate::native_layout::read_native_record_header(&mut bytes.as_slice(), at)?;
        if header.fields.block_id == MATRIX_TILE_BLOCK_ID {
            return Err(Error::InvalidFormatSpec(
                "the file keeps its log in a log region: open it with a format that pins its schema hash (schema_hash: computed)",
            ));
        }
        Ok(())
    }

    fn require_keyed_storage(&self) -> Result<()> {
        if self.spec.keyed_storage.is_none() {
            return Err(Error::InvalidFormatSpec(
                "the format declares no keyed storage",
            ));
        }
        Ok(())
    }

    /// Refuses a keyed storage call for a block type the format keeps in
    /// the append log: its records are appended and read as log records,
    /// and the heap holds none of them.
    fn require_keyed_placement<T: VarlitBlock>(&self) -> Result<()> {
        self.require_keyed_storage()?;
        if !self.spec.keyed_block_in_place(T::ID) {
            return Err(Error::InvalidFormatSpec(
                "the block is placed in the append log, not in keyed storage",
            ));
        }
        Ok(())
    }

    /// Whether the keyed storage writer is open on a ring of its own.
    pub(super) fn keyed_ring_is_open(&self) -> bool {
        matches!(self.keyed.get(), Some(KeyedEngine::Writer(writer)) if writer.ring.is_some())
    }

    /// Runs `op` on the keyed storage writer and its ring, opening it
    /// first.
    pub(super) fn with_keyed_writer<R>(
        &mut self,
        op: impl FnOnce(&mut KeyedHeap, &mut RingStore, &mut FileTiles<'_>) -> Result<R>,
    ) -> Result<R> {
        self.require_keyed_storage()?;
        self.check_write()?;
        if self.keyed_shares_ring() {
            self.ensure_tiles_writer()?;
        }
        let meta = match self.keyed.get() {
            Some(KeyedEngine::Writer(_)) => None,
            _ => Some(self.keyed_meta_offset()?),
        };
        let mut writer = match self.keyed.take() {
            Some(KeyedEngine::Writer(writer)) => writer,
            _ => {
                let meta = meta.ok_or(Error::InvalidMatrixLayout)?;
                Box::new(self.open_keyed_writer(meta)?)
            }
        };
        let result = match writer.ring.as_mut() {
            Some(ring) => op(&mut writer.heap, ring, &mut FileTiles::new(self)),
            None => match self.tiles.take() {
                Some(mut tiles) => {
                    let result = match tiles.ring_mut() {
                        Ok(ring) => op(&mut writer.heap, ring, &mut FileTiles::new(self)),
                        Err(error) => Err(error),
                    };
                    let _ = self.tiles.set(tiles);
                    result
                }
                None => Err(Error::MatrixLayoutMissing),
            },
        };
        let _ = self.keyed.set(KeyedEngine::Writer(writer));
        result
    }

    /// Clears the free space of the ring keyed storage owns, when its
    /// writer is open; see [`Self::clear_ring_free_space`].
    pub(super) fn clear_keyed_ring_free_space(&mut self) -> Result<()> {
        if !matches!(self.keyed.get(), Some(KeyedEngine::Writer(_))) {
            return Ok(());
        }
        let Some(KeyedEngine::Writer(mut writer)) = self.keyed.take() else {
            return Ok(());
        };
        let result = match writer.ring.as_mut() {
            Some(ring) => ring.clear_free_space(&mut FileTiles::new(self)),
            None => Ok(()),
        };
        let _ = self.keyed.set(KeyedEngine::Writer(writer));
        result
    }

    /// Opens keyed storage that shares the matrix's ring as this writable
    /// handle's keyed writer, when the format declares both and it is not
    /// open yet.
    pub(super) fn ensure_keyed_writer_on_matrix(&mut self) -> Result<()> {
        if !self.keyed_shares_ring() || matches!(self.keyed.get(), Some(KeyedEngine::Writer(_))) {
            return Ok(());
        }
        let meta = self.keyed_meta_offset()?;
        let writer = self.open_keyed_writer(meta)?;
        let _ = self.keyed.take();
        let _ = self.keyed.set(KeyedEngine::Writer(Box::new(writer)));
        Ok(())
    }

    /// The writer's knobs: checks of the pages it reads follow the format's
    /// read validation (off for a trusted file).
    fn keyed_tuning(&self) -> Tuning {
        Tuning {
            verify: self.keyed_verify(),
            // A ring host's keyed storage takes no batch: no order buffer.
            batch_order: self
                .spec
                .keyed_storage
                .filter(|_| !self.spec.ring_host)
                .map_or(0, |keyed| keyed.batch_order() as usize),
            log_region: self.log_region_in_keyed_meta(),
            ring_cache_pages: if self.spec.ring_host {
                crate::matrix_tiles::index::MIN_CACHE_PAGES
            } else {
                crate::matrix_tiles::index::DEFAULT_CACHE_PAGES
            },
            log_chained: self.spec.hash_chain().is_some(),
            log_own: u8::try_from(self.spec.own_log_regions()).unwrap_or(u8::MAX),
            ..Tuning::DEFAULT
        }
    }

    /// Whether keyed pages read from the file have their checksum checked:
    /// the format's data checks, which a trusted file turns off.
    fn keyed_verify(&self) -> bool {
        self.spec.read_validation().data_crc
    }

    fn open_keyed_writer(&mut self, meta: u64) -> Result<KeyedWriter> {
        let tuning = self.keyed_tuning();
        if !self.keyed_shares_ring() {
            let (heap, mut ring) = KeyedHeap::open(&mut FileTiles::new(self), meta, tuning)?;
            ring.set_growth_percent(self.spec.ring_growth_percent());
            ring.set_checkpoint_bytes(self.spec.checkpoint_bytes());
            return Ok(KeyedWriter {
                heap,
                ring: Some(ring),
                order: order_buffer(tuning.batch_order)?,
            });
        }
        let mut tiles = self.tiles.take().ok_or(Error::MatrixLayoutMissing)?;
        let heap = match tiles.ring_mut() {
            Ok(ring) => KeyedHeap::open_on(&mut FileTiles::new(self), ring, meta, tuning),
            Err(error) => Err(error),
        };
        let _ = self.tiles.set(tiles);
        Ok(KeyedWriter {
            heap: heap?,
            ring: None,
            order: order_buffer(tuning.batch_order)?,
        })
    }

    /// Takes the keyed writer's batch order out of it, so a batch can sort
    /// through it while the writer stores; empty when the writer is not
    /// open. Taking it allocates nothing.
    fn take_keyed_order(&mut self) -> Box<[u128]> {
        match self.keyed.get_mut() {
            Some(KeyedEngine::Writer(writer)) => std::mem::take(&mut writer.order),
            _ => Box::default(),
        }
    }

    /// Puts back the batch order [`Self::take_keyed_order`] took.
    fn restore_keyed_order(&mut self, order: Box<[u128]>) {
        if let Some(KeyedEngine::Writer(writer)) = self.keyed.get_mut()
            && writer.order.is_empty()
        {
            writer.order = order;
        }
    }

    /// The ring a keyed writer's `&self` reads go through: its own, or the
    /// matrix writer's.
    fn keyed_writer_ring<'a>(&'a self, writer: &'a KeyedWriter) -> Result<&'a RingStore> {
        match writer.ring.as_ref() {
            Some(ring) => Ok(ring),
            None => self.tiles.get().ok_or(Error::MatrixLayoutMissing)?.ring(),
        }
    }

    /// The keyed storage as this handle reads it: its writer's staged view,
    /// or a reader's snapshot.
    fn keyed_engine(&self) -> Result<&KeyedEngine> {
        self.require_keyed_storage()?;
        if self.keyed.get().is_none() {
            if self.keyed_shares_ring() && self.mode == OpenMode::ReadWrite {
                // Opened with the matrix writer (`open_tiles_now`).
                return Err(Error::MatrixLayoutMissing);
            }
            let meta = self.keyed_meta_offset()?;
            let verify = self.keyed_verify();
            let source = FileTilesRead(&self.file);
            let read = if self.keyed_shares_ring() {
                let (tiles, _) = self.tiles_read()?;
                let (keyed, adopted) = tiles.with_ring_reader(|ring| {
                    let mut keyed = KeyedReader::open_on(&source, ring, meta)?;
                    keyed.set_verify(verify);
                    Ok((keyed, ring.snapshot()))
                })?;
                KeyedRead {
                    keyed,
                    ring: None,
                    adopted,
                }
            } else {
                let (mut keyed, ring) = if self.spec.ring_host {
                    KeyedReader::open_ring_host(&source, meta)?
                } else {
                    KeyedReader::open(&source, meta, self.log_region_in_keyed_meta())?
                };
                keyed.set_verify(verify);
                let adopted = ring.snapshot();
                KeyedRead {
                    keyed,
                    ring: Some(ring),
                    adopted,
                }
            };
            let _ = self
                .keyed
                .set(KeyedEngine::Reader(Box::new(std::cell::RefCell::new(read))));
        }
        self.keyed.get().ok_or(Error::InvalidFormatSpec(
            "the format declares no keyed storage",
        ))
    }

    /// Runs `op` on a keyed reader and the ring reader it reads through.
    fn with_keyed_read<R>(
        &self,
        read: &std::cell::RefCell<KeyedRead>,
        op: impl FnOnce(&mut KeyedReader, &mut RingReader) -> Result<R>,
    ) -> Result<R> {
        let mut read = read.try_borrow_mut().map_err(|_| Error::KeyedStorageBusy)?;
        let KeyedRead { keyed, ring, .. } = &mut *read;
        match ring {
            Some(ring) => op(keyed, ring),
            None => self
                .tiles_read()?
                .0
                .with_ring_reader(|ring| op(keyed, ring)),
        }
    }

    /// Whether this handle's keyed storage writer holds changes not yet
    /// published (on a shared ring, the matrix's count too).
    pub(super) fn keyed_is_dirty(&self) -> bool {
        match self.keyed.get() {
            Some(KeyedEngine::Writer(writer)) => self
                .keyed_writer_ring(writer)
                .is_ok_and(|ring| writer.heap.is_dirty(ring)),
            _ => false,
        }
    }

    /// Publishes the keyed storage writer's changes, if any: one generation
    /// that readers adopt when they follow. Part of [`Self::sync`]. On a
    /// shared ring the matrix's staged changes are published with them, in
    /// the same generation.
    pub(super) fn publish_keyed(&mut self) -> Result<bool> {
        if !self.keyed_is_dirty() {
            return Ok(false);
        }
        if self.keyed_shares_ring() {
            self.with_keyed_writer(|heap, ring, store| {
                heap.stage_publication(store, ring)?;
                ring.publish(store)?;
                heap.after_publication(store, ring)
            })?;
        } else {
            self.with_keyed_writer(|heap, ring, store| heap.publish(store, ring).map(drop))?;
        }
        Ok(true)
    }

    /// Adopts the newest published keyed generation in a reader. Part of a
    /// read-only handle's follow; on a shared ring the matrix reader has
    /// followed first, and this reads the keyed state at its generation.
    /// Whether the keyed storage this reader opened is still the one in its
    /// file object. `true` for a writer and for a handle that has not opened
    /// keyed storage.
    pub(super) fn keyed_same_creation(&self) -> Result<bool> {
        match self.keyed.get() {
            Some(KeyedEngine::Reader(read)) => read
                .try_borrow()
                .map_err(|_| Error::KeyedStorageBusy)?
                .keyed
                .same_creation(&FileTilesRead(&self.file)),
            _ => Ok(true),
        }
    }

    pub(super) fn follow_keyed(&self) -> Result<()> {
        if let Some(KeyedEngine::Reader(read)) = self.keyed.get() {
            let source = FileTilesRead(&self.file);
            let shared = read
                .try_borrow()
                .map_err(|_| Error::KeyedStorageBusy)?
                .ring
                .is_none();
            if shared {
                let adopted = read
                    .try_borrow()
                    .map_err(|_| Error::KeyedStorageBusy)?
                    .adopted;
                let now = self.with_keyed_read(read, |keyed, ring| {
                    if ring.snapshot() != adopted {
                        keyed.adopt(&source, ring)?;
                    }
                    Ok(ring.snapshot())
                })?;
                read.try_borrow_mut()
                    .map_err(|_| Error::KeyedStorageBusy)?
                    .adopted = now;
            } else {
                self.with_keyed_read(read, |keyed, ring| keyed.follow(&source, ring).map(drop))?;
            }
        }
        Ok(())
    }
}

/// The envelope in front of an encoded internal key: block id and length.
const KEY_ENVELOPE: usize = 12;

/// Appends to `buffer` the value keyed storage keeps for `block`: its
/// fields but the key fields, bounded like a logical payload and by the
/// record payload limit a reader of the format holds a keyed value to
/// ([`keyed_value_limit`]), so the writer stores no value its readers
/// would refuse.
fn encode_keyed_value_after<T: VarlitKeyedBlock>(
    spec: FormatSpec,
    block: &T,
    endian: Endian,
    buffer: &mut Vec<u8>,
) -> Result<()> {
    let logical_limit = spec
        .read_limits
        .require(ReadLimitKey::LogicalPayloadLen)?
        .unwrap_or(u64::MAX);
    let record_limit = keyed_value_limit(spec);
    let (limit, resource) = if record_limit < logical_limit {
        (record_limit, "keyed record payload")
    } else {
        (logical_limit, ReadLimitKey::LogicalPayloadLen.resource())
    };
    let _rule = crate::codec::PositionalRuleScope::enter(spec.legacy_positional());
    let mut encoder = crate::codec::Encoder::new_limited_appending(
        endian,
        limit,
        resource,
        std::mem::take(buffer),
    );
    let encoded = block.__varlit_encode_value(&mut encoder);
    let (output, finished) = encoder.into_buffer_and_result();
    *buffer = output;
    encoded.and(finished)
}

/// The longest keyed value a reader of `spec` reads: its finite record
/// payload limit, or no bound. Readers ([`VarlitFile::get_keyed`],
/// [`VarlitFile::range_keyed`]) refuse a longer value, and the writer
/// refuses to store one.
pub(super) fn keyed_value_limit(spec: FormatSpec) -> u64 {
    match spec.read_limits.max_record_payload_len {
        crate::format::ReadLimit::Finite(limit) => limit,
        _ => u64::MAX,
    }
}

/// Room the keyed read buffer keeps for an encoded key beside a payload.
const KEY_RESERVE: u64 = 4096;

/// The keyed read buffer a handle reserves at open: a record of the declared
/// limit and its key, or nothing for a format without keyed storage or
/// without a finite record limit.
pub(super) fn scratch_for_spec(spec: FormatSpec) -> Result<Vec<u8>> {
    let mut scratch = Vec::new();
    // A ring host's keyed storage holds no values to read.
    if spec.keyed_storage.is_none() || spec.ring_host {
        return Ok(scratch);
    }
    let crate::format::ReadLimit::Finite(limit) = spec.read_limits.max_record_payload_len else {
        return Ok(scratch);
    };
    let bytes = limit.saturating_add(KEY_RESERVE);
    let len = crate::width::index(bytes)?;
    scratch
        .try_reserve_exact(len)
        .map_err(|_| Error::AllocationFailed {
            resource: "keyed read buffer",
            requested: bytes,
        })?;
    Ok(scratch)
}

/// Sizes `scratch` to a payload of `len` bytes and fills it with `read`.
fn read_into(
    scratch: &mut Vec<u8>,
    len: u64,
    read: impl FnOnce(&mut [u8]) -> Result<()>,
) -> Result<()> {
    let len = crate::width::index(len)?;
    scratch.clear();
    scratch
        .try_reserve(len)
        .map_err(|_| Error::AllocationFailed {
            resource: "keyed record payload",
            requested: len as u64,
        })?;
    scratch.resize(len, 0);
    read(scratch)
}

impl KeyedEngine {
    /// Adds this engine's writer counters to `stats`: its keyed heap's and,
    /// when it has a ring of its own, the ring's.
    pub(super) fn add_writer_stats(&self, stats: &mut crate::StorageStats) {
        let Self::Writer(writer) = self else {
            return;
        };
        let heap = writer.heap.stats;
        stats.keyed_splits += heap.splits;
        stats.keyed_shifts += heap.shifts;
        stats.keyed_merges += heap.merges;
        stats.keyed_rounds += heap.rounds;
        stats.keyed_checkpoints += heap.checkpoints;
        if let Some(ring) = &writer.ring {
            super::storage_stats::add_ring_stats(stats, ring);
        }
    }
}
include!("keyed_access/read.rs");
include!("keyed_access/write.rs");
