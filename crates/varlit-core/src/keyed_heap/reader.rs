//! A reader of keyed storage: one published generation, kept until it
//! follows. Every read is checked against the ring: a reader the ring has
//! moved past gets `SnapshotExpired` and must follow, never a mixed
//! answer.

use super::cache::{Cached, PageCache};
use super::lookup::{Ctx, View};
use super::node::NODE_BYTES;
use super::tree::{self, KeySrc};
use super::{Fixed, META_FIXED_LEN, META_ROOTS_AT, META_ROOTS_LEN, META_STATE_AT, Roots, State};
use crate::matrix_tiles::store::TileSource;
use crate::matrix_tiles::view::RingReader;
use crate::{Error, Result};

/// The ring reader it reads through is passed to every call: its own, or,
/// in a file whose matrix shares the ring, the matrix reader's, so both show
/// one generation.
pub(crate) struct KeyedReader {
    pub(crate) meta: u64,
    /// The creation identity in the metadata record, as read at open.
    creation: [u8; 16],
    state: State,
    roots: Roots,
    /// Tree pages of this snapshot, kept in memory taken at open.
    cache: PageCache,
    /// Whether the pages carry an identity to check.
    identity: bool,
    /// Lookups run, for the storage statistics.
    lookups: u64,
}

impl KeyedReader {
    /// Opens the newest published generation of the keyed storage whose
    /// metadata payload is at `meta`, and a ring reader of its ring. `log`
    /// says whether the format keeps a log region area in the record: a
    /// record of the other layout is refused by its version.
    pub(crate) fn open(
        source: &dyn TileSource,
        meta: u64,
        log: bool,
    ) -> Result<(Self, RingReader)> {
        let fixed = Self::fixed(source, meta)?.require_log(log)?;
        let mut ring = RingReader::open(source, fixed.ring)?;
        let cache = PageCache::new(fixed.identity)?;
        let reader = Self::open_with(source, &mut ring, meta, fixed, cache)?;
        Ok((reader, ring))
    }

    /// [`Self::open`] for keyed storage that only hosts the ring of a
    /// log-only format's log region: it holds no keyed block, so the reader
    /// keeps no tree page, and the ring reader keeps the fewest pages
    /// (`matrix_tiles::index::MIN_CACHE_PAGES`) in place of the 1 MiB a
    /// matrix or keyed reader keeps.
    pub(crate) fn open_ring_host(source: &dyn TileSource, meta: u64) -> Result<(Self, RingReader)> {
        let fixed = Self::fixed(source, meta)?.require_log(true)?;
        let mut ring = RingReader::open_with_cache_pages(
            source,
            fixed.ring,
            crate::matrix_tiles::index::MIN_CACHE_PAGES,
        )?;
        let reader = Self::open_with(
            source,
            &mut ring,
            meta,
            fixed,
            PageCache::none(fixed.identity),
        )?;
        Ok((reader, ring))
    }

    /// Opens the keyed storage at `meta` at the generation `reader`, a
    /// reader of the ring it names, shows.
    pub(crate) fn open_on(
        source: &dyn TileSource,
        reader: &mut RingReader,
        meta: u64,
    ) -> Result<Self> {
        // In a file with a matrix the log region area is in the matrix's
        // metadata record, never here.
        let fixed = Self::fixed(source, meta)?.require_log(false)?;
        let cache = PageCache::new(fixed.identity)?;
        Self::open_with(source, reader, meta, fixed, cache)
    }

    fn open_with(
        source: &dyn TileSource,
        reader: &mut RingReader,
        meta: u64,
        fixed: Fixed,
        cache: PageCache,
    ) -> Result<Self> {
        if fixed.ring != (reader.ring.base, reader.ring.len) {
            return Err(Error::InvalidCanonicalEncoding(
                "keyed storage names another ring than the matrix",
            ));
        }
        let mut keyed = Self {
            meta,
            creation: fixed.creation,
            state: State::default(),
            roots: Roots::default(),
            cache,
            identity: fixed.identity,
            lookups: 0,
        };
        keyed.load_state(source, reader)?;
        // Every page the metadata names is inside the file. A follow
        // adopts what a live writer published after this and decodes it
        // with the same checks but this one.
        let file_len = source.len()?;
        keyed.state.check_within(file_len)?;
        keyed.roots.check_within(file_len)?;
        Ok(keyed)
    }

    /// Whether the file still holds the keyed storage this reader opened:
    /// `false` once it was emptied and created again in place.
    pub(crate) fn same_creation(&self, source: &dyn TileSource) -> Result<bool> {
        crate::matrix_tiles::store::same_creation(
            source,
            self.meta + super::META_CREATION_AT,
            &self.creation,
        )
    }

