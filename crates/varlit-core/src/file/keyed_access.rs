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
            store.sync()?;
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
            .is_some_and(|end| end <= len)
            && self.file.read_logical_exact(at, &mut fixed).is_ok();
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
        let mut bytes = [0u8; crate::width::small(RECORD_HEADER_LEN)];
        let fits = at
            .checked_add(RECORD_HEADER_LEN)
            .is_some_and(|end| end <= self.file.len().unwrap_or(0));
        if !fits || self.file.read_logical_exact(at, &mut bytes).is_err() {
            return Ok(());
        }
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

    /// Stores `block` as the one record of its key, replacing the one there
    /// is. Space the old value used is reused; the file does not grow with
    /// the number of updates. Visible to this handle at once and to readers
    /// after [`Self::sync`], or after the round it ends is published (see the
    /// module documentation).
    pub fn put_keyed<T>(&mut self, block: &T) -> Result<()>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let result = (|| {
            encode_keyed_storage_key_into::<T>(self.spec, &block.key(), &mut buffer)?;
            let key_end = buffer.len();
            encode_keyed_value_after(self.spec, block, endian, &mut buffer)?;
            let (key, payload) = buffer.split_at(key_end);
            let key = &key[KEY_ENVELOPE..];
            self.with_keyed_writer(|heap, ring, store| heap.put(store, ring, T::ID, key, payload))
        })();
        self.record_buffer = buffer;
        result
    }

    /// Stores every block of `blocks` as the one record of its key: the
    /// same result as [`Self::put_keyed`] on each block in turn, so a key
    /// given twice keeps its later block. Visible to readers after the same
    /// [`Self::sync`].
    ///
    /// Every block is encoded and checked against the format's limits
    /// before any is stored, so a block that cannot be stored leaves the
    /// file as it was. The batch's size then sets the next heap block the
    /// file appends: a batch takes one block where puts made one by one
    /// would append several smaller ones.
    ///
    /// Blocks are stored in key order a chunk at a time: each chunk of
    /// [`KeyedStorage::batch_order`](crate::KeyedStorage::batch_order)
    /// blocks (16 384 by default) is sorted by its keys' first 12 bytes, so
    /// keys that share pages are stored one after another and those pages
    /// are found once for them rather than once per block. Chunks are stored
    /// in the batch's order; a batch the caller sorted by key gains the same
    /// at any size. The order is sorted in the buffer the writer reserved
    /// when it opened, and blocks pass through the one the handle reserved;
    /// nothing is allocated for the batch.
    ///
    /// A failure while storing (an I/O error) may leave some blocks of the
    /// batch stored and others not, in no particular order: each key holds
    /// its old record or its new one.
    pub fn put_keyed_many<T>(&mut self, blocks: &[T]) -> Result<()>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        let spec = self.spec;
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let mut order = Box::default();
        let result = (|| {
            let mut bytes = 0u64;
            for block in blocks {
                encode_keyed_storage_key_into::<T>(spec, &block.key(), &mut buffer)?;
                encode_keyed_value_after(spec, block, endian, &mut buffer)?;
                bytes = bytes.saturating_add((buffer.len() - KEY_ENVELOPE) as u64);
            }
            let puts = blocks.len() as u64;
            self.with_keyed_writer(|heap, _, _| {
                heap.reserve_for(puts, bytes);
                Ok(())
            })?;
            order = self.take_keyed_order();
            apply_in_order(blocks.len(), &mut order, &mut |step| match step {
                BatchStep::Key(index) => {
                    encode_keyed_storage_key_into::<T>(spec, &blocks[index].key(), &mut buffer)?;
                    Ok(key_prefix(&buffer[KEY_ENVELOPE..]))
                }
                BatchStep::Apply(index) => {
                    let block = &blocks[index];
                    encode_keyed_storage_key_into::<T>(spec, &block.key(), &mut buffer)?;
                    let key_end = buffer.len();
                    encode_keyed_value_after(spec, block, endian, &mut buffer)?;
                    let (key, payload) = buffer.split_at(key_end);
                    let key = &key[KEY_ENVELOPE..];
                    self.with_keyed_writer(|heap, ring, store| {
                        heap.put(store, ring, T::ID, key, payload)
                    })?;
                    Ok(0)
                }
            })
        })();
        self.restore_keyed_order(order);
        self.record_buffer = buffer;
        result
    }

    /// Stores and removes what `batch` holds: the same result as
    /// [`Self::put_keyed`] and [`Self::remove_keyed`] on each operation in
    /// the order it was added, so the last operation on a key is the one
    /// that counts. Visible to readers after the same [`Self::sync`].
    ///
    /// The batch is sorted by key, in its own buffer, unless it is sorted
    /// already, and applied in key order: the tree is searched from its
    /// root once for a leaf, and every key of the batch that falls in that
    /// leaf is stored there without another search, until a key lies past
    /// the leaf or the tree changes shape (a leaf splits, merges or moves
    /// cells to a neighbour). A batch larger than
    /// [`KeyedStorage::batch_order`](crate::KeyedStorage::batch_order) thus
    /// reads and writes each leaf it touches once, where
    /// [`Self::put_keyed_many`] sorts a chunk at a time.
    ///
    /// The operations were encoded and checked against the format's limits
    /// when they were added; the batch is checked against this file's
    /// format before anything is stored, and its size sets the next heap
    /// block the file appends, as for [`Self::put_keyed_many`]. Storing
    /// allocates nothing: the keys and values are read from the batch's
    /// buffers. The batch is left sorted; [`KeyedBatch::clear`] it to reuse
    /// it.
    ///
    /// A failure while storing (an I/O error) may leave some operations of
    /// the batch applied and others not: each key holds its old record or
    /// its new one.
    pub fn put_keyed_batch<T>(&mut self, batch: &mut KeyedBatch<T>) -> Result<()>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        batch.check_spec(self.spec)?;
        batch.sort();
        let (puts, bytes) = batch.put_totals();
        let batch = &*batch;
        self.with_keyed_writer(|heap, ring, store| {
            heap.reserve_for(puts, bytes);
            let mut cursor = crate::keyed_heap::heap::LeafCursor::new();
            batch.apply(&mut |key, value| match value {
                Some(value) => heap.put_near(store, ring, Some(&mut cursor), T::ID, key, value),
                None => heap
                    .delete_near(store, ring, Some(&mut cursor), T::ID, key)
                    .map(drop),
            })
        })
    }

    /// Makes the records of `T` with keys in `range` exactly the puts of
    /// `batch`: a key of the range the batch puts holds the batch's value,
    /// every other record of the range is removed, and records outside the
    /// range are untouched. Returns what was stored, replaced and removed.
    ///
    /// Every operation of the batch must lie in `range`; otherwise the call
    /// fails with [`Error::KeyedBatchOutsideRange`] before anything changes.
    /// A remove in the batch only repeats what the replace does to a key it
    /// does not put. As for [`Self::put_keyed_batch`], the last operation on
    /// a key counts, the batch is sorted in its own buffer and left sorted,
    /// and storing allocates nothing.
    ///
    /// The replace is published whole: it joins the next publication (the
    /// next [`Self::sync`], or a publication the change budget ends after
    /// the call), and no publication shows part of it. A crash leaves the
    /// range's old records or its new ones, never a mix. A replace larger
    /// than the ring streams past it into the file, as a shared ring's
    /// publication does, and the pages it frees are reused only after it is
    /// published. A failure while replacing (an I/O error) poisons the
    /// writer, so the part done is never published; reopening the file
    /// shows the last publication.
    ///
    /// Each record of the range is read once, in key order; a removed one
    /// costs a search of the tree from its root, and the puts are stored as
    /// [`Self::put_keyed_batch`] stores them.
    pub fn replace_keyed_range<T, R>(
        &mut self,
        range: R,
        batch: &mut KeyedBatch<T>,
    ) -> Result<ReplaceReport>
    where
        T: VarlitKeyedBlock,
        R: core::ops::RangeBounds<T::Key>,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        batch.check_spec(self.spec)?;
        let mut scratch = std::mem::take(
            &mut *self
                .keyed_scratch
                .try_borrow_mut()
                .map_err(|_| Error::KeyedStorageBusy)?,
        );
        let mut from_key = std::mem::take(&mut self.record_buffer);
        let result = self.replace_keyed_range_in(range, batch, &mut from_key, &mut scratch);
        self.record_buffer = from_key;
        if let Ok(mut held) = self.keyed_scratch.try_borrow_mut() {
            *held = scratch;
        }
        result
    }

    fn replace_keyed_range_in<T, R>(
        &mut self,
        range: R,
        batch: &mut KeyedBatch<T>,
        from_key: &mut Vec<u8>,
        scratch: &mut Vec<u8>,
    ) -> Result<ReplaceReport>
    where
        T: VarlitKeyedBlock,
        R: core::ops::RangeBounds<T::Key>,
    {
        use core::ops::Bound;
        /// The length before each key the walk gathers.
        const LEN_BYTES: usize = 8;
        let spec = self.spec;
        // The bounds, encoded: the lower one in `from_key`, the upper one at
        // the start of `scratch`, and each record's key read after it.
        let lower = match range.start_bound() {
            Bound::Included(key) | Bound::Excluded(key) => {
                encode_keyed_storage_key_into::<T>(spec, key, from_key)?;
                matches!(range.start_bound(), Bound::Included(_))
            }
            Bound::Unbounded => {
                from_key.clear();
                false
            }
        };
        let upper = match range.end_bound() {
            Bound::Included(key) | Bound::Excluded(key) => {
                encode_keyed_storage_key_into::<T>(spec, key, scratch)?;
                matches!(range.end_bound(), Bound::Included(_))
            }
            Bound::Unbounded => {
                scratch.clear();
                false
            }
        };
        let bounded_below = !matches!(range.start_bound(), Bound::Unbounded);
        let bounded_above = !matches!(range.end_bound(), Bound::Unbounded);
        let to_end = scratch.len();
        fn bound(bytes: &[u8], bounded: bool, inclusive: bool) -> Bound<&[u8]> {
            match (bounded, inclusive) {
                (false, _) => Bound::Unbounded,
                (true, true) => Bound::Included(&bytes[KEY_ENVELOPE..]),
                (true, false) => Bound::Excluded(&bytes[KEY_ENVELOPE..]),
            }
        }
        batch.sort();
        if !batch.keys_within(
            bound(from_key, bounded_below, lower),
            bound(&scratch[..to_end], bounded_above, upper),
        ) {
            return Err(Error::KeyedBatchOutsideRange { block_id: T::ID });
        }
        let (puts, bytes) = batch.put_totals();
        let batch = &*batch;
        let result = self.with_keyed_writer(|heap, ring, store| {
            heap.reserve_for(puts, bytes);
            heap.hold_rounds();
            let mut report = ReplaceReport {
                stored: puts,
                ..ReplaceReport::default()
            };
            // Where the next search starts: the lower bound, then past the
            // last key removed. `from_key` holds that key with its envelope
            // before it, as the bound was encoded.
            let mut start = bounded_below.then_some(lower);
            let mut cursor = crate::keyed_heap::heap::LeafCursor::new();
            loop {
                let from = start.map(|inclusive| (&from_key[KEY_ENVELOPE..], inclusive));
                let Some(at) = heap.seek(&*store, ring, T::ID, from)? else {
                    break;
                };
                // The keys at or past the start that the batch does not put,
                // gathered after the upper bound in `scratch` (each after
                // its length) while they fit in the room it has; keys the
                // batch puts are passed over and counted once a later key is
                // gathered or the walk ends, so a walk stopped for room
                // counts them on its next pass.
                scratch.truncate(to_end);
                let (mut kept, mut gathered, mut stopped) = (0u64, 0usize, false);
                heap.scan(&*store, ring, at, &mut |ctx, page, at, body| {
                    crate::keyed_heap::tree::check_record_len(ctx.source, body.key.len)?;
                    let key_len = crate::width::index(body.key.len)?;
                    let held = scratch.len();
                    let need = LEN_BYTES + key_len;
                    if scratch.capacity() - held < need {
                        if gathered > 0 {
                            stopped = true;
                            return Ok(false);
                        }
                        scratch
                            .try_reserve(need)
                            .map_err(|_| Error::AllocationFailed {
                                resource: "keyed record key",
                                requested: need as u64,
                            })?;
                    }
                    scratch.extend_from_slice(&(key_len as u64).to_le_bytes());
                    scratch.resize(held + need, 0);
                    crate::keyed_heap::tree::read_held(
                        ctx,
                        page,
                        at,
                        body,
                        0,
                        &mut scratch[held + LEN_BYTES..],
                    )?;
                    let (bound, key) = scratch.split_at(held + LEN_BYTES);
                    if bounded_above {
                        let order = key.cmp(&bound[KEY_ENVELOPE..to_end]);
                        if order.is_gt() || (order.is_eq() && !upper) {
                            scratch.truncate(held);
                            return Ok(false);
                        }
                    }
                    if batch.puts_key(key) {
                        kept += 1;
                        scratch.truncate(held);
                    } else {
                        report.replaced += kept;
                        kept = 0;
                        gathered += 1;
                    }
                    Ok(true)
                })?;
                if !stopped {
                    report.replaced += kept;
                }
                // Removed in key order, through one leaf cursor.
                let mut next = to_end;
                let mut last = next..next;
                for _ in 0..gathered {
                    let mut len = [0u8; LEN_BYTES];
                    len.copy_from_slice(&scratch[next..next + LEN_BYTES]);
                    let key_len = crate::width::index(u64::from_le_bytes(len))?;
                    last = next + LEN_BYTES..next + LEN_BYTES + key_len;
                    heap.delete_near(
                        store,
                        ring,
                        Some(&mut cursor),
                        T::ID,
                        &scratch[last.clone()],
                    )?;
                    report.removed += 1;
                    next = last.end;
                }
                if !stopped {
                    break;
                }
                // The next pass starts past the last key removed.
                let key = &scratch[last];
                from_key.clear();
                from_key.resize(KEY_ENVELOPE, 0);
                from_key
                    .try_reserve(key.len())
                    .map_err(|_| Error::AllocationFailed {
                        resource: "keyed record key",
                        requested: key.len() as u64,
                    })?;
                from_key.extend_from_slice(key);
                start = Some(false);
            }
            let mut cursor = crate::keyed_heap::heap::LeafCursor::new();
            batch.apply(&mut |key, value| match value {
                Some(value) => heap.put_near(store, ring, Some(&mut cursor), T::ID, key, value),
                None => Ok(()),
            })?;
            heap.release_rounds(store, ring)?;
            Ok(report)
        });
        if result.is_err() {
            // Part of the replace may be staged: nothing of it is published.
            self.poison.poison();
        }
        result
    }

    /// Removes the record of every key of `keys`, with the same result as
    /// [`Self::remove_keyed`] on each key in turn, and returns how many
    /// there were. Every key is encoded and checked before any record is
    /// removed. Keys are removed in key order a chunk at a time, as
    /// [`Self::put_keyed_many`] stores blocks, through the same buffers;
    /// nothing is allocated for the batch. A failure while removing (an I/O
    /// error) may leave some records of the batch removed and others not.
    pub fn remove_keyed_many<T>(&mut self, keys: &[T::Key]) -> Result<u64>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        let spec = self.spec;
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let mut order = Box::default();
        let result = (|| {
            for key in keys {
                encode_keyed_storage_key_into::<T>(spec, key, &mut buffer)?;
            }
            // Opens the writer, whose order the batch sorts through.
            self.with_keyed_writer(|_, _, _| Ok(()))?;
            order = self.take_keyed_order();
            let mut removed = 0u64;
            apply_in_order(keys.len(), &mut order, &mut |step| match step {
                BatchStep::Key(index) => {
                    encode_keyed_storage_key_into::<T>(spec, &keys[index], &mut buffer)?;
                    Ok(key_prefix(&buffer[KEY_ENVELOPE..]))
                }
                BatchStep::Apply(index) => {
                    encode_keyed_storage_key_into::<T>(spec, &keys[index], &mut buffer)?;
                    let key = &buffer[KEY_ENVELOPE..];
                    if self.with_keyed_writer(|heap, ring, store| {
                        heap.delete(store, ring, T::ID, key)
                    })? {
                        removed += 1;
                    }
                    Ok(0)
                }
            })?;
            Ok(removed)
        })();
        self.restore_keyed_order(order);
        self.record_buffer = buffer;
        result
    }

    /// Removes the record of `key`; `false` when there is none. Its space is
    /// reused, and no tombstone is written.
    pub fn remove_keyed<T>(&mut self, key: &T::Key) -> Result<bool>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        self.ensure_user_block::<T>()?;
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let result = (|| {
            encode_keyed_storage_key_into::<T>(self.spec, key, &mut buffer)?;
            let key = &buffer[KEY_ENVELOPE..];
            self.with_keyed_writer(|heap, ring, store| heap.delete(store, ring, T::ID, key))
        })();
        self.record_buffer = buffer;
        result
    }

    /// Decodes the record of `key` into `out`; `false` (and `out`
    /// untouched) when there is none.
    ///
    /// The key and the payload pass through a buffer the handle reserved at
    /// open, sized by the declared record limit, so the read allocates
    /// nothing. A format without a finite `max_record_payload_len` reserves
    /// nothing there, and the buffer grows to the largest record read.
    pub fn get_keyed<T>(&self, key: &T::Key, out: &mut T) -> Result<bool>
    where
        T: VarlitKeyedBlock,
    {
        let mut scratch = self
            .keyed_scratch
            .try_borrow_mut()
            .map_err(|_| Error::KeyedStorageBusy)?;
        self.get_keyed_in(key, &mut scratch, out)
    }

    fn get_keyed_in<T>(&self, key: &T::Key, scratch: &mut Vec<u8>, out: &mut T) -> Result<bool>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        encode_keyed_storage_key_into::<T>(self.spec, key, scratch)?;
        let source = FileTilesRead(&self.file);
        match self.keyed_engine()? {
            KeyedEngine::Writer(writer) => {
                let ring = self.keyed_writer_ring(writer)?;
                let heap = &writer.heap;
                let Some(found) = heap.find(&source, ring, T::ID, &scratch[KEY_ENVELOPE..])? else {
                    return Ok(false);
                };
                crate::keyed_heap::tree::check_record_len(&source, found.payload_len())?;
                read_into(scratch, found.payload_len(), |buf| {
                    heap.read_payload(&source, ring, &found, buf)
                })?;
            }
            KeyedEngine::Reader(reader) => {
                let max_payload = keyed_value_limit(self.spec);
                let spec = self.spec;
                let found = self.with_keyed_read(reader, |keyed, ring| {
                    keyed.get(
                        &source,
                        ring,
                        crate::keyed_heap::reader::Lookup {
                            block_id: T::ID,
                            key_at: KEY_ENVELOPE,
                            max_payload,
                        },
                        scratch,
                        &mut |buf| encode_keyed_storage_key_into::<T>(spec, key, buf),
                    )
                })?;
                if !found {
                    return Ok(false);
                }
            }
        }
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        crate::collections::MaterializationBudget::new(self.spec).decode_keyed_into(
            scratch,
            endian,
            out,
            crate::codec::KeyedPart::Value(key),
        )?;
        Ok(true)
    }

    /// Reads the encoded value of `key`'s record from byte `offset` on, in
    /// parts through `buf`: each part fills `buf` (the last one may be
    /// shorter) and is passed to `visit`, which returns `false` to stop.
    /// Returns the value's length, or `None` when the key has no record.
    ///
    /// A value of any length is read through a buffer of any size: no more
    /// of it is in memory than `buf` holds, and nothing is allocated. An
    /// `offset` at or past the value's end, an empty value or an empty
    /// `buf` reads no part: `visit` is not called, and the length still
    /// comes back, so a call with an empty buffer asks for the length
    /// alone. A visit that stops after its first part makes this a read
    /// of one part at an offset, left in `buf`.
    ///
    /// The bytes are the value keyed storage keeps for the record, as
    /// [`Self::put_keyed`] encoded it: the block's fields but its key
    /// fields (the key holds those), in the block's field encoding and byte
    /// order. They are what [`Self::get_keyed`] decodes; this call does not
    /// decode them, and the read limits that bound a decoded value's
    /// collections do not apply to it. A value longer than the record
    /// payload limit is refused as [`Self::get_keyed`] refuses it.
    ///
    /// The parts of one call are one value: a reader reads them from the
    /// one generation it shows, and a writer cannot change the value while
    /// the call borrows it. A reader whose generation the writer's ring
    /// moves past during the call gets [`Error::SnapshotExpired`]; the
    /// parts it was given before were that generation's, and it must
    /// `follow` and read again from the start. Two calls on a reader show
    /// the same value unless it followed between them; to read a value in
    /// parts that belong together, take them from one call.
    ///
    /// The record is found once. The bytes a leaf does not hold are in a
    /// chain of 4 KiB pages, each found through the one before: every page
    /// from the chain's start to the last part taken is read once and
    /// checked like every keyed page, the pages before `offset` too, and
    /// pages past the part `visit` stops at are not read. Reading the end
    /// of a long value thus costs a read of each of its pages, not memory.
    /// A damaged page or chain is an error, never a part. The key passes
    /// through the buffer [`Self::get_keyed`] uses. `visit` must not read
    /// this handle's keyed storage ([`Error::KeyedStorageBusy`]).
    ///
    /// With the method `varlit_format!` generates for a keyed block `Blob`
    /// (the `varlit` crate's documentation has the example whole, compiled):
    ///
    /// ```ignore
    /// let mut buf = [0u8; 4096];
    /// let mut seen = 0u64;
    /// let len = reader.read_blob_value_parts(&7, 0, &mut buf, &mut |part| {
    ///     assert_eq!(part.offset, seen);
    ///     seen += part.bytes.len() as u64;
    ///     Ok(true)
    /// })?;
    /// assert_eq!(len, Some(seen));
    /// ```
    pub fn read_keyed_value_parts<T>(
        &self,
        key: &T::Key,
        offset: u64,
        buf: &mut [u8],
        visit: &mut dyn FnMut(KeyedValuePart<'_>) -> Result<bool>,
    ) -> Result<Option<u64>>
    where
        T: VarlitKeyedBlock,
    {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let mut scratch = self
            .keyed_scratch
            .try_borrow_mut()
            .map_err(|_| Error::KeyedStorageBusy)?;
        encode_keyed_storage_key_into::<T>(self.spec, key, &mut scratch)?;
        let key = &scratch[KEY_ENVELOPE..];
        let source = FileTilesRead(&self.file);
        let mut part = |value_len: u64, offset: u64, bytes: &[u8]| {
            visit(KeyedValuePart {
                value_len,
                offset,
                bytes,
            })
        };
        match self.keyed_engine()? {
            KeyedEngine::Writer(writer) => {
                let ring = self.keyed_writer_ring(writer)?;
                let of = crate::keyed_heap::tree::ValueOf {
                    block_id: T::ID,
                    key,
                    // The writer stored no value past the limit.
                    max_payload: u64::MAX,
                };
                writer
                    .heap
                    .value_parts(&source, ring, of, offset, buf, &mut part)
            }
            KeyedEngine::Reader(reader) => {
                let of = crate::keyed_heap::tree::ValueOf {
                    block_id: T::ID,
                    key,
                    max_payload: keyed_value_limit(self.spec),
                };
                self.with_keyed_read(reader, |keyed, ring| {
                    keyed.value_parts(&source, ring, of, offset, buf, &mut part)
                })
            }
        }
    }

    /// What the keyed storage holds, as this handle sees it.
    pub fn keyed_storage_stats(&self) -> Result<crate::KeyedStorageStats> {
        let (state, generation, height, (lookups, page_hits, page_loads)) =
            match self.keyed_engine()? {
                KeyedEngine::Writer(writer) => (
                    *writer.heap.state(),
                    self.keyed_writer_ring(writer)?.published(),
                    writer.heap.tallest(),
                    writer.heap.page_counters(),
                ),
                KeyedEngine::Reader(reader) => {
                    let (state, height, counters) = {
                        let read = reader.borrow();
                        (
                            *read.keyed.state(),
                            read.keyed.tallest(),
                            read.keyed.page_counters(),
                        )
                    };
                    (
                        state,
                        self.with_keyed_read(reader, |_, ring| Ok(ring.snapshot()))?,
                        height,
                        counters,
                    )
                }
            };
        Ok(crate::KeyedStorageStats {
            generation,
            keys: state.keys,
            live_bytes: state.record_bytes,
            heap_bytes: state.pages * crate::keyed_heap::PAGE_BYTES,
            free_region_bytes: state.free * crate::keyed_heap::PAGE_BYTES,
            leaf_pages: state.leaves,
            index_pages: state.interiors,
            height,
            lookups,
            page_hits,
            page_loads,
        })
    }

    /// Visits the records of `T` whose keys lie in `range`, in key order,
    /// decoding each into `out` before `visit` sees it; `visit` returns
    /// `false` to stop. Returns the records visited.
    ///
    /// Key order is the order of the stored key bytes: the declared key
    /// fields encoded big-endian, so unsigned integer fields (and tuples of
    /// them) are in numeric order; a signed field orders negative values
    /// after positive ones, and a string field by its length first.
    ///
    /// The bounds' keys and then each record pass through the buffer
    /// [`Self::get_keyed`] uses, reserved at open. A reader's range is one snapshot: a reader
    /// the writer's ring moves past during the read gets
    /// [`Error::SnapshotExpired`] and must `follow`. `visit` must not
    /// read this handle's keyed storage ([`Error::KeyedStorageBusy`]).
    pub fn range_keyed<T, R>(
        &self,
        range: R,
        out: &mut T,
        visit: &mut dyn FnMut(&T) -> Result<bool>,
    ) -> Result<u64>
    where
        T: VarlitKeyedBlock,
        R: core::ops::RangeBounds<T::Key>,
    {
        let mut scratch = self
            .keyed_scratch
            .try_borrow_mut()
            .map_err(|_| Error::KeyedStorageBusy)?;
        self.range_keyed_in(range, &mut scratch, out, visit)
    }

    fn range_keyed_in<T, R>(
        &self,
        range: R,
        scratch: &mut Vec<u8>,
        out: &mut T,
        visit: &mut dyn FnMut(&T) -> Result<bool>,
    ) -> Result<u64>
    where
        T: VarlitKeyedBlock,
        R: core::ops::RangeBounds<T::Key>,
    {
        use core::ops::Bound;
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        self.require_keyed_placement::<T>()?;
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let spec = self.spec;
        let source = FileTilesRead(&self.file);
        let engine = self.keyed_engine()?;
        let from = match range.start_bound() {
            Bound::Included(key) | Bound::Excluded(key) => {
                encode_keyed_storage_key_into::<T>(spec, key, scratch)?;
                Some((
                    &scratch[KEY_ENVELOPE..],
                    matches!(range.start_bound(), Bound::Included(_)),
                ))
            }
            Bound::Unbounded => None,
        };
        let cursor = match engine {
            KeyedEngine::Writer(writer) => {
                writer
                    .heap
                    .seek(&source, self.keyed_writer_ring(writer)?, T::ID, from)?
            }
            KeyedEngine::Reader(reader) => {
                self.with_keyed_read(reader, |keyed, ring| keyed.seek(&source, ring, T::ID, from))?
            }
        };
        let Some(cursor) = cursor else {
            return Ok(0);
        };
        let (to, to_inclusive) = match range.end_bound() {
            Bound::Included(key) => (Some(key), true),
            Bound::Excluded(key) => (Some(key), false),
            Bound::Unbounded => (None, false),
        };
        match to {
            Some(key) => encode_keyed_storage_key_into::<T>(spec, key, scratch)?,
            None => scratch.clear(),
        }
        let to_end = scratch.len();
        let max_payload = keyed_value_limit(spec);
        let endian = T::ENDIAN.unwrap_or(spec.endian);
        let mut visited = 0u64;
        let mut each = |ctx: &mut crate::keyed_heap::lookup::Ctx<'_>,
                        page: &[u8],
                        at: u64,
                        body: &crate::keyed_heap::tree::Body|
         -> Result<bool> {
            if body.value_len > max_payload {
                return Err(Error::LimitExceeded {
                    resource: "keyed record payload",
                    actual: body.value_len,
                    limit: max_payload,
                });
            }
            // No buffer is sized by a length the file could not hold.
            crate::keyed_heap::tree::check_record_len(
                ctx.source,
                body.key.len.saturating_add(body.value_len),
            )?;
            let key_len = crate::width::index(body.key.len)?;
            let total = key_len + crate::width::index(body.value_len)?;
            scratch.truncate(to_end);
            scratch
                .try_reserve(total)
                .map_err(|_| Error::AllocationFailed {
                    resource: "keyed record payload",
                    requested: total as u64,
                })?;
            scratch.resize(to_end + total, 0);
            crate::keyed_heap::tree::read_held(ctx, page, at, body, 0, &mut scratch[to_end..])?;
            let (bound, record) = scratch.split_at(to_end);
            let (key, value) = record.split_at(key_len);
            if to.is_some() {
                let order = key.cmp(&bound[KEY_ENVELOPE..]);
                if order.is_gt() || (order.is_eq() && !to_inclusive) {
                    return Ok(false);
                }
            }
            let mut budget = crate::collections::MaterializationBudget::new(spec);
            budget.decode_keyed_into(key, Endian::Big, out, crate::codec::KeyedPart::Key)?;
            budget.decode_keyed_into(value, endian, out, crate::codec::KeyedPart::ValueFields)?;
            visited += 1;
            visit(out)
        };
        match engine {
            KeyedEngine::Writer(writer) => {
                writer
                    .heap
                    .scan(&source, self.keyed_writer_ring(writer)?, cursor, &mut each)?;
            }
            KeyedEngine::Reader(reader) => self.with_keyed_read(reader, |keyed, ring| {
                keyed.scan(&source, ring, cursor, &mut each)
            })?,
        }
        Ok(visited)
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
