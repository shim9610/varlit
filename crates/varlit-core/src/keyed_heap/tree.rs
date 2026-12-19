//! Finding keys in the B-tree, the same for the writer and a reader: only
//! the [`View`](super::lookup::View) its bytes come through differs. Each
//! page of a path is read whole (4 KiB) and searched in memory.
//!
//! A key is the user's key bytes; each block type has its own tree. A
//! leaf cell holds a record (key then value):
//! whole when it is short, else its first bytes, the rest in a chain of
//! overflow pages. An interior cell holds a child and a separator, whose
//! bytes past [`SEP_LOCAL`] are in an overflow chain too.

use super::identity::{self, UNCHECKED};
use super::lookup::Ctx;
use super::node::{self, NODE_BYTES};
use super::{NO_PAGE, corrupt};
use crate::Result;
use crate::matrix_tiles::store::TileSource;
use core::cmp::Ordering;

/// The deepest tree: an interior page holds at least a dozen entries.
pub(crate) const MAX_HEIGHT: usize = 32;
/// A cell's first byte: its record or separator continues in overflow pages.
pub(crate) const FLAG_OVERFLOW: u8 = 1;
/// Record bytes a leaf cell holds whole; past it, a cell keeps between
/// `MIN_LOCAL` and `MAX_LOCAL` bytes, chosen so the overflow pages are full.
pub(crate) const MAX_LOCAL: u64 = 1024;
pub(crate) const MIN_LOCAL: u64 = 256;
/// Separator bytes an interior cell holds.
pub(crate) const SEP_LOCAL: u64 = 256;

/// An overflow page: link (16) | magic | used u16 | zero u16 | next u64 |
/// checksum u32 | data.
pub(crate) const OVERFLOW_MAGIC: &[u8; 4] = b"VKOV";
pub(crate) const OVERFLOW_AT: usize = 36;
/// Where a page keeps the CRC32 of its bytes past the link (with these four
/// bytes zero): in a tree page's header, after an overflow page's next.
pub(crate) const TREE_CRC_AT: usize = 28;
pub(crate) const OVERFLOW_CRC_AT: usize = 32;

/// Where `page` keeps its checksum, by its magic; `None` for no page kind.
fn crc_at(page: &[u8]) -> Option<usize> {
    let magic = page.get(16..20)?;
    if magic == super::node::LEAF_MAGIC || magic == super::node::INTERIOR_MAGIC {
        Some(TREE_CRC_AT)
    } else if magic == OVERFLOW_MAGIC {
        Some(OVERFLOW_CRC_AT)
    } else {
        None
    }
}

/// The CRC32 of a page at file offset `offset`, its checksum field (at
/// `at`) read as zero. Without page identities (`identity` false) it covers
/// the bytes past the link: the link changes when the page is freed, and a
/// free page is never read as a tree or overflow page. With them it covers
/// the page's offset first, so a page written at another offset than its
/// own fails it, and a tree page's link too ([`identity`]); an overflow
/// page's link is still left out, as it may be written in place without it.
fn page_crc(page: &[u8], at: usize, offset: u64, identity: bool) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    let mut from = identity::LINK_BYTES;
    if identity {
        crc.update(&offset.to_le_bytes());
        if at == TREE_CRC_AT {
            from = 0;
        }
    }
    crc.update(&page[from..at]);
    crc.update(&[0; 4]);
    crc.update(&page[at + 4..]);
    crc.finalize()
}

/// Stores the checksum of a tree or overflow page to be written at file
/// offset `offset`, in storage whose pages carry an identity or not.
pub(crate) fn seal(page: &mut [u8], offset: u64, identity: bool) {
    if let Some(at) = crc_at(page) {
        let crc = page_crc(page, at, offset, identity);
        page[at..at + 4].copy_from_slice(&crc.to_le_bytes());
    }
}

/// Checks a whole page read from the file at offset `offset`: a tree or
/// overflow page whose checksum holds.
pub(crate) fn check(page: &[u8], offset: u64, identity: bool) -> Result<()> {
    if page.len() != NODE_BYTES {
        return Err(corrupt("keyed page length"));
    }
    let at = crc_at(page).ok_or(corrupt("keyed page kind"))?;
    let stored = u32::from_le_bytes(page[at..at + 4].try_into().expect("four"));
    if stored != page_crc(page, at, offset, identity) {
        return Err(corrupt("keyed page checksum"));
    }
    Ok(())
}
pub(crate) const OVERFLOW_DATA: u64 = (NODE_BYTES - OVERFLOW_AT) as u64;
/// Bytes compared per step.
const CHUNK: usize = 512;

/// Bytes of a record of `total` bytes its leaf cell holds.
pub(crate) const fn local_len(total: u64) -> u64 {
    if total <= MAX_LOCAL {
        return total;
    }
    let local = MIN_LOCAL + (total - MIN_LOCAL) % OVERFLOW_DATA;
    if local <= MAX_LOCAL { local } else { MIN_LOCAL }
}

/// Bytes of a separator of `len` bytes its interior cell holds.
pub(crate) const fn sep_local_len(len: u64) -> u64 {
    if len <= SEP_LOCAL { len } else { SEP_LOCAL }
}

/// Where a key's bytes are: the cell's `local` record bytes at file offset
/// `at`, then the overflow chain from `overflow`, whose pages' stamps are
/// held to `bound`, the bound of the page the cell is in
/// ([`identity::bound`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyLoc {
    pub at: u64,
    pub local: u64,
    pub len: u64,
    pub overflow: u64,
    pub bound: u64,
}

/// A key to compare: key bytes in memory, where a cell
/// keeps it, or a cell held in memory.
#[derive(Clone, Copy, Debug)]
pub(crate) enum KeySrc<'a> {
    Parts(&'a [u8]),
    Loc(KeyLoc),
    Held {
        local: &'a [u8],
        len: u64,
        overflow: u64,
        bound: u64,
    },
}

