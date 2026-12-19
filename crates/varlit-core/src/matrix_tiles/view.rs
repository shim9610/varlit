//! Reading a snapshot: the file as of the last checkpoint, with every range
//! published since laid over it from the ring.

use super::arena::FixedRanges;
use super::fresh::{self, FRESH_AREA_LEN, FreshArea};
use super::geometry::{GROWING_CHUNKS, Geometry, META_FRESH_AT, TILE_HEADER_LEN, TileCoord};
use super::index::{self, Io, PageCache};
use super::store::TileSource;
use super::wal::{self, IndexRoot, Ring, RingHeader, SCAN_BUFFER, ScanEvent};
use crate::{Error, Result};

/// Where the newest snapshot-visible bytes of one range are in the ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OverlayEntry {
    pub generation: u64,
    /// Logical offset of the bytes in the ring.
    pub at: u64,
    pub len: u32,
}

impl super::arena::RangeLen for OverlayEntry {
    fn range_len(&self) -> u64 {
        u64::from(self.len)
    }
}

/// Scans of the whole ring a reader tries before reporting its snapshot
/// expired.
const REBUILD_ATTEMPTS: usize = 32;

/// Ring bytes per overlay entry the writer allows: the overlay of a ring of
/// `len` bytes holds `len / OVERLAY_BYTES_PER_ENTRY` ranges. A writer whose
/// open publication would need more streams the rest to an index, so every
/// snapshot's ring ranges fit an overlay of this size.
pub(crate) const OVERLAY_BYTES_PER_ENTRY: u64 = 256;

/// Published indexes a snapshot may need at once; the writer checkpoints
/// before a publication would make more.
pub(crate) const MAX_INDEXES: usize = 8;

/// The overlay capacity for `ring`.
pub(crate) fn overlay_capacity(ring: Ring) -> usize {
    crate::width::bounded((ring.len / OVERLAY_BYTES_PER_ENTRY).max(256), usize::MAX)
}

/// Scratch for a ring scan, taken once at open.
pub(crate) fn scan_buffer() -> Result<Box<[u8]>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(SCAN_BUFFER)
        .map_err(|_| Error::AllocationFailed {
            resource: "matrix scan buffer",
            requested: SCAN_BUFFER as u64,
        })?;
    bytes.resize(SCAN_BUFFER, 0);
    Ok(bytes.into_boxed_slice())
}

/// What a snapshot lays over the file: ranges in the ring, and the indexes
/// of publications that streamed past it, each kept for as long as its
/// generation is not in place. All of it was allocated at open.
pub(crate) struct Layers {
    /// The newest ring range of each target.
    pub(crate) overlay: FixedRanges<OverlayEntry>,
    /// Published indexes, oldest generation first.
    indexes: [(u64, IndexRoot); MAX_INDEXES],
    index_len: usize,
}

impl Layers {
    pub(crate) fn new(ring: Ring) -> Result<Self> {
        Ok(Self {
            overlay: FixedRanges::with_capacity(overlay_capacity(ring), "matrix overlay")?,
            indexes: [(0, IndexRoot::default()); MAX_INDEXES],
            index_len: 0,
        })
    }

    pub(crate) fn clear(&mut self) {
        self.overlay.clear();
        self.index_len = 0;
    }

    pub(crate) fn indexes(&self) -> &[(u64, IndexRoot)] {
        &self.indexes[..self.index_len]
    }

    /// Records a published index. More than [`MAX_INDEXES`] is a file no
    /// writer wrote.
    pub(crate) fn push_index(&mut self, generation: u64, root: IndexRoot) -> Result<()> {
        if self.index_len == MAX_INDEXES {
            return Err(Error::InvalidMatrixLayout);
        }
        self.indexes[self.index_len] = (generation, root);
        self.index_len += 1;
        Ok(())
    }

    /// Records a ring range. A full overlay first drops what is in place;
    /// `false` when it is still full.
    pub(crate) fn insert(&mut self, target: u64, entry: OverlayEntry, in_place: u64) -> bool {
        if self.overlay.insert(target, entry) {
            return true;
        }
        self.overlay.retain(|_, kept| kept.generation > in_place);
        self.overlay.insert(target, entry)
    }