    fn fixed(source: &dyn TileSource, meta: u64) -> Result<Fixed> {
        let mut bytes = [0u8; crate::width::small(META_FIXED_LEN)];
        source.read_at(meta, &mut bytes)?;
        Fixed::decode(&bytes)
    }

    fn load_state(&mut self, source: &dyn TileSource, reader: &mut RingReader) -> Result<()> {
        let mut raw = [0u8; State::FIELDS * 8];
        reader.read(source, self.meta + META_STATE_AT, &mut raw)?;
        let state = State::decode(&raw)?;
        let mut raw = [0u8; crate::width::small(META_ROOTS_LEN)];
        reader.read(source, self.meta + META_ROOTS_AT, &mut raw)?;
        self.roots = Roots::decode(&raw)?;
        self.state = state;
        Ok(())
    }

    /// Whether pages read from the file have their checksum checked (off
    /// for a trusted file).
    pub(crate) fn set_verify(&mut self, verify: bool) {
        self.cache.verify = verify;
    }

    /// The height of the tallest tree of this snapshot.
    pub(crate) fn tallest(&self) -> u64 {
        self.roots.tallest()
    }

    /// Cumulative `(lookups, page hits, page loads)`: whole tree pages
    /// taken from the page cache, and read through the snapshot.
    pub(crate) const fn page_counters(&self) -> (u64, u64, u64) {
        (self.lookups, self.cache.hits, self.cache.misses)
    }

    pub(crate) const fn state(&self) -> &State {
        &self.state
    }

    /// Adopts the newest published generation. Returns whether it changed.
    pub(crate) fn follow(
        &mut self,
        source: &dyn TileSource,
        reader: &mut RingReader,
    ) -> Result<bool> {
        if !reader.follow(source)? {
            return Ok(false);
        }
        self.adopt(source, reader)?;
        Ok(true)
    }

    /// Takes the generation `reader` moved to (by the matrix, on a shared
    /// ring): this snapshot's pages are dropped and its state read again.
    pub(crate) fn adopt(&mut self, source: &dyn TileSource, reader: &mut RingReader) -> Result<()> {
        self.cache.clear();
        self.load_state(source, reader)
    }

    /// Positions a scan of `block_id`'s records (see
    /// [`super::heap::KeyedHeap::seek`]). Its reads, and the scan's, are
    /// checked against the ring one by one: a reader the ring moves past
    /// gets `SnapshotExpired`.
    pub(crate) fn seek(
        &mut self,
        source: &dyn TileSource,
        reader: &mut RingReader,
        block_id: u32,
        from: Option<(&[u8], bool)>,
    ) -> Result<Option<tree::Cursor>> {
        let Some(slot) = self.roots.find(block_id) else {
            return Ok(None);
        };
        let mut page = [0u8; NODE_BYTES];
        let mut view = Cached {
            inner: reader,
            cache: &mut self.cache,
            missed: false,
        };
        let mut ctx = Ctx::new(&mut view, source, self.identity);
        tree::seek(&mut ctx, self.roots.slots[slot].root(), from, &mut page).map(Some)
    }

    /// Visits records in key order from `cursor` (see [`tree::scan`]).
    pub(crate) fn scan(
        &mut self,
        source: &dyn TileSource,
        reader: &mut RingReader,
        cursor: tree::Cursor,
        visit: &mut tree::Visit<'_>,
    ) -> Result<()> {
        let mut page = [0u8; NODE_BYTES];
        let mut view = Cached {
            inner: reader,
            cache: &mut self.cache,
            missed: false,
        };
        let mut ctx = Ctx::new(&mut view, source, self.identity);
        tree::scan(&mut ctx, cursor, &mut page, visit)
    }

    /// Finds the record `of` names and passes its payload from offset
    /// `from` to `visit` a part of `buf.len()` bytes at a time (see
    /// [`tree::find_value_parts`]). Every read is checked against the ring,
    /// as a scan's are: the parts are one snapshot's, and a reader the ring
    /// moves past gets `SnapshotExpired`.
    pub(crate) fn value_parts(
        &mut self,
        source: &dyn TileSource,
        reader: &mut RingReader,
        of: tree::ValueOf<'_>,
        from: u64,
        buf: &mut [u8],
        visit: &mut tree::Part<'_>,
    ) -> Result<Option<u64>> {
        self.lookups += 1;
        let Some(slot) = self.roots.find(of.block_id) else {
            return Ok(None);
        };
        let mut view = Cached {
            inner: reader,
            cache: &mut self.cache,
            missed: false,
        };
        let mut ctx = Ctx::new(&mut view, source, self.identity);
        let root = self.roots.slots[slot].root();
        tree::find_value_parts(&mut ctx, root, of, from, buf, visit)
    }