impl KeySrc<'_> {
    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Parts(key) => key.len() as u64,
            Self::Loc(loc) => loc.len,
            Self::Held { len, .. } => *len,
        }
    }

    /// Reads key bytes `[from, from + buf.len())`.
    pub(crate) fn read(&self, ctx: &mut Ctx<'_>, from: u64, buf: &mut [u8]) -> Result<()> {
        if from + buf.len() as u64 > self.len() {
            return Err(corrupt("keyed key range"));
        }
        match self {
            Self::Parts(key) => {
                let start = crate::width::index(from)?;
                buf.copy_from_slice(&key[start..start + buf.len()]);
                Ok(())
            }
            Self::Loc(loc) => read_record(ctx, loc, from, buf),
            Self::Held {
                local,
                overflow,
                bound,
                ..
            } => {
                let start = crate::width::index(from)?;
                let n = local.len().saturating_sub(start).min(buf.len());
                if n > 0 {
                    buf[..n].copy_from_slice(&local[start..start + n]);
                }
                if n < buf.len() {
                    let at = (start + n - local.len()) as u64;
                    read_overflow(ctx, *overflow, *bound, at, &mut buf[n..])?;
                }
                Ok(())
            }
        }
    }
}

impl<'a> KeySrc<'a> {
    /// The whole key, when it is all in memory.
    fn whole(&self) -> Option<&'a [u8]> {
        match *self {
            Self::Parts(key) => Some(key),
            Self::Held { local, len, .. } => local.get(..crate::width::index(len).ok()?),
            Self::Loc(_) => None,
        }
    }
}

/// Compares two keys byte by byte, streaming what is not in memory.
pub(crate) fn compare(ctx: &mut Ctx<'_>, a: &KeySrc<'_>, b: &KeySrc<'_>) -> Result<Ordering> {
    if let (Some(a), Some(b)) = (a.whole(), b.whole()) {
        return Ok(a.cmp(b));
    }
    let common = a.len().min(b.len());
    let mut at = 0u64;
    let mut left = [0u8; CHUNK];
    let mut right = [0u8; CHUNK];
    while at < common {
        let n = crate::width::bounded(common - at, CHUNK);
        a.read(ctx, at, &mut left[..n])?;
        b.read(ctx, at, &mut right[..n])?;
        match left[..n].cmp(&right[..n]) {
            Ordering::Equal => at += n as u64,
            other => return Ok(other),
        }
    }
    Ok(a.len().cmp(&b.len()))
}

/// The length of the common prefix of two keys.
pub(crate) fn common_prefix(ctx: &mut Ctx<'_>, a: &KeySrc<'_>, b: &KeySrc<'_>) -> Result<u64> {
    if let (Some(a), Some(b)) = (a.whole(), b.whole()) {
        return Ok(a.iter().zip(b).take_while(|(x, y)| x == y).count() as u64);
    }
    let common = a.len().min(b.len());
    let mut at = 0u64;
    let mut left = [0u8; CHUNK];
    let mut right = [0u8; CHUNK];
    while at < common {
        let n = crate::width::bounded(common - at, CHUNK);
        a.read(ctx, at, &mut left[..n])?;
        b.read(ctx, at, &mut right[..n])?;
        let same = left[..n]
            .iter()
            .zip(&right[..n])
            .take_while(|(x, y)| x == y)
            .count();
        at += same as u64;
        if same < n {
            break;
        }
    }
    Ok(at)
}

/// Reads record bytes `[from, from + buf.len())` of the cell `loc`
/// describes: its `local` bytes, then its overflow chain.
pub(crate) fn read_record(
    ctx: &mut Ctx<'_>,
    loc: &KeyLoc,
    from: u64,
    buf: &mut [u8],
) -> Result<()> {
    let mut done = 0usize;
    if from < loc.local {
        let n = crate::width::bounded(loc.local - from, buf.len());
        ctx.read(loc.at + from, &mut buf[..n])?;
        done = n;
    }
    if done < buf.len() {
        let at = from + done as u64 - loc.local;
        read_overflow(ctx, loc.overflow, loc.bound, at, &mut buf[done..])?;
    }
    Ok(())
}

/// An overflow page's header, read with its link in one read: its used
/// bytes and the next page, once its stamp is checked against `bound`.
fn overflow_header(ctx: &mut Ctx<'_>, page: u64, bound: u64) -> Result<(u64, u64)> {
    if page == NO_PAGE {
        return Err(corrupt("keyed overflow chain"));
    }
    let mut header = [0u8; OVERFLOW_AT];
    ctx.read(page, &mut header)?;
    identity::check_stamp(&header, bound)?;
    overflow_fields(&header[16..])
}

/// An overflow page's used bytes and next page, from its header (the
/// bytes after its link).
fn overflow_fields(header: &[u8]) -> Result<(u64, u64)> {
    let used = u64::from(u16::from_le_bytes([header[4], header[5]]));
    if &header[..4] != OVERFLOW_MAGIC || used == 0 || used > OVERFLOW_DATA {
        return Err(corrupt("keyed overflow page"));
    }
    Ok((
        used,
        u64::from_le_bytes(header[8..16].try_into().expect("eight")),
    ))
}

/// Record bytes a chain is followed for without asking the file's length.
const UNMEASURED_CHAIN: u64 = 1 << 20;

/// Refuses a record length the file cannot hold. A length within
/// [`UNMEASURED_CHAIN`] is not measured against the file: the walks it
/// bounds are short either way.
pub(crate) fn check_record_len(source: &dyn TileSource, len: u64) -> Result<()> {
    if len > UNMEASURED_CHAIN && len > source.len()? {
        return Err(corrupt("keyed record length"));
    }
    Ok(())
}

/// Pages the overflow chain of `bytes` record bytes has.
pub(crate) const fn chain_pages(bytes: u64) -> u64 {
    bytes.div_ceil(OVERFLOW_DATA)
}