    /// Forgets every range and index of generations up to `in_place`.
    pub(crate) fn drop_in_place(&mut self, in_place: u64, cache: &mut PageCache) {
        self.overlay.retain(|_, kept| kept.generation > in_place);
        let mut kept = 0;
        for i in 0..self.index_len {
            let (generation, root) = self.indexes[i];
            if generation > in_place {
                self.indexes[kept] = (generation, root);
                kept += 1;
            } else {
                cache.forget(generation);
            }
        }
        self.index_len = kept;
    }

    /// Reads `[at, at + buf.len())` as these layers show it over `source`,
    /// leaving out generations up to `skip` (in place already) and adding
    /// `open`, an index still being built, last. Indexes are laid oldest
    /// first; a ring range is laid over them unless an index of its
    /// generation or a newer one holds the same range. Returns the oldest
    /// generation laid (`u64::MAX` when none).
    pub(crate) fn fill(
        &self,
        cache: &mut PageCache,
        source: &dyn TileSource,
        at: u64,
        buf: &mut [u8],
        skip: u64,
        open: Option<(u64, IndexRoot)>,
    ) -> Result<u64> {
        let len = buf.len() as u64;
        let indexes = self.indexes().iter().copied().filter(|(g, _)| *g > skip);
        let any_index = open.is_some() || indexes.clone().next().is_some();
        let mut oldest = u64::MAX;
        // The newest range covering the whole read is read alone, without the
        // bytes it replaces. Ranges staged at one place are always the same
        // range (a slot, a tile's header and bitmap, a page), so a read inside
        // one has no other range of a newer generation over part of it. An
        // index holds a range over a ring range of its generation or older.
        let mut covering: Option<(u64, OverlayEntry)> = None;
        let mut partial = false;
        self.overlay
            .for_each_overlapping(at, len, &mut |target, entry| {
                if entry.generation > skip {
                    if target <= at && target + u64::from(entry.len) >= at + len {
                        covering = Some((target, *entry));
                    } else {
                        partial = true;
                    }
                }
                Ok(())
            })?;
        if any_index && !partial {
            for (generation, root) in indexes.clone().chain(open) {
                if covering.is_some_and(|(_, entry)| entry.generation > generation) {
                    continue;
                }
                let mut found = None;
                let mut other = false;
                index::for_each_overlapping(
                    cache,
                    Io::Read(source),
                    generation,
                    root,
                    at,
                    len,
                    &mut |target, bytes_at, bytes_len| {
                        if target <= at && target + u64::from(bytes_len) >= at + len {
                            found = Some((target, bytes_at, bytes_len));
                        } else {
                            other = true;
                        }
                        Ok(())
                    },
                )?;
                if other {
                    partial = true;
                    break;
                }
                if let Some((target, bytes_at, bytes_len)) = found {
                    covering = Some((
                        target,
                        OverlayEntry {
                            generation,
                            at: bytes_at,
                            len: bytes_len,
                        },
                    ));
                }
            }
        }
        if !partial && let Some((target, entry)) = covering {
            lay_entry(source, at, buf, target, entry)?;
            return Ok(entry.generation);
        }
        source.read_at(at, buf)?;
        for (generation, root) in indexes.chain(open) {
            index::for_each_overlapping(
                cache,
                Io::Read(source),
                generation,
                root,
                at,
                len,
                &mut |target, bytes_at, bytes_len| {
                    oldest = oldest.min(generation);
                    lay_entry(
                        source,
                        at,
                        buf,
                        target,
                        OverlayEntry {
                            generation,
                            at: bytes_at,
                            len: bytes_len,
                        },
                    )
                },
            )?;
        }
        self.overlay
            .for_each_overlapping(at, len, &mut |target, entry| {
                if entry.generation <= skip
                    || (any_index
                        && self.shadowed(cache, source, target, entry.generation, skip, open)?)
                {
                    return Ok(());
                }
                oldest = oldest.min(entry.generation);
                lay_entry(source, at, buf, target, *entry)
            })?;
        Ok(oldest)
    }