    /// Finds `key` of `block_id` and reads its payload into `buf`, checking
    /// the ring once for the whole lookup instead of on every read; runs it
    /// again (up to eight times) when the ring moved under it.
    ///
    /// `encode` writes the key into `buf` at `key_at..` before each attempt:
    /// the payload overwrites it. A payload longer than `max_payload` is
    /// refused. Returns whether the key was found.
    pub(crate) fn get(
        &mut self,
        source: &dyn TileSource,
        reader: &mut RingReader,
        lookup: Lookup,
        buf: &mut Vec<u8>,
        encode: &mut dyn FnMut(&mut Vec<u8>) -> Result<()>,
    ) -> Result<bool> {
        self.lookups += 1;
        for _ in 0..8 {
            let mut unsettled = Unsettled {
                reader,
                oldest: u64::MAX,
            };
            let mut view = Cached {
                inner: &mut unsettled,
                cache: &mut self.cache,
                missed: false,
            };
            let result = attempt(
                &mut view,
                source,
                (&self.roots, self.identity),
                lookup,
                buf,
                encode,
            );
            let missed = view.missed;
            let oldest = unsettled.oldest;
            // Nothing came from the file: every page was this snapshot's,
            // kept from reads that settled, so the answer is the snapshot's.
            if !missed && result.is_ok() {
                return result;
            }
            // Settle even after an error: a damaged-looking record read
            // while the ring moved is read again, not reported.
            match reader.settle(source, oldest) {
                Ok(true) => return result,
                Ok(false) => {}
                Err(error) => {
                    self.cache.clear();
                    return Err(error);
                }
            }
            // Pages this attempt kept may have been read while the ring
            // moved under them.
            self.cache.clear();
        }
        Err(Error::SnapshotExpired {
            snapshot: reader.snapshot(),
            checkpointed: 0,
        })
    }
}

/// What a lookup asks for: the block type, where the key starts in the
/// buffer `encode` fills, and the largest payload it may return.
#[derive(Clone, Copy)]
pub(crate) struct Lookup {
    pub(crate) block_id: u32,
    pub(crate) key_at: usize,
    pub(crate) max_payload: u64,
}

/// One unvalidated lookup of [`KeyedReader::get`].
fn attempt(
    view: &mut dyn View,
    source: &dyn TileSource,
    (roots, identity): (&Roots, bool),
    lookup: Lookup,
    buf: &mut Vec<u8>,
    encode: &mut dyn FnMut(&mut Vec<u8>) -> Result<()>,
) -> Result<bool> {
    let Lookup {
        block_id,
        key_at,
        max_payload,
    } = lookup;
    encode(buf)?;
    let key = buf.get(key_at..).ok_or(Error::InvalidFormatSpec(
        "keyed lookup key starts past its buffer",
    ))?;
    let Some(slot) = roots.find(block_id) else {
        return Ok(false);
    };
    let mut page = [0u8; NODE_BYTES];
    let mut ctx = Ctx::new(view, source, identity);
    let key = KeySrc::Parts(key);
    let (path, found) = tree::find(&mut ctx, roots.slots[slot].root(), &key, &mut page)?;
    let Some(body) = found else {
        return Ok(false);
    };
    let len = body.value_len;
    if len > max_payload {
        return Err(Error::LimitExceeded {
            resource: "keyed record payload",
            actual: len,
            limit: max_payload,
        });
    }
    let len = crate::width::index(len)?;
    buf.clear();
    buf.try_reserve(len).map_err(|_| Error::AllocationFailed {
        resource: "keyed record payload",
        requested: len as u64,
    })?;
    buf.resize(len, 0);
    // The leaf is still in `page`: what the cell keeps comes from it.
    tree::read_held(&mut ctx, &page, path.pages[0], &body, body.key.len, buf)?;
    Ok(true)
}

/// Reads of one lookup that do not check the ring; [`RingReader::settle`]
/// checks them together at its end.
struct Unsettled<'a> {
    reader: &'a mut RingReader,
    /// The oldest generation any read laid.
    oldest: u64,
}

impl View for Unsettled<'_> {
    fn read(&mut self, source: &dyn TileSource, at: u64, buf: &mut [u8]) -> Result<()> {
        let laid = self.reader.read_unsettled(source, at, buf)?;
        self.oldest = self.oldest.min(laid);
        Ok(())
    }
}