/// Reads bytes `[from, from + buf.len())` of the overflow chain from
/// `head`, whose pages' stamps are held to `bound`. Every page but the last
/// is full, which is checked: with the range held to the file's length, a
/// chain that loops ends in an error after as many pages as the range has.
/// A page holding wanted bytes is read whole, so the view checks it as it
/// does tree pages.
pub(crate) fn read_overflow(
    ctx: &mut Ctx<'_>,
    head: u64,
    bound: u64,
    from: u64,
    buf: &mut [u8],
) -> Result<()> {
    let mut held = [0u8; NODE_BYTES];
    Chain::new(head, bound, false).read(ctx, from, buf, &mut held)
}

/// A walk along an overflow chain that keeps its place, so ranges read one
/// after another read each page of the chain once.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Chain {
    /// The page the walk stands on.
    page: u64,
    /// Chain bytes in the pages before it, all of them full.
    skipped: u64,
    /// What every page's stamp is held to: the bound of the page whose
    /// cell heads the chain.
    bound: u64,
    /// Whether a page before the wanted bytes is read whole, so the view
    /// checks it too, rather than passed by its header: a damaged link in
    /// a page passed by its header is followed unchecked.
    whole: bool,
    /// Whether the caller's page buffer holds the page the walk stands on.
    held: bool,
}

impl Chain {
    pub(crate) const fn new(head: u64, bound: u64, whole: bool) -> Self {
        Self {
            page: head,
            skipped: 0,
            bound,
            whole,
            held: false,
        }
    }

    /// Reads chain bytes `[from, from + buf.len())`, where `from` is not
    /// before the page the walk stands on: the first read of a walk starts
    /// anywhere, a later one at or past the end of the one before. `held`
    /// is the walk's page buffer, the same one at every read: it keeps the
    /// page a range ended inside for the range that follows. See
    /// [`read_overflow`] for what is checked and what bounds the walk.
    pub(crate) fn read(
        &mut self,
        ctx: &mut Ctx<'_>,
        from: u64,
        buf: &mut [u8],
        held: &mut [u8; NODE_BYTES],
    ) -> Result<()> {
        let end = from
            .checked_add(buf.len() as u64)
            .ok_or(corrupt("keyed overflow chain"))?;
        check_record_len(ctx.source, end)?;
        if from < self.skipped {
            return Err(corrupt("keyed overflow chain"));
        }
        let mut done = 0usize;
        let bytes = held;
        // Each turn but the last passes one full page of the range: at
        // most `chain_pages(end)` turns, over every read of the walk.
        while done < buf.len() {
            let at = from + done as u64;
            let (used, next) = if self.whole || at < self.skipped + OVERFLOW_DATA {
                if self.page == NO_PAGE {
                    return Err(corrupt("keyed overflow chain"));
                }
                if !self.held {
                    ctx.read(self.page, bytes)?;
                    identity::check_stamp(&bytes[..], self.bound)?;
                    self.held = true;
                }
                let (used, next) = overflow_fields(&bytes[16..OVERFLOW_AT])?;
                if at < self.skipped + used {
                    let within = crate::width::index(at - self.skipped)?;
                    let n = crate::width::bounded(used - (at - self.skipped), buf.len() - done);
                    buf[done..done + n]
                        .copy_from_slice(&bytes[OVERFLOW_AT + within..OVERFLOW_AT + within + n]);
                    done += n;
                }
                if done == buf.len() && (used != OVERFLOW_DATA || end < self.skipped + used) {
                    // The walk stays on this page: the next range may
                    // start inside it.
                    return Ok(());
                }
                (used, next)
            } else {
                // Every page but the last is full: skip it by its header.
                overflow_header(ctx, self.page, self.bound)?
            };
            if used != OVERFLOW_DATA {
                return Err(corrupt("keyed overflow chain"));
            }
            self.skipped += used;
            self.page = next;
            self.held = false;
        }
        Ok(())
    }
}

/// What a read of a value in parts calls with each part: the value's
/// length, the part's offset in the value and its bytes; `false` stops the
/// read.
pub(crate) type Part<'v> = dyn FnMut(u64, u64, &[u8]) -> Result<bool> + 'v;

/// Passes the value bytes from offset `from` of the record `body` describes
/// (a cell of the leaf held in `page` at file offset `at`) to `visit`, a
/// part of `buf.len()` bytes at a time (the last one shorter), each read
/// into `buf`. What the cell keeps comes from the page, the rest from its
/// overflow chain, walked once: every page up to the last part taken is
/// read whole, the pages before `from` too, so the view checks each link
/// the walk follows, and no page past what `visit` takes is read. An empty
/// `buf`, or a `from` at or past the value's end, reads nothing.
///
/// The record's length is held to the file's ([`check_record_len`]), which
/// bounds the walk as it does [`read_overflow`]'s.
pub(crate) fn value_parts(
    ctx: &mut Ctx<'_>,
    page: &[u8],
    at: u64,
    body: &Body,
    from: u64,
    buf: &mut [u8],
    visit: &mut Part<'_>,
) -> Result<()> {
    let total = body
        .key
        .len
        .checked_add(body.value_len)
        .ok_or(corrupt("keyed tree cell"))?;
    check_record_len(ctx.source, total)?;
    let start = crate::width::index(body.key.at - at)?;
    let local = crate::width::index(body.key.local.min(total))?;
    let local = page
        .get(start..start + local)
        .ok_or(corrupt("keyed tree cell"))?;
    let mut chain = Chain::new(body.key.overflow, body.key.bound, true);
    let mut held = [0u8; NODE_BYTES];
    let mut offset = from;
    while offset < body.value_len && !buf.is_empty() {
        let n = crate::width::bounded(body.value_len - offset, buf.len());
        let part = &mut buf[..n];
        // Where the part starts in the record: the key comes first.
        let record_at = body.key.len + offset;
        let mut done = 0usize;
        if record_at < local.len() as u64 {
            let held = &local[crate::width::index(record_at)?..];
            done = held.len().min(n);
            part[..done].copy_from_slice(&held[..done]);
        }
        if done < n {
            let chain_at = record_at + done as u64 - local.len() as u64;
            chain.read(ctx, chain_at, &mut part[done..], &mut held)?;
        }
        if !visit(body.value_len, offset, part)? {
            break;
        }
        offset += n as u64;
    }
    Ok(())
}