    /// Whether an index of `generation` or newer holds the range at
    /// `target`.
    fn shadowed(
        &self,
        cache: &mut PageCache,
        source: &dyn TileSource,
        target: u64,
        generation: u64,
        skip: u64,
        open: Option<(u64, IndexRoot)>,
    ) -> Result<bool> {
        let indexes = self.indexes().iter().copied().filter(|(g, _)| *g > skip);
        for (index_gen, root) in indexes.chain(open) {
            if index_gen < generation {
                continue;
            }
            let mut found = false;
            index::for_each_overlapping(
                cache,
                Io::Read(source),
                index_gen,
                root,
                target,
                1,
                &mut |key, _, _| {
                    found |= key == target;
                    Ok(())
                },
            )?;
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Reads `buf.len()` bytes of the ring entry `entry` overlapping `[at, ..)`
/// onto `buf`.
pub(crate) fn lay_entry(
    source: &dyn TileSource,
    at: u64,
    buf: &mut [u8],
    target: u64,
    entry: OverlayEntry,
) -> Result<()> {
    let start = at.max(target);
    let end = (at + buf.len() as u64).min(target + u64::from(entry.len));
    if start < end {
        source.read_at(
            entry.at + (start - target),
            &mut buf[crate::width::index(start - at)?..crate::width::index(end - at)?],
        )?;
    }
    Ok(())
}

/// Reads every block's region entry from the metadata record at `meta`
/// into `geom`. The entries are written once, when the matrix is created.
pub(crate) fn read_regions(
    geom: &mut Geometry,
    meta: u64,
    read: &mut dyn FnMut(u64, &mut [u8]) -> Result<()>,
) -> Result<()> {
    for block in 0..geom.blocks.len() {
        let mut entry = [0u8; 40];
        read(meta + geom.region_at(block), &mut entry)?;
        geom.decode_region(block, &entry)?;
    }
    Ok(())
}

/// The first present tile of `block` at global position `from` or later
/// (tiles numbered row-major over every tile row: position
/// `row * tile columns + col`): `(position, payload offset)`. A tile is present
/// once written: its header carries the magic. Chunks a growing matrix has
/// not allocated are skipped; every tile of an allocated one is looked at.
pub(crate) fn next_present_tile(
    geom: &Geometry,
    meta: u64,
    block: usize,
    from: u64,
    read: &mut dyn FnMut(u64, &mut [u8]) -> Result<()>,
    present: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<Option<(u64, u64)>> {
    let cols = geom.tile_cols(block);
    let mut at = from;
    for chunk in 0..geom.chunks() {
        // Chunks whose positions do not fit a `u64` hold no tile any key
        // reaches: the walk ends before them.
        let Some((first, end)) = geom
            .chunk_first_row(block, chunk)
            .ok()
            .and_then(|row| row.checked_mul(cols))
            .and_then(|first| {
                let tiles = geom.chunk_tiles(block, chunk).ok()?;
                Some((first, first.checked_add(tiles)?))
            })
        else {
            break;
        };
        if at >= end {
            continue;
        }
        at = at.max(first);
        let base = if chunk == 0 {
            geom.blocks[block].region.base
        } else {
            let mut entry = [0u8; 8];
            read(meta + geom.chunk_at(block, chunk), &mut entry)?;
            match u64::from_le_bytes(entry) {
                0 => {
                    at = end;
                    continue;
                }
                base => base,
            }
        };
        while at < end {
            let tile = geom.tile_at(block, base, at - first)?;
            let mut header = [0u8; crate::width::small(TILE_HEADER_LEN)];
            read(tile, &mut header)?;
            if present(&header) {
                return Ok(Some((at, tile)));
            }
            at += 1;
        }
    }
    Ok(None)
}

/// A read-only snapshot of a tiled matrix. Everything it holds was
/// allocated at open; following, reading and walking allocate nothing.
/// A reader's snapshot of a ring: the ranges published after the last
/// checkpoint it saw, laid over the file. It knows nothing of what the bytes
/// mean; a matrix ([`TileReader`]) and keyed storage both read through one.
pub(crate) struct RingReader {
    pub(crate) ring: Ring,
    snapshot: u64,
    /// Ring offset just past the snapshot's last frame.
    scanned_head: u64,
    layers: Layers,
    cache: PageCache,
    scratch: Box<[u8]>,
    /// The last header a read validated against.
    seen: RingHeader,
    /// The generation up to which `layers` hold nothing: what was in place
    /// when they were last trimmed. Kept apart from `seen`, which a read
    /// advances without trimming.
    trimmed: u64,
}
impl RingReader {
    /// Opens the newest published snapshot of the ring at `ring`
    /// (payload offset, length).
    pub(crate) fn open(source: &dyn TileSource, ring: (u64, u64)) -> Result<Self> {
        Self::open_with_cache_pages(source, ring, index::DEFAULT_CACHE_PAGES)
    }

    /// [`Self::open`] with a page cache of `pages` pages (at least
    /// [`index::MIN_CACHE_PAGES`]).
    pub(crate) fn open_with_cache_pages(
        source: &dyn TileSource,
        ring: (u64, u64),
        pages: usize,
    ) -> Result<Self> {
        let ring = Ring::within(ring.0, ring.1, source)?;
        let mut reader = Self {
            ring,
            snapshot: 0,
            scanned_head: 0,
            layers: Layers::new(ring)?,
            cache: PageCache::with_pages(pages)?,
            scratch: scan_buffer()?,
            seen: RingHeader::default(),
            trimmed: 0,
        };
        reader.rebuild(source)?;
        Ok(reader)
    }

    /// The generation this reader shows.
    pub(crate) const fn snapshot(&self) -> u64 {
        self.snapshot
    }

    /// The newest generation written in place, as this reader last read it
    /// from the ring header.
    pub(crate) const fn checkpointed(&self) -> u64 {
        self.seen.checkpointed
    }

    /// Adds what a scan reports to `layers`.
    fn adopt(layers: &mut Layers, event: ScanEvent, in_place: u64) -> Result<()> {
        match event {
            ScanEvent::Entry(generation, scanned) => {
                let entry = OverlayEntry {
                    generation,
                    at: scanned.at,
                    len: scanned.len,
                };
                if layers.insert(scanned.target, entry, in_place) {
                    Ok(())
                } else {
                    // A writer never publishes more ring ranges than an
                    // overlay of its ring holds.
                    Err(Error::InvalidMatrixLayout)
                }
            }
            ScanEvent::Index(generation, root) => layers.push_index(generation, root),
            ScanEvent::Committed(..) | ScanEvent::Check(..) => Ok(()),
        }
    }

    fn rebuild(&mut self, source: &dyn TileSource) -> Result<()> {
        // A checkpoint that reclaims frames during the scan spoils it; a
        // slow reader (a loaded machine) may need several passes.
        for _ in 0..REBUILD_ATTEMPTS {
            let header = self.ring.read_header(source)?;
            self.ring.load_segments(source)?;
            if !header.fits(self.ring.area()) {
                return Err(Error::InvalidMatrixLayout);
            }
            self.layers.clear();
            let layers = &mut self.layers;
            let mut src = source;
            let end = wal::scan(
                &mut src,
                self.ring,
                header.rule,
                header.tail,
                header.checkpointed + 1,
                header.published,
                &mut self.scratch,
                &mut |_, event| Self::adopt(layers, event, header.checkpointed),
            )?;
            // The frames were read while a writer may have been reusing their
            // space: they count only if the ring still keeps them now. What
            // they prove is the snapshot, as for a writer's recovery: a frame
            // that does not verify ends it, even if the header names a later
            // generation.
            let after = self.ring.read_header(source)?;
            if after.reclaimed <= header.checkpointed {
                self.snapshot = end.published;
                self.scanned_head = end.head;
                self.seen = after;
                self.trimmed = header.checkpointed;
                return Ok(());
            }
        }
        Err(Error::SnapshotExpired {
            snapshot: self.snapshot,
            checkpointed: self.seen.checkpointed,
        })
    }

    /// Adopts the newest published generation. Returns whether it changed.
    pub(crate) fn follow(&mut self, source: &dyn TileSource) -> Result<bool> {
        let header = self.ring.read_header(source)?;
        // Segments the writer added before writing this header: read after
        // it, the table names every segment it points into.
        self.ring.load_segments(source)?;
        if !header.fits(self.ring.area()) {
            return Err(Error::InvalidMatrixLayout);
        }
        if header.published == self.snapshot {
            self.seen = header;
            return Ok(false);
        }
        if header.reclaimed > self.snapshot {
            // The frames after this snapshot are gone from the ring: start
            // over from what it keeps.
            self.rebuild(source)?;
            return Ok(true);
        }
        // What the file already holds no longer needs the ring. A read may
        // have seen this header already (`seen`), but only this trims.
        if header.checkpointed > self.trimmed {
            self.layers
                .drop_in_place(header.checkpointed, &mut self.cache);
            self.trimmed = header.checkpointed;
        }
        let layers = &mut self.layers;
        let mut src = source;
        let end = wal::scan(
            &mut src,
            self.ring,
            header.rule,
            self.scanned_head,
            self.snapshot + 1,
            header.published,
            &mut self.scratch,
            &mut |_, event| Self::adopt(layers, event, header.checkpointed),
        )?;
        let after = self.ring.read_header(source)?;
        // A scan cut short may have adopted part of a generation: only a
        // rebuild tells what the ring still proves.
        if after.reclaimed > self.snapshot || end.published < header.published {
            self.rebuild(source)?;
            return Ok(true);
        }
        self.snapshot = end.published;
        self.scanned_head = end.head;
        self.seen = after;
        Ok(true)
    }

    /// Reads `buf` at `at` as the newest published generation shows it,
    /// without adopting it: the snapshot, its layers and its scan position
    /// stay as they are. Frames after the snapshot are scanned through the
    /// reader's scratch and laid over a read of the snapshot, or over the
    /// bytes in place once the ring no longer keeps what follows the
    /// snapshot. Allocates nothing.
    ///
    /// The result counts only if the ring still keeps every frame laid and
    /// the file holds nothing newer than the generation read, as for
    /// [`Self::rebuild`] and [`Self::read`]; otherwise it is read again.
    pub(crate) fn read_newest(
        &mut self,
        source: &dyn TileSource,
        at: u64,
        buf: &mut [u8],
    ) -> Result<()> {
        for _ in 0..REBUILD_ATTEMPTS {
            let header = self.ring.read_header(source)?;
            self.ring.load_segments(source)?;
            if !header.fits(self.ring.area()) {
                return Err(Error::InvalidMatrixLayout);
            }
            if header.published == self.snapshot {
                return self.read(source, at, buf);
            }
            let incremental = header.reclaimed <= self.snapshot
                && header.mark <= self.snapshot
                && match self.read(source, at, buf) {
                    Ok(()) => true,
                    Err(Error::SnapshotExpired { .. }) => false,
                    Err(error) => return Err(error),
                };
            let (from, first, keep) = if incremental {
                (self.scanned_head, self.snapshot + 1, self.snapshot)
            } else {
                source.read_at(at, buf)?;
                (header.tail, header.checkpointed + 1, header.checkpointed)
            };
            let len = buf.len() as u64;
            let cache = &mut self.cache;
            let mut src = source;
            let scanned = wal::scan(
                &mut src,
                self.ring,
                header.rule,
                from,
                first,
                header.published,
                &mut self.scratch,
                &mut |source, event| match event {
                    ScanEvent::Entry(generation, e) => lay_entry(
                        *source,
                        at,
                        buf,
                        e.target,
                        OverlayEntry {
                            generation,
                            at: e.at,
                            len: e.len,
                        },
                    ),
                    ScanEvent::Index(generation, root) => index::for_each_overlapping(
                        cache,
                        Io::Read(*source),
                        generation,
                        root,
                        at,
                        len,
                        &mut |target, bytes_at, bytes_len| {
                            lay_entry(
                                *source,
                                at,
                                buf,
                                target,
                                OverlayEntry {
                                    generation,
                                    at: bytes_at,
                                    len: bytes_len,
                                },
                            )
                        },
                    ),
                    ScanEvent::Committed(..) | ScanEvent::Check(..) => Ok(()),
                },
            );
            let after = self.ring.read_header(source)?;
            // Frames the writer reused while they were read: read again.
            if after.reclaimed > keep {
                continue;
            }
            let end = scanned?;
            // A read in place may have caught a checkpoint of a generation
            // newer than the one laid over it, part written.
            let in_place_newer = !incremental && after.mark > header.published;
            if end.published >= header.published && !in_place_newer {
                return Ok(());
            }
        }
        Err(Error::SnapshotExpired {
            snapshot: self.snapshot,
            checkpointed: self.seen.checkpointed,
        })
    }

    /// Reads `buf.len()` bytes at logical `offset` as of this snapshot.
    pub(crate) fn read(
        &mut self,
        source: &dyn TileSource,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<()> {
        for _ in 0..8 {
            let before = self.seen;
            // Frames the ring no longer promises are in place by now.
            let laid =
                self.layers
                    .fill(&mut self.cache, source, offset, buf, before.reclaimed, None);
            let after = self.ring.read_header(source)?;
            self.seen = after;
            if after.mark > self.snapshot {
                return Err(Error::SnapshotExpired {
                    snapshot: self.snapshot,
                    checkpointed: after.mark,
                });
            }
            match laid {
                Ok(laid_oldest) if laid_oldest > after.reclaimed => return Ok(()),
                Ok(_) => {}
                // An index page read while the writer reused its space does
                // not check out; the header then shows the reclaim.
                Err(_) if after.reclaimed > before.reclaimed => {}
                Err(error) => return Err(error),
            }
        }
        Err(Error::SnapshotExpired {
            snapshot: self.snapshot,
            checkpointed: self.seen.checkpointed,
        })
    }

    /// Reads without validating: the caller validates once for a batch
    /// with [`Self::settle`]. Returns the oldest generation laid
    /// (`u64::MAX` when none).
    pub(crate) fn read_unsettled(
        &mut self,
        source: &dyn TileSource,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<u64> {
        let before = self.seen;
        match self
            .layers
            .fill(&mut self.cache, source, offset, buf, before.reclaimed, None)
        {
            Ok(laid) => Ok(laid),
            // Settled below: a reclaim shows as an expired batch.
            Err(_) if self.ring.read_header(source)?.reclaimed > before.reclaimed => Ok(0),
            Err(error) => Err(error),
        }
    }
    /// Calls `visit` with every range this snapshot reads from the ring or
    /// an index, in the order they must be laid.
    #[cfg(feature = "mmap")]
    pub(crate) fn for_each_overlay(
        &mut self,
        source: &dyn TileSource,
        visit: &mut dyn FnMut(u64, OverlayEntry) -> Result<()>,
    ) -> Result<()> {
        let skip = self.seen.reclaimed;
        let upto = self.snapshot;
        for_each_layered(
            &self.layers,
            &mut self.cache,
            source,
            skip,
            upto,
            None,
            visit,
        )
    }

    /// Validates every [`Self::read_unsettled`] since the last settle, whose
    /// oldest laid generation is `laid_oldest`: `Ok(true)` when they all
    /// show this snapshot, `Ok(false)` when the ring moved under them and
    /// the batch must be read again, an error when the snapshot expired.
    pub(crate) fn settle(&mut self, source: &dyn TileSource, laid_oldest: u64) -> Result<bool> {
        let after = self.ring.read_header(source)?;
        let before = self.seen;
        self.seen = after;
        if after.mark > self.snapshot {
            return Err(Error::SnapshotExpired {
                snapshot: self.snapshot,
                checkpointed: after.mark,
            });
        }
        // A reclaim the reads did not know about may have skipped a range
        // they should have laid, or laid one being overwritten.
        Ok(laid_oldest > after.reclaimed && after.reclaimed == before.reclaimed)
    }
}

/// A matrix reader: tiles at computed positions over a [`RingReader`]
/// snapshot.
pub(crate) struct TileReader {
    pub(crate) geom: Geometry,
    pub(crate) meta: u64,
    pub(crate) reader: RingReader,
    /// The fresh-tile area as of this snapshot (see [`super::fresh`]).
    pub(crate) fresh: FreshArea,
    /// Published chunk offsets of growing blocks, [`GROWING_CHUNKS`] per
    /// block, 0 where not read yet. A chunk's offset is written once, when
    /// the chunk is appended, and never changes, so a value read and
    /// validated once holds for every later snapshot. Allocated at open.
    chunk_bases: Box<[u64]>,
    /// A chunk offset read without validation, cached once the pass that
    /// read it settles: `(block, chunk, base)`.
    pending_chunk: Option<(usize, u64, u64)>,
    /// Tiles located for reads, for the storage statistics.
    pub(crate) tile_reads: u64,
}

impl TileReader {
    /// Opens the newest published snapshot of the matrix whose metadata
    /// record payload is at `meta`.
    pub(crate) fn open(source: &dyn TileSource, mut geom: Geometry, meta: u64) -> Result<Self> {
        let mut fixed = [0u8; crate::width::small(super::geometry::META_FIXED_LEN)];
        source.read_at(meta, &mut fixed)?;
        let ring = geom.decode_meta(&fixed)?;
        read_regions(&mut geom, meta, &mut |at, buf| source.read_at(at, buf))?;
        let reader = RingReader::open(source, ring)?;
        let fresh = read_fresh_area(source, meta)?;
        let slots = geom
            .blocks
            .len()
            .checked_mul(crate::width::index(GROWING_CHUNKS)?)
            .ok_or(Error::InvalidMatrixLayout)?;
        let mut chunk_bases = Vec::new();
        chunk_bases
            .try_reserve_exact(slots)
            .map_err(|_| Error::AllocationFailed {
                resource: "matrix chunk offsets",
                requested: (slots as u64).saturating_mul(8),
            })?;
        chunk_bases.resize(slots, 0);
        Ok(Self {
            geom,
            meta,
            reader,
            fresh,
            chunk_bases: chunk_bases.into_boxed_slice(),
            pending_chunk: None,
            tile_reads: 0,
        })
    }

    /// The cached offset of `block`'s chunk `chunk`, 0 when not cached.
    fn cached_chunk(&self, block: usize, chunk: u64) -> u64 {
        crate::width::index(GROWING_CHUNKS)
            .ok()
            .and_then(|per| block.checked_mul(per))
            .and_then(|at| at.checked_add(usize::try_from(chunk).ok()?))
            .and_then(|at| self.chunk_bases.get(at).copied())
            .unwrap_or(0)
    }

    fn cache_chunk(&mut self, block: usize, chunk: u64, base: u64) {
        let slot = crate::width::index(GROWING_CHUNKS)
            .ok()
            .and_then(|per| block.checked_mul(per))
            .and_then(|at| at.checked_add(usize::try_from(chunk).ok()?))
            .and_then(|at| self.chunk_bases.get_mut(at));
        if let Some(slot) = slot {
            *slot = base;
        }
    }

    /// Ends a pass of unvalidated reads: a chunk offset it read is cached
    /// when the pass `settled`, and forgotten otherwise.
    pub(crate) fn finish_pass(&mut self, settled: bool) {
        if let Some((block, chunk, base)) = self.pending_chunk.take()
            && settled
        {
            self.cache_chunk(block, chunk, base);
        }
    }

    /// Moves to the newest publication; `true` when it changed. The
    /// fresh-tile area is read after the ring: whatever it vouches for was
    /// made durable before the publication that shows it.
    pub(crate) fn follow(&mut self, source: &dyn TileSource) -> Result<bool> {
        let changed = self.reader.follow(source)?;
        if changed {
            self.fresh = read_fresh_area(source, self.meta)?;
        }
        Ok(changed)
    }

    /// Whether this snapshot shows the tile whose header is `header`.
    pub(crate) fn visible(&self, header: &[u8]) -> bool {
        fresh::visible_at(&self.fresh, self.reader.snapshot(), header)
    }

    /// The payload offset of `block`'s tile `coord`, if its chunk exists,
    /// read and validated against this snapshot.
    pub(crate) fn tile(
        &mut self,
        source: &dyn TileSource,
        block: usize,
        coord: TileCoord,
    ) -> Result<Option<u64>> {
        self.tile_reads += 1;
        match TileReader::locate(&self.geom, self.meta, block, coord)? {
            Located::At(offset) => Ok(Some(offset)),
            Located::Chunk { chunk, at, index } => {
                let cached = self.cached_chunk(block, chunk);
                if cached != 0 {
                    return self.geom.tile_at(block, cached, index).map(Some);
                }
                let mut entry = [0u8; 8];
                self.reader.read(source, at, &mut entry)?;
                match u64::from_le_bytes(entry) {
                    0 => Ok(None),
                    base => {
                        self.cache_chunk(block, chunk, base);
                        self.geom.tile_at(block, base, index).map(Some)
                    }
                }
            }
        }
    }

    /// [`Self::tile`] without validating: the caller settles the pass
    /// ([`RingReader::settle`]) with `oldest`, lowered here to the oldest
    /// generation the read laid.
    pub(crate) fn tile_unsettled(
        &mut self,
        source: &dyn TileSource,
        block: usize,
        coord: TileCoord,
        oldest: &mut u64,
    ) -> Result<Option<u64>> {
        self.tile_reads += 1;
        match TileReader::locate(&self.geom, self.meta, block, coord)? {
            Located::At(offset) => Ok(Some(offset)),
            Located::Chunk { chunk, at, index } => {
                let cached = self.cached_chunk(block, chunk);
                if cached != 0 {
                    return self.geom.tile_at(block, cached, index).map(Some);
                }
                let mut entry = [0u8; 8];
                let laid = self.reader.read_unsettled(source, at, &mut entry)?;
                *oldest = (*oldest).min(laid);
                match u64::from_le_bytes(entry) {
                    0 => Ok(None),
                    base => {
                        self.pending_chunk = Some((block, chunk, base));
                        self.geom.tile_at(block, base, index).map(Some)
                    }
                }
            }
        }
    }

    fn locate(geom: &Geometry, meta: u64, block: usize, coord: TileCoord) -> Result<Located> {
        let (chunk, index) = geom.locate_tile(block, coord)?;
        if chunk == 0 {
            return geom
                .tile_at(block, geom.blocks[block].region.base, index)
                .map(Located::At);
        }
        Ok(Located::Chunk {
            chunk,
            at: meta + geom.chunk_at(block, chunk),
            index,
        })
    }
}

/// The fresh-tile area of the matrix whose metadata is at `meta`. A writer
/// rewrites it in place, so a read torn by one is read again.
fn read_fresh_area(source: &dyn TileSource, meta: u64) -> Result<FreshArea> {
    let mut bytes = [0u8; crate::width::small(FRESH_AREA_LEN)];
    for _ in 0..8 {
        source.read_at(meta + META_FRESH_AT, &mut bytes)?;
        if let Ok(area) = FreshArea::decode(&bytes) {
            return Ok(area);
        }
    }
    Err(Error::InvalidMatrixLayout)
}

/// Where a tile is: computed outright (chunk 0), or in a later chunk whose
/// offset is at `at` in the metadata record.
enum Located {
    At(u64),
    Chunk { chunk: u64, at: u64, index: u64 },
}

/// Every range `layers` lays over the file, indexes oldest first and then
/// the ring ranges no newer index holds: laying them in this order gives
/// what a read sees.
#[cfg(feature = "mmap")]
pub(crate) fn for_each_layered(
    layers: &Layers,
    cache: &mut PageCache,
    source: &dyn TileSource,
    skip: u64,
    upto: u64,
    open: Option<(u64, IndexRoot)>,
    visit: &mut dyn FnMut(u64, OverlayEntry) -> Result<()>,
) -> Result<()> {
    for (generation, root) in layers
        .indexes()
        .iter()
        .copied()
        .filter(|(g, _)| *g > skip && *g <= upto)
        .chain(open)
    {
        index::for_each(
            cache,
            Io::Read(source),
            generation,
            root,
            &mut |_, target, at, len| {
                visit(
                    target,
                    OverlayEntry {
                        generation,
                        at,
                        len,
                    },
                )
            },
        )?;
    }
    let any_index = open.is_some() || layers.indexes().iter().any(|(g, _)| *g > skip);
    layers.overlay.for_each(&mut |target, entry| {
        if entry.generation <= skip
            || entry.generation > upto
            || (any_index
                && layers.shadowed(cache, source, target, entry.generation, skip, open)?)
        {
            return Ok(());
        }
        visit(target, *entry)
    })
}