/// The record a read of a value in parts is for: a key of a block type,
/// and the longest value the read accepts.
#[derive(Clone, Copy)]
pub(crate) struct ValueOf<'a> {
    pub(crate) block_id: u32,
    pub(crate) key: &'a [u8],
    pub(crate) max_payload: u64,
}

/// Finds `of.key` in the tree with root `root` and passes its value from
/// offset `from` to `visit` in parts through `buf` ([`value_parts`]).
/// Returns the value's length, `None` when the key has no record. A value
/// longer than `of.max_payload` is refused before any part is read.
pub(crate) fn find_value_parts(
    ctx: &mut Ctx<'_>,
    root: (u64, u64),
    of: ValueOf<'_>,
    from: u64,
    buf: &mut [u8],
    visit: &mut Part<'_>,
) -> Result<Option<u64>> {
    let mut page = [0u8; NODE_BYTES];
    let (path, found) = find(ctx, root, &KeySrc::Parts(of.key), &mut page)?;
    let Some(body) = found else {
        return Ok(None);
    };
    if body.value_len > of.max_payload {
        return Err(crate::Error::LimitExceeded {
            resource: "keyed record payload",
            actual: body.value_len,
            limit: of.max_payload,
        });
    }
    // The leaf is still in `page`: what the cell keeps comes from it.
    value_parts(ctx, &page, path.pages[0], &body, from, buf, visit)?;
    Ok(Some(body.value_len))
}

// ---- cells ----

/// A cell as read: a leaf's record or an interior page's child and
/// separator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Body {
    pub child: u64,
    pub key: KeyLoc,
    pub value_len: u64,
}

impl Body {
    pub(crate) const fn overflowed(&self) -> bool {
        self.key.overflow != NO_PAGE
    }
}

/// Parses a cell of `len` bytes at file offset `at` whose bytes are `cell`,
/// in a page whose bound is `bound` ([`identity::bound`]).
pub(crate) fn parse(cell: &[u8], at: u64, bound: u64, interior: bool) -> Result<Body> {
    let bad = || corrupt("keyed tree cell");
    let len = cell.len();
    let mut pos = 0usize;
    let mut child = 0u64;
    if interior {
        child = u64::from_le_bytes(cell.get(..8).ok_or_else(bad)?.try_into().expect("eight"));
        pos = 8;
    }
    let flags = *cell.get(pos).ok_or_else(bad)?;
    pos += 1;
    let (key_len, n) = node::read_varint(cell.get(pos..).ok_or_else(bad)?)?;
    pos += n;
    let mut value_len = 0u64;
    if !interior {
        let (value, n) = node::read_varint(cell.get(pos..).ok_or_else(bad)?)?;
        pos += n;
        value_len = value;
    }
    let total = key_len.checked_add(value_len).ok_or_else(bad)?;
    let local = if interior {
        sep_local_len(key_len)
    } else {
        local_len(total)
    };
    let overflowed = local < total;
    if flags & !FLAG_OVERFLOW != 0 || (flags & FLAG_OVERFLOW != 0) != overflowed {
        return Err(bad());
    }
    let local_bytes = crate::width::index(local)?;
    let end = pos + local_bytes + if overflowed { 8 } else { 0 };
    if end != len {
        return Err(bad());
    }
    let overflow = if overflowed {
        let page = u64::from_le_bytes(cell[end - 8..end].try_into().expect("eight"));
        if page == NO_PAGE {
            return Err(bad());
        }
        page
    } else {
        NO_PAGE
    };
    Ok(Body {
        child,
        key: KeyLoc {
            at: at + pos as u64,
            local,
            len: key_len,
            overflow,
            bound,
        },
        value_len,
    })
}

/// Cell `index` of a page held in memory at file offset `at`.
pub(crate) fn held_body(page: &[u8], at: u64, index: usize, interior: bool) -> Result<Body> {
    let (offset, len) = node::entry(page, index)?;
    let bound = identity::bound(&page[..identity::LINK_BYTES]);
    parse(
        &page[offset..offset + len],
        at + offset as u64,
        bound,
        interior,
    )
}

/// The key of cell `index` of a page held in memory, when the cell keeps
/// it whole (no overflow); `None` sends the caller to [`held_body`], which
/// checks the cell.
fn inline_key(page: &[u8], index: usize, interior: bool) -> Option<&[u8]> {
    let (offset, len) = node::entry(page, index).ok()?;
    let cell = page.get(offset..offset + len)?;
    let mut pos = if interior { 8 } else { 0 };
    if *cell.get(pos)? != 0 {
        return None;
    }
    pos += 1;
    let (key_len, n) = node::read_varint(cell.get(pos..)?).ok()?;
    pos += n;
    if !interior {
        pos += node::read_varint(cell.get(pos..)?).ok()?.1;
    }
    cell.get(pos..pos + usize::try_from(key_len).ok()?)
}

/// Searches a page held in memory (at file offset `at`) for `key`:
/// `(index, found)` as [`node::search_entries`] gives them.
pub(crate) fn search_held(
    ctx: &mut Ctx<'_>,
    page: &[u8],
    at: u64,
    key: &KeySrc<'_>,
    interior: bool,
) -> Result<(usize, bool)> {
    let count = node::count(page);
    node::search_entries(count, &mut |index| {
        if interior && index == 0 {
            // The first child has no lower bound.
            return Ok(Ordering::Less);
        }
        // A cell with no overflow keeps its key whole right after its
        // lengths: compare it in place without parsing the rest.
        if let Some(wanted) = key.whole()
            && let Some(stored) = inline_key(page, index, interior)
        {
            return Ok(stored.cmp(wanted));
        }
        let body = held_body(page, at, index, interior)?;
        let start = crate::width::index(body.key.at - at)?;
        let local = crate::width::index(body.key.local.min(body.key.len))?;
        let held = KeySrc::Held {
            local: &page[start..start + local],
            len: body.key.len,
            overflow: body.key.overflow,
            bound: body.key.bound,
        };
        compare(ctx, &held, key)
    })
}

// ---- paths ----

/// The pages from the root to a key's leaf: `pages[level]`, the entry taken
/// at each interior level, and `index[0]`, the key's entry or insertion
/// point in the leaf. `bound` is what the identity of the next page entered
/// is held to: the bound of the last interior page entered
/// ([`identity::check_tree`]), [`UNCHECKED`] before the root.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Path {
    pub pages: [u64; MAX_HEIGHT],
    pub index: [usize; MAX_HEIGHT],
    pub counts: [usize; MAX_HEIGHT],
    pub height: usize,
    pub found: bool,
    pub bound: u64,
}

impl Path {
    pub(crate) fn new(height: usize) -> Self {
        Self {
            pages: [0; MAX_HEIGHT],
            index: [0; MAX_HEIGHT],
            counts: [0; MAX_HEIGHT],
            height,
            found: false,
            bound: UNCHECKED,
        }
    }
}

/// Finds `key` in the tree with root `root` (`(page, height)`), reading
/// each page of the path whole into `page` (a page-sized buffer). Returns
/// the path and, when found, the leaf cell.
pub(crate) fn find(
    ctx: &mut Ctx<'_>,
    root: (u64, u64),
    key: &KeySrc<'_>,
    page: &mut [u8],
) -> Result<(Path, Option<Body>)> {
    let height = crate::width::index(root.1)?;
    if root.0 == NO_PAGE || height == 0 || height > MAX_HEIGHT {
        return Err(corrupt("keyed tree root"));
    }
    let page = page
        .get_mut(..NODE_BYTES)
        .ok_or(corrupt("keyed tree page buffer"))?;
    let mut path = Path::new(height);
    let mut at = root.0;
    for level in (0..height).rev() {
        ctx.read(at, page)?;
        let found = step(ctx, page, at, key, level, &mut path)?;
        if level == 0 {
            return Ok((path, found));
        }
        at = path.pages[level - 1];
    }
    Ok((path, None))
}

/// One level of a search: checks the page held in `page` (at file offset
/// `at`, at `level` of `path`; its identity against `path.bound`), records
/// it, and returns the leaf cell found (level 0), or puts the child to
/// follow in `path.pages[level - 1]` and the page's bound in `path.bound`.
pub(crate) fn step(
    ctx: &mut Ctx<'_>,
    page: &[u8],
    at: u64,
    key: &KeySrc<'_>,
    level: usize,
    path: &mut Path,
) -> Result<Option<Body>> {
    let kind = node::kind(page)?;
    let interior = level > 0;
    let count = node::count(page);
    if (kind == node::Kind::Interior) != interior || (interior && count == 0) {
        return Err(corrupt("keyed tree page"));
    }
    let bound = identity::check_tree(page, path.bound, ctx.identity)?;
    path.pages[level] = at;
    path.counts[level] = count;
    let (index, found) = search_held(ctx, page, at, key, interior)?;
    if interior {
        let child = if found { index } else { index - 1 };
        path.index[level] = child;
        let next = held_body(page, at, child, true)?.child;
        if next == NO_PAGE {
            return Err(corrupt("keyed tree child"));
        }
        path.pages[level - 1] = next;
        path.bound = bound;
        return Ok(None);
    }
    path.index[0] = index;
    path.found = found;
    if found {
        return Ok(Some(held_body(page, at, index, false)?));
    }
    Ok(None)
}

/// Reads the value of the record `body` describes into `out`, which must be
/// its length.
pub(crate) fn read_value(ctx: &mut Ctx<'_>, body: &Body, out: &mut [u8]) -> Result<()> {
    if out.len() as u64 != body.value_len {
        return Err(corrupt("keyed record length"));
    }
    read_record(ctx, &body.key, body.key.len, out)
}

// ---- range scans ----

/// What a scan calls with each record: its leaf page, the page's file
/// offset and the record's cell; `false` stops the scan.
pub(crate) type Visit<'v> = dyn FnMut(&mut Ctx<'_>, &[u8], u64, &Body) -> Result<bool> + 'v;

/// Where a scan stands: the path to its leaf and the next entry there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cursor {
    path: Path,
}

/// Positions a scan of the tree with root `root` at the first key at or
/// past `from` (past it when `inclusive` is false), or at the first key.
pub(crate) fn seek(
    ctx: &mut Ctx<'_>,
    root: (u64, u64),
    from: Option<(&[u8], bool)>,
    page: &mut [u8],
) -> Result<Cursor> {
    let height = crate::width::index(root.1)?;
    if root.0 == NO_PAGE || height == 0 || height > MAX_HEIGHT {
        return Err(corrupt("keyed tree root"));
    }
    let page = page
        .get_mut(..NODE_BYTES)
        .ok_or(corrupt("keyed tree page buffer"))?;
    let mut path = Path::new(height);
    let mut at = root.0;
    for level in (0..height).rev() {
        ctx.read(at, page)?;
        match from {
            Some((key, _)) => {
                step(ctx, page, at, &KeySrc::Parts(key), level, &mut path)?;
            }
            None => leftmost(page, at, level, &mut path, ctx.identity)?,
        }
        if level == 0 {
            break;
        }
        at = path.pages[level - 1];
    }
    if let Some((_, false)) = from
        && path.found
    {
        path.index[0] += 1;
    }
    Ok(Cursor { path })
}

/// Records the page held in `page` at `level` of `path`, its identity
/// checked against `path.bound` as [`step`] does, and takes its first entry.
fn leftmost(page: &[u8], at: u64, level: usize, path: &mut Path, identity: bool) -> Result<()> {
    let kind = node::kind(page)?;
    let interior = level > 0;
    let count = node::count(page);
    if (kind == node::Kind::Interior) != interior || (interior && count == 0) {
        return Err(corrupt("keyed tree page"));
    }
    let bound = identity::check_tree(page, path.bound, identity)?;
    path.pages[level] = at;
    path.counts[level] = count;
    path.index[level] = 0;
    if interior {
        let child = held_body(page, at, 0, true)?.child;
        if child == NO_PAGE {
            return Err(corrupt("keyed tree child"));
        }
        path.pages[level - 1] = child;
        path.bound = bound;
    }
    Ok(())
}

/// Visits records in key order from `cursor`, each as its leaf page (held
/// in `page`, at file offset `at`) and cell, until `visit` returns `false`
/// or the tree ends. Pages are read one at a time into `page`.
pub(crate) fn scan(
    ctx: &mut Ctx<'_>,
    mut cursor: Cursor,
    page: &mut [u8],
    visit: &mut Visit<'_>,
) -> Result<()> {
    let page = page
        .get_mut(..NODE_BYTES)
        .ok_or(corrupt("keyed tree page buffer"))?;
    let path = &mut cursor.path;
    let height = path.height;
    let mut at = path.pages[0];
    // A tree has each leaf once and no more leaves than the file has pages:
    // pages that point at themselves or at each other end here.
    let mut fuel = scan_fuel(ctx.source.len()?);
    ctx.read(at, page)?;
    leaf_check(page, path, ctx.identity)?;
    loop {
        take_leaf(&mut fuel).ok_or(corrupt("keyed tree page"))?;
        while path.index[0] < node::count(page) {
            let body = held_body(page, at, path.index[0], false)?;
            if !visit(ctx, page, at, &body)? {
                return Ok(());
            }
            path.index[0] += 1;
        }
        // The next leaf: up to the lowest level with an entry to the
        // right, then down its leftmost edge.
        let Some(mut level) = (1..height).find(|&level| path.index[level] + 1 < path.counts[level])
        else {
            return Ok(());
        };
        path.index[level] += 1;
        loop {
            let parent = path.pages[level];
            ctx.read(parent, page)?;
            if node::kind(page)? != node::Kind::Interior || node::count(page) != path.counts[level]
            {
                return Err(corrupt("keyed tree page"));
            }
            // The parent was checked when the scan entered it: its bound
            // holds the child.
            path.bound = identity::check_tree(page, UNCHECKED, ctx.identity)?;
            let child = held_body(page, parent, path.index[level], true)?.child;
            if child == NO_PAGE {
                return Err(corrupt("keyed tree child"));
            }
            level -= 1;
            ctx.read(child, page)?;
            leftmost(page, child, level, path, ctx.identity)?;
            if level == 0 {
                break;
            }
        }
        at = path.pages[0];
        leaf_check(page, path, ctx.identity)?;
    }
}

/// Leaves a scan of a file of `len` bytes may enter.
pub(crate) const fn scan_fuel(len: u64) -> u64 {
    len / NODE_BYTES as u64
}

/// Charges one leaf to a scan; `None` when the fuel is spent, which a scan
/// reports as a damaged tree.
pub(crate) fn take_leaf(fuel: &mut u64) -> Option<()> {
    *fuel = fuel.checked_sub(1)?;
    Some(())
}

fn leaf_check(page: &[u8], path: &Path, identity: bool) -> Result<()> {
    if node::kind(page)? != node::Kind::Leaf || path.index[0] > node::count(page) {
        return Err(corrupt("keyed tree page"));
    }
    identity::check_tree(page, path.bound, identity)?;
    Ok(())
}

/// Reads record bytes `[from, from + buf.len())` of the cell `body` of the
/// page held in `page` at file offset `at`: what the cell keeps from the
/// page, the rest from its overflow chain.
pub(crate) fn read_held(
    ctx: &mut Ctx<'_>,
    page: &[u8],
    at: u64,
    body: &Body,
    from: u64,
    buf: &mut [u8],
) -> Result<()> {
    let start = crate::width::index(body.key.at - at)?;
    let local = crate::width::index(body.key.local.min(body.key.len + body.value_len))?;
    let held = KeySrc::Held {
        local: page
            .get(start..start + local)
            .ok_or(corrupt("keyed tree cell"))?,
        len: body.key.len + body.value_len,
        overflow: body.key.overflow,
        bound: body.key.bound,
    };
    held.read(ctx, from, buf)
}

#[cfg(test)]
mod hostile {
    //! Pages no writer wrote, with checksums that hold: every walk over
    //! them ends, in an error where the pages make no tree.

    use super::*;
    use crate::matrix_tiles::RecordKind;
    use crate::matrix_tiles::store::TileStore;
    use crate::matrix_tiles::store::memory::MemStore;

    /// The file as it is, with no ring over it.
    struct Plain;

    impl super::super::lookup::View for Plain {
        fn read(&mut self, source: &dyn TileSource, at: u64, buf: &mut [u8]) -> Result<()> {
            source.read_at(at, buf)
        }
    }

    const PAGE: u64 = NODE_BYTES as u64;

    /// A store with `pages` zeroed pages, and the offset of the first.
    fn pages(pages: u64) -> (MemStore, u64) {
        let mut store = MemStore::new();
        let base = store
            .append_zeroed(RecordKind::KeyedMeta, &[], pages * PAGE)
            .unwrap();
        (store, base)
    }

    fn put_overflow(store: &mut MemStore, at: u64, used: u64, next: u64) {
        let mut page = [0u8; NODE_BYTES];
        page[16..20].copy_from_slice(OVERFLOW_MAGIC);
        page[20..22].copy_from_slice(&u16::try_from(used).unwrap().to_le_bytes());
        page[24..32].copy_from_slice(&next.to_le_bytes());
        seal(&mut page, at, false);
        store.write_at(at, &page).unwrap();
    }

    /// A tree page of `kind` whose `count` cells all name `child`.
    fn put_node(store: &mut MemStore, at: u64, kind: node::Kind, count: usize, child: u64) {
        let mut page = [0u8; NODE_BYTES];
        let mut scratch = [0u8; NODE_BYTES];
        node::init(&mut page, kind);
        for index in 0..count {
            let mut cell = [0u8; 11];
            cell[..8].copy_from_slice(&child.to_le_bytes());
            cell[9] = 1;
            cell[10] = u8::try_from(index).unwrap();
            assert!(node::insert(&mut page, index, &cell, &mut scratch).unwrap());
        }
        seal(&mut page, at, false);
        store.write_at(at, &page).unwrap();
    }

    #[test]
    fn an_overflow_chain_that_loops_ends_in_an_error() {
        let (mut store, base) = pages(4);
        put_overflow(&mut store, base, OVERFLOW_DATA, base);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        // A range the file holds is read, round the loop, and ends.
        let mut short = vec![0u8; 3 * NODE_BYTES];
        read_overflow(&mut ctx, base, UNCHECKED, 0, &mut short).unwrap();
        // A range longer than the file is refused before a page is read.
        let mut long = vec![0u8; 2 << 20];
        assert!(read_overflow(&mut ctx, base, UNCHECKED, 0, &mut long).is_err());
        assert!(read_overflow(&mut ctx, base, UNCHECKED, u64::MAX - 8, &mut short).is_err());
        assert!(read_overflow(&mut ctx, base, UNCHECKED, 1 << 40, &mut short[..16]).is_err());
    }

    #[test]
    fn a_short_page_inside_an_overflow_chain_is_refused() {
        let (mut store, base) = pages(4);
        put_overflow(&mut store, base, 100, base);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let mut buf = vec![0u8; 100];
        read_overflow(&mut ctx, base, UNCHECKED, 0, &mut buf).unwrap();
        let mut more = vec![0u8; 101];
        assert!(read_overflow(&mut ctx, base, UNCHECKED, 0, &mut more).is_err());
        assert!(read_overflow(&mut ctx, base, UNCHECKED, 5000, &mut buf).is_err());
    }

    /// A leaf cell at `at` whose record of `value_len` bytes (no key)
    /// keeps `local` bytes of zeroes in the page returned and the rest in
    /// the chain from `overflow`.
    fn held_cell(at: u64, local: usize, value_len: u64, overflow: u64) -> ([u8; NODE_BYTES], Body) {
        let body = Body {
            child: 0,
            key: KeyLoc {
                at: at + 64,
                local: local as u64,
                len: 0,
                overflow,
                bound: UNCHECKED,
            },
            value_len,
        };
        ([0u8; NODE_BYTES], body)
    }

    /// A value read in parts walks its chain once, whatever the parts: a
    /// walk resumed inside a page, at a page's end and past a page.
    #[test]
    fn a_chain_walk_keeps_its_place_between_reads() {
        let (mut store, base) = pages(4);
        for index in 0..3u64 {
            let at = base + index * PAGE;
            let (used, next) = if index == 2 {
                (500, NO_PAGE)
            } else {
                (OVERFLOW_DATA, at + PAGE)
            };
            put_overflow(&mut store, at, used, next);
            let fill = [u8::try_from(index + 1).unwrap(); NODE_BYTES - OVERFLOW_AT];
            store
                .write_at(at + OVERFLOW_AT as u64, &fill[..used as usize])
                .unwrap();
            let mut page = [0u8; NODE_BYTES];
            store.read_at(at, &mut page).unwrap();
            seal(&mut page, at, false);
            store.write_at(at, &page).unwrap();
        }
        let total = 2 * OVERFLOW_DATA + 500;
        let expected: Vec<u8> = (0..total)
            .map(|at| u8::try_from(at / OVERFLOW_DATA + 1).unwrap())
            .collect();
        let data = OVERFLOW_DATA as usize;
        for step in [1, 7, data - 1, data, data + 1, 2 * data, 3 * data] {
            for start in [0, 1, data - 1, data, data + 1, 2 * data + 499] {
                let mut view = Plain;
                let mut ctx = Ctx::new(&mut view, &store, false);
                let mut chain = Chain::new(base, UNCHECKED, true);
                let mut held = [0u8; NODE_BYTES];
                let mut at = start;
                let mut buf = vec![0u8; step];
                while at < expected.len() {
                    let n = step.min(expected.len() - at);
                    chain
                        .read(&mut ctx, at as u64, &mut buf[..n], &mut held)
                        .unwrap();
                    assert!(
                        buf[..n] == expected[at..at + n],
                        "{start} by {step} at {at}"
                    );
                    at += n;
                }
                // Past the chain's end, and back before the walk's place.
                assert!(
                    chain
                        .read(&mut ctx, total, &mut buf[..1], &mut held)
                        .is_err()
                );
                if start >= data && step >= data {
                    assert!(chain.read(&mut ctx, 0, &mut buf[..1], &mut held).is_err());
                }
            }
        }
        // The same bytes as a value in parts, from the cell that heads it.
        let (page, body) = held_cell(base, 0, total, base);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let mut out = Vec::new();
        let mut buf = [0u8; 1000];
        value_parts(
            &mut ctx,
            &page,
            base,
            &body,
            5,
            &mut buf,
            &mut |len, at, part| {
                assert_eq!((len, at), (total, 5 + out.len() as u64));
                out.extend_from_slice(part);
                Ok(true)
            },
        )
        .unwrap();
        assert!(out == expected[5..]);
    }

    /// A value read in parts over a chain that loops, or whose pages end
    /// before the value does, ends in an error: after no more pages than
    /// the value has, and also when the damage is in a page before the
    /// part asked for.
    #[test]
    fn a_value_in_parts_over_a_damaged_chain_ends_in_an_error() {
        let (mut store, base) = pages(4);
        put_overflow(&mut store, base, OVERFLOW_DATA, base);
        let mut buf = [0u8; 3000];
        let mut read = |store: &MemStore, value_len: u64, from: u64| -> Result<u64> {
            let (page, body) = held_cell(base, 0, value_len, base);
            let mut view = Plain;
            let mut ctx = Ctx::new(&mut view, store, false);
            let mut parts = 0u64;
            value_parts(
                &mut ctx,
                &page,
                base,
                &body,
                from,
                &mut buf,
                &mut |_, _, _| {
                    parts += 1;
                    Ok(true)
                },
            )?;
            Ok(parts)
        };
        // A loop is as many full pages as the value asks for, while the
        // file could hold the value.
        assert_eq!(read(&store, 2 * OVERFLOW_DATA, 0).unwrap(), 3);
        assert!(read(&store, 2 << 20, 0).is_err());
        assert!(read(&store, 2 << 20, (2 << 20) - 1).is_err());
        assert!(read(&store, u64::MAX, u64::MAX - 1).is_err());
        // A page that is not full before the value's end, read or passed.
        put_overflow(&mut store, base, 100, base + PAGE);
        put_overflow(&mut store, base + PAGE, OVERFLOW_DATA, NO_PAGE);
        assert_eq!(read(&store, 100, 0).unwrap(), 1);
        assert!(read(&store, 101, 0).is_err());
        assert!(read(&store, 5000, 4500).is_err());
        // A chain that ends before the value does.
        put_overflow(&mut store, base, OVERFLOW_DATA, NO_PAGE);
        assert!(read(&store, OVERFLOW_DATA + 1, 0).is_err());
        assert!(read(&store, OVERFLOW_DATA + 1, OVERFLOW_DATA).is_err());
        // A page before the part whose checksum does not hold is refused
        // by a view that checks whole pages, as the handles' views do.
        put_overflow(&mut store, base, OVERFLOW_DATA, base + PAGE);
        let mut damaged = [0u8; 1];
        store.read_at(base + 2000, &mut damaged).unwrap();
        store.write_at(base + 2000, &[damaged[0] ^ 1]).unwrap();
        struct Checked;
        impl super::super::lookup::View for Checked {
            fn read(&mut self, source: &dyn TileSource, at: u64, buf: &mut [u8]) -> Result<()> {
                source.read_at(at, buf)?;
                if buf.len() == NODE_BYTES {
                    check(buf, at, false)?;
                }
                Ok(())
            }
        }
        let (page, body) = held_cell(base, 0, OVERFLOW_DATA + 10, base);
        let mut view = Checked;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let last = value_parts(
            &mut ctx,
            &page,
            base,
            &body,
            OVERFLOW_DATA,
            &mut buf,
            &mut |_, _, _| Ok(true),
        );
        assert!(last.is_err());
    }

    /// Interior pages that share one child make a "tree" with far more
    /// leaves than the file has pages; each leaf is empty, so the visitor
    /// is never asked whether to stop.
    #[test]
    fn a_scan_of_pages_that_share_children_ends_in_an_error() {
        let (mut store, base) = pages(3);
        let (root, inner, leaf) = (base, base + PAGE, base + 2 * PAGE);
        // The same three pages as a tree of one leaf are scanned to the end.
        put_node(&mut store, root, node::Kind::Interior, 1, inner);
        put_node(&mut store, inner, node::Kind::Interior, 1, leaf);
        put_node(&mut store, leaf, node::Kind::Leaf, 0, 0);
        {
            let mut view = Plain;
            let mut ctx = Ctx::new(&mut view, &store, false);
            let mut page = [0u8; NODE_BYTES];
            let cursor = seek(&mut ctx, (root, 3), None, &mut page).unwrap();
            scan(&mut ctx, cursor, &mut page, &mut |_, _, _, _| Ok(true)).unwrap();
        }
        put_node(&mut store, root, node::Kind::Interior, 100, inner);
        put_node(&mut store, inner, node::Kind::Interior, 100, leaf);
        put_node(&mut store, leaf, node::Kind::Leaf, 0, 0);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let mut page = [0u8; NODE_BYTES];
        let cursor = seek(&mut ctx, (root, 3), None, &mut page).unwrap();
        let mut entered = 0u64;
        let result = scan(&mut ctx, cursor, &mut page, &mut |_, _, _, _| {
            entered += 1;
            Ok(true)
        });
        assert!(result.is_err());
        assert_eq!(entered, 0);
    }

    /// An interior page that is its own child at every level.
    #[test]
    fn a_scan_of_a_page_that_is_its_own_child_ends_in_an_error() {
        let (mut store, base) = pages(2);
        put_node(&mut store, base, node::Kind::Interior, 100, base);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let mut page = [0u8; NODE_BYTES];
        assert!(seek(&mut ctx, (base, MAX_HEIGHT as u64), None, &mut page).is_err());
    }

    #[test]
    fn scan_fuel_is_the_pages_of_the_file() {
        assert_eq!(scan_fuel(0), 0);
        assert_eq!(scan_fuel(PAGE - 1), 0);
        assert_eq!(scan_fuel(3 * PAGE + 5), 3);
        let mut fuel = 2;
        take_leaf(&mut fuel).unwrap();
        take_leaf(&mut fuel).unwrap();
        assert!(take_leaf(&mut fuel).is_none());
        assert_eq!(chain_pages(0), 0);
        assert_eq!(chain_pages(1), 1);
        assert_eq!(chain_pages(OVERFLOW_DATA), 1);
        assert_eq!(chain_pages(OVERFLOW_DATA + 1), 2);
    }
}
