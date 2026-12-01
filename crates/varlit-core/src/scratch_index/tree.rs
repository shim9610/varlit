//! Copy-on-write index pages. Each handle owns its bounded cache.
//!
//! Two page formats share this module. [`PageFormat::Append`] pages are the
//! original append-only layout: a page is never rewritten, so a child always
//! lies before its parent and every page a snapshot can reach stays valid for
//! the life of the file. [`PageFormat::Reuse`] pages are written into pages a
//! [`PageAlloc`] hands out, freed pages included. Each such page records the
//! generation that wrote it (its *birth*), every pointer to it records that
//! birth too, and a reader that follows a pointer to a page born later than
//! the pointer says knows the page was reclaimed and rewritten:
//! a damaged-index error. When a freed page may be reused is the
//! allocator owner's decision; see `ScratchIndex`.
use super::{LATEST_LEN, ScratchError, ScratchResult};
use crate::fallible::Arc;
use std::cell::RefCell;
#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::{HashMap, VecDeque};
use std::fs::File;

pub(super) const PAGE: usize = 4096;
const HEADER: usize = 32;
const LEAF_ENTRY: usize = 28 + LATEST_LEN;
const BRANCH_ENTRY: usize = 28 + 16;
/// A reuse-format branch entry also carries its child's birth.
const BRANCH_ENTRY_REUSE: usize = 28 + 24;
const MAGIC: &[u8; 8] = b"VIXPAGE2";
const MAGIC_REUSE: &[u8; 8] = b"VIXPAGE3";

/// How pages are placed; see the module documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageFormat {
    Append,
    Reuse,
}

fn entry_size(format: PageFormat, height: u8) -> usize {
    match (height, format) {
        (0, _) => LEAF_ENTRY,
        (_, PageFormat::Append) => BRANCH_ENTRY,
        (_, PageFormat::Reuse) => BRANCH_ENTRY_REUSE,
    }
}
fn fanout(format: PageFormat, height: u8) -> usize {
    (PAGE - HEADER) / entry_size(format, height)
}

/// Pages a reuse-format writer may write into, and the pages it frees.
///
/// A page born in the generation being built is referenced by no published
/// root once it is replaced, so it is reusable at once. Any other freed page
/// may still be reachable from a confirmed root, and waits in `pending`
/// tagged with the generation whose confirmation stops referencing it; the
/// owner moves it to `reusable` once that is safe (`release`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PageAlloc {
    pub reusable: Vec<u64>,
    pub pending: Vec<(u64, u64)>,
    /// The generation being built: the birth of every page written now.
    pub building: u64,
}

impl PageAlloc {
    pub(super) fn new(building: u64) -> Self {
        Self {
            reusable: Vec::new(),
            pending: Vec::new(),
            building,
        }
    }
    pub(super) fn take(&mut self) -> Option<u64> {
        self.reusable.pop()
    }
    pub(super) fn free(&mut self, offset: u64, birth: u64) -> ScratchResult<()> {
        if birth == self.building {
            self.reusable.try_reserve(1).map_err(oom)?;
            self.reusable.push(offset);
        } else {
            self.pending.try_reserve(1).map_err(oom)?;
            self.pending.push((offset, self.building));
        }
        Ok(())
    }
    /// Makes every pending page tagged at or before `through` reusable.
    pub(super) fn release(&mut self, through: u64) -> ScratchResult<()> {
        let ready = self
            .pending
            .iter()
            .filter(|(_, tag)| *tag <= through)
            .count();
        self.reusable.try_reserve(ready).map_err(oom)?;
        let reusable = &mut self.reusable;
        self.pending.retain(|&(offset, tag)| {
            if tag <= through {
                reusable.push(offset);
                false
            } else {
                true
            }
        });
        Ok(())
    }
}

fn corrupt(message: &'static str) -> ScratchError {
    ScratchError::Corrupt(message)
}

/// A page reached through an older root was reused by a later generation.
/// No reader reaches a page through an older root, so this is a damaged
/// scratch file.
pub(super) fn reclaimed_page() -> ScratchError {
    corrupt("index page was reused by a later generation")
}

// Test-only syscall seam: production continues to call the native positional
// read directly. Fault state is thread-local, so other readers are unaffected.
#[cfg(test)]
#[derive(Clone, Copy)]
struct ReadFault {
    chunk: usize,
    fail_at: usize,
    calls: usize,
    interrupted: usize,
    kind: std::io::ErrorKind,
}
#[cfg(test)]
thread_local! {
    static READ_FAULT: std::cell::Cell<Option<ReadFault>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
fn with_read_fault<T>(
    chunk: usize,
    fail_at: usize,
    kind: std::io::ErrorKind,
    op: impl FnOnce() -> T,
) -> (T, usize) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            READ_FAULT.with(|s| s.set(None));
        }
    }
    assert!(chunk > 0);
    READ_FAULT.with(|s| {
        assert!(s.get().is_none());
        s.set(Some(ReadFault {
            chunk,
            fail_at,
            calls: 0,
            interrupted: 0,
            kind,
        }));
    });
    let _reset = Reset;
    let result = op();
    let calls = READ_FAULT.with(|s| {
        let f = s.get().unwrap();
        f.calls - f.interrupted
    });
    (result, calls)
}

pub(super) fn read_at(file: &File, mut offset: u64, mut bytes: &mut [u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
        #[cfg(test)]
        let limit = READ_FAULT.with(|state| -> std::io::Result<usize> {
            let Some(mut fault) = state.get() else {
                return Ok(bytes.len());
            };
            fault.calls += 1;
            state.set(Some(fault));
            if fault.calls == fault.fail_at {
                // A zero-length syscall result exercises the real EOF branch.
                if fault.kind == std::io::ErrorKind::UnexpectedEof {
                    return Ok(0);
                }
                return Err(fault.kind.into());
            }
            Ok(bytes.len().min(fault.chunk))
        })?;
        #[cfg(test)]
        let target = &mut bytes[..limit];
        #[cfg(not(test))]
        let target = &mut *bytes;
        #[cfg(unix)]
        let result = std::os::unix::fs::FileExt::read_at(file, target, offset);
        #[cfg(windows)]
        let result = std::os::windows::fs::FileExt::seek_read(file, target, offset);
        #[cfg(not(any(unix, windows)))]
        let result: std::io::Result<usize> = Err(std::io::ErrorKind::Unsupported.into());
        let n = match result {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                #[cfg(test)]
                READ_FAULT.with(|s| {
                    if let Some(mut f) = s.get() {
                        f.interrupted += 1;
                        s.set(Some(f));
                    }
                });
                continue;
            }
            other => other?,
        };
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        offset = offset
            .checked_add(n as u64)
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        bytes = &mut bytes[n..];
    }
    Ok(())
}

pub(super) fn write_at(file: &File, mut offset: u64, mut bytes: &[u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
        #[cfg(unix)]
        let result = std::os::unix::fs::FileExt::write_at(file, bytes, offset);
        #[cfg(windows)]
        let result = std::os::windows::fs::FileExt::seek_write(file, bytes, offset);
        #[cfg(not(any(unix, windows)))]
        let result: std::io::Result<usize> = Err(std::io::ErrorKind::Unsupported.into());
        let n = match result {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        offset = offset
            .checked_add(n as u64)
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        bytes = &bytes[n..];
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Root {
    pub offset: u64,
    pub count: u64,
    /// The page's birth generation; 0 for append-format pages.
    pub birth: u64,
}

#[derive(Clone, Debug)]
struct Key {
    offset: u64,
    len: usize,
    prefix: [u8; 16],
    decoded: Option<usize>,
}
impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.offset == other.offset && self.len == other.len && self.prefix == other.prefix
    }
}
impl Eq for Key {}
impl Key {
    fn cached<'a>(&'a self, packed: &'a [u8]) -> Option<&'a [u8]> {
        if self.len <= 16 {
            Some(&self.prefix[..self.len])
        } else {
            self.decoded
                .and_then(|at| packed.get(at..at.checked_add(self.len)?))
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    key: Key,
    value: [u8; LATEST_LEN],
}

impl Entry {
    fn child(&self) -> Root {
        Root {
            offset: u64::from_le_bytes(self.value[..8].try_into().unwrap()),
            count: u64::from_le_bytes(self.value[8..16].try_into().unwrap()),
            // Zero in an append-format page, whose branch values end at 16.
            birth: u64::from_le_bytes(self.value[16..24].try_into().unwrap()),
        }
    }
    fn branch(key: Key, root: Root) -> Self {
        let mut value = [0; LATEST_LEN];
        value[..8].copy_from_slice(&root.offset.to_le_bytes());
        value[8..16].copy_from_slice(&root.count.to_le_bytes());
        value[16..24].copy_from_slice(&root.birth.to_le_bytes());
        Self { key, value }
    }
}

#[derive(Debug)]
struct Node {
    height: u8,
    birth: u64,
    count: u64,
    entries: Vec<Entry>,
    key_bytes: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Cached {
    Page(u64),
    Key(u64),
}

#[derive(Default)]
struct Cache {
    pages: HashMap<u64, Option<Node>>,
    keys: HashMap<u64, Option<Vec<u8>>>,
    order: VecDeque<Cached>,
    bytes: usize,
}

// A lease temporarily owns an existing cache value. Its occupied slot remains
// charged and cannot be evicted until Drop returns it without allocating.
// This replaces per-page/per-key Arc allocations with single ownership.
trait Resident: Sized {
    fn slots(cache: &mut Cache) -> &mut HashMap<u64, Option<Self>>;
    fn charge(&self) -> usize;
    fn tag(offset: u64) -> Cached;
}
impl Resident for Node {
    fn slots(cache: &mut Cache) -> &mut HashMap<u64, Option<Self>> {
        &mut cache.pages
    }
    fn charge(&self) -> usize {
        Reader::charge(self)
    }
    fn tag(offset: u64) -> Cached {
        Cached::Page(offset)
    }
}
impl Resident for Vec<u8> {
    fn slots(cache: &mut Cache) -> &mut HashMap<u64, Option<Self>> {
        &mut cache.keys
    }
    fn charge(&self) -> usize {
        self.capacity() + 128
    }
    fn tag(offset: u64) -> Cached {
        Cached::Key(offset)
    }
}
struct Lease<'a, T: Resident> {
    value: Option<T>,
    reader: &'a Reader,
    offset: u64,
    cached: bool,
}
impl<T: Resident> std::ops::Deref for Lease<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.value.as_ref().expect("live cache lease")
    }
}
impl<T: Resident> Drop for Lease<'_, T> {
    fn drop(&mut self) {
        if self.cached {
            let mut cache = self.reader.cache.borrow_mut();
            let slot = T::slots(&mut cache)
                .get_mut(&self.offset)
                .expect("leased cache slot");
            *slot = self.value.take();
        }
    }
}
fn oom(_: std::collections::TryReserveError) -> ScratchError {
    std::io::Error::from(std::io::ErrorKind::OutOfMemory).into()
}
fn buffer(len: usize) -> ScratchResult<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(oom)?;
    bytes.resize(len, 0);
    Ok(bytes)
}
fn copy_bytes(bytes: &[u8]) -> ScratchResult<Vec<u8>> {
    let mut result = Vec::new();
    result.try_reserve_exact(bytes.len()).map_err(oom)?;
    result.extend_from_slice(bytes);
    Ok(result)
}

/// Send, not Sync: a reader's cache is never shared between reading threads.
pub(super) struct Reader {
    file: Arc<File>,
    format: PageFormat,
    end: u64,
    minimum_offset: u64,
    max_key: usize,
    verify_metadata: bool,
    budget: usize,
    cache: RefCell<Cache>,
    #[cfg(test)]
    page_reads: std::cell::Cell<usize>,
    #[cfg(test)]
    key_reads: std::cell::Cell<usize>,
}

impl Reader {
    pub(super) fn new(file: Arc<File>, end: u64, max_key: usize, budget: usize) -> Self {
        Self {
            file,
            format: PageFormat::Append,
            end,
            minimum_offset: PAGE as u64,
            max_key,
            verify_metadata: true,
            budget,
            cache: RefCell::new(Cache::default()),
            #[cfg(test)]
            page_reads: std::cell::Cell::new(0),
            #[cfg(test)]
            key_reads: std::cell::Cell::new(0),
        }
    }
    #[cfg(test)]
    pub(super) fn with_metadata_verification(mut self, enabled: bool) -> Self {
        self.verify_metadata = enabled;
        self
    }
    pub(super) fn with_format(mut self, format: PageFormat) -> Self {
        self.format = format;
        self
    }
    #[cfg(test)]
    pub(super) fn with_minimum_offset(mut self, minimum_offset: u64) -> Self {
        self.minimum_offset = minimum_offset;
        self
    }
    fn node(&self, root: Root) -> ScratchResult<Lease<'_, Node>> {
        if let Some(node) = self.cached::<Node>(root.offset) {
            if node.birth != root.birth {
                return Err(reclaimed_page());
            }
            if node.count != root.count {
                return Err(corrupt("index subtree count mismatch"));
            }
            return Ok(node);
        }
        self.retain(root.offset, self.read_node(root)?)
    }
    fn read_node(&self, root: Root) -> ScratchResult<Node> {
        if root.offset < self.minimum_offset
            || root
                .offset
                .checked_add(PAGE as u64)
                .is_none_or(|e| e > self.end)
        {
            return Err(corrupt("index page outside checkpoint extent"));
        }
        let mut bytes = [0; PAGE];
        read_at(&self.file, root.offset, &mut bytes)?;
        #[cfg(test)]
        self.page_reads.set(self.page_reads.get() + 1);
        let format = self.format;
        let birth = match format {
            PageFormat::Append => {
                if &bytes[..8] != MAGIC || bytes[9] != 0 || bytes[20..HEADER] != [0; 12] {
                    return Err(corrupt("invalid index page header"));
                }
                0
            }
            PageFormat::Reuse => {
                if &bytes[..8] != MAGIC_REUSE || bytes[9] != 0 || bytes[28..HEADER] != [0; 4] {
                    // A reclaimed page may hold anything, including bytes that
                    // are not a page at all; the pointer's birth decides below
                    // once the page is at least shaped like one.
                    return Err(reclaimed_page());
                }
                u64::from_le_bytes(bytes[20..28].try_into().unwrap())
            }
        };
        let checksum = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        bytes[16..20].fill(0);
        // Reuse pages are always checksummed: a page being rewritten in place
        // is read torn, and only the checksum tells.
        if (self.verify_metadata || format == PageFormat::Reuse)
            && crc32fast::hash(&bytes) != checksum
        {
            return Err(match format {
                PageFormat::Append => corrupt("index page checksum mismatch"),
                PageFormat::Reuse => reclaimed_page(),
            });
        }
        if birth != root.birth {
            return Err(reclaimed_page());
        }
        if format == PageFormat::Reuse && birth == 0 {
            return Err(corrupt("index page has no birth generation"));
        }
        let height = bytes[8];
        let len = u16::from_le_bytes(bytes[10..12].try_into().unwrap()) as usize;
        if height > 31 || len == 0 || len > fanout(format, height) || bytes[12..16] != [0; 4] {
            return Err(corrupt("invalid index page shape"));
        }
        if self.verify_metadata
            && bytes[HEADER + len * entry_size(format, height)..]
                .iter()
                .any(|x| *x != 0)
        {
            return Err(corrupt("nonzero index page padding"));
        }
        let mut entries = Vec::new();
        entries.try_reserve_exact(len).map_err(oom)?;
        let mut count = 0u64;
        // An append-format page only references what was written before it;
        // a reuse-format page may reference any page of the file.
        let bound = match format {
            PageFormat::Append => root.offset,
            PageFormat::Reuse => self.end,
        };
        for item in bytes[HEADER..HEADER + len * entry_size(format, height)]
            .chunks_exact(entry_size(format, height))
        {
            let key = Key {
                offset: u64::from_le_bytes(item[..8].try_into().unwrap()),
                len: u32::from_le_bytes(item[8..12].try_into().unwrap()) as usize,
                prefix: item[12..28].try_into().unwrap(),
                decoded: None,
            };
            if key.len == 0 || key.len > self.max_key {
                return Err(corrupt("invalid index key length"));
            }
            if key.len <= 16 {
                if key.offset != 0 || key.prefix[key.len..].iter().any(|x| *x != 0) {
                    return Err(corrupt("invalid inline index key"));
                }
            } else if key.offset < self.minimum_offset
                || key
                    .offset
                    .checked_add(key.len as u64 + 4)
                    .is_none_or(|e| e > bound)
            {
                return Err(corrupt("invalid index key extent"));
            }
            let mut value = [0; LATEST_LEN];
            value[..item.len() - 28].copy_from_slice(&item[28..]);
            let entry = Entry { key, value };
            let increment = if height == 0 {
                1
            } else {
                let child = entry.child();
                let unused = match format {
                    PageFormat::Append => 16,
                    PageFormat::Reuse => 24,
                };
                // A child is written before its parent, so it is never born
                // later; a reuse page's height strictly decreasing downward
                // (checked by every traversal) is what rules out cycles.
                if child.count == 0
                    || child.offset < self.minimum_offset
                    || child
                        .offset
                        .checked_add(PAGE as u64)
                        .is_none_or(|e| e > bound)
                    || entry.value[unused..].iter().any(|x| *x != 0)
                    || (format == PageFormat::Reuse && (child.birth == 0 || child.birth > birth))
                {
                    return Err(corrupt("invalid index child"));
                }
                child.count
            };
            count = count
                .checked_add(increment)
                .ok_or_else(|| corrupt("index count overflow"))?;
            entries.push(entry);
        }
        if count != root.count {
            return Err(corrupt("index subtree count mismatch"));
        }
        // Validate order from inline prefixes whenever possible. Only equal
        // long prefixes require external bytes. Cache those ambiguous keys in
        // one packed allocation; distinct-prefix keys remain demand-loaded.
        let mut needed = [false; (PAGE - HEADER) / BRANCH_ENTRY];
        for (i, pair) in entries.windows(2).enumerate() {
            let left = &pair[0].key;
            let right = &pair[1].key;
            let order = left.prefix[..left.len.min(16)].cmp(&right.prefix[..right.len.min(16)]);
            if order.is_eq() && left.len > 16 && right.len > 16 {
                needed[i] = true;
                needed[i + 1] = true;
            } else if !order.then(left.len.cmp(&right.len)).is_lt() {
                return Err(corrupt("index keys are not strictly sorted"));
            }
        }
        let key_bytes = entries
            .iter()
            .zip(needed)
            .filter(|(_, needed)| *needed)
            .try_fold(0usize, |n, (e, _)| n.checked_add(e.key.len)?.checked_add(4));
        let mut packed = Vec::new();
        if let Some(len) = key_bytes.filter(|len| *len <= self.budget / 2)
            && len != 0
        {
            let mut bytes = buffer(len)?;
            let mut at = 0;
            let mut run_offset = 0u64;
            let mut run_start = 0usize;
            // Combine exactly adjacent extents, never pull unrelated key bytes
            // or gaps into memory merely to reduce system calls.
            for (entry, needed) in entries.iter().zip(needed) {
                if !needed {
                    continue;
                }
                let key = &entry.key;
                if at > run_start && run_offset + (at - run_start) as u64 != key.offset {
                    self.read_key_bytes(run_offset, &mut bytes[run_start..at])?;
                    run_start = at;
                }
                if at == run_start {
                    run_offset = key.offset;
                }
                at += key.len + 4;
            }
            if at > run_start {
                self.read_key_bytes(run_offset, &mut bytes[run_start..at])?;
            }
            let mut at = 0;
            for (entry, needed) in entries.iter().zip(needed) {
                if !needed {
                    continue;
                }
                let key = &entry.key;
                let checksum =
                    u32::from_le_bytes(bytes[at + key.len..at + key.len + 4].try_into().unwrap());
                if self.verify_metadata
                    && (crc32fast::hash(&bytes[at..at + key.len]) != checksum
                        || bytes[at..at + 16] != key.prefix)
                {
                    return Err(corrupt("index key checksum mismatch"));
                }
                at += key.len + 4;
            }
            packed = bytes;
            let mut at = 0;
            for (entry, needed) in entries.iter_mut().zip(needed) {
                if !needed {
                    continue;
                }
                entry.key.decoded = Some(at);
                at += entry.key.len + 4;
            }
        }
        for (i, pair) in entries.windows(2).enumerate() {
            if !needed[i] || !needed[i + 1] {
                continue;
            }
            let left = &pair[0].key;
            let right = &pair[1].key;
            if left.prefix != right.prefix {
                continue;
            }
            let ordered = if let Some(key) = right.cached(&packed) {
                self.compare(left, key, &packed)?.is_lt()
            } else {
                self.compare(left, self.long_key(right)?.as_slice(), &packed)?
                    .is_lt()
            };
            if !ordered {
                return Err(corrupt("index keys are not strictly sorted"));
            }
        }
        Ok(Node {
            height,
            birth,
            count,
            entries,
            key_bytes: packed,
        })
    }
    fn cached<T: Resident>(&self, offset: u64) -> Option<Lease<'_, T>> {
        let mut cache = self.cache.borrow_mut();
        let value = T::slots(&mut cache).get_mut(&offset)?.take()?;
        Some(Lease {
            value: Some(value),
            reader: self,
            offset,
            cached: true,
        })
    }
    fn retain<T: Resident>(&self, offset: u64, value: T) -> ScratchResult<Lease<'_, T>> {
        let charge = value.charge();
        let mut cache = self.cache.borrow_mut();
        let cached = !T::slots(&mut cache).contains_key(&offset)
            && Self::reserve(&mut cache, charge, self.budget);
        if cached {
            // Reserve both structures before charging or installing a slot.
            cache.order.try_reserve(1).map_err(oom)?;
            T::slots(&mut cache).try_reserve(1).map_err(oom)?;
            T::slots(&mut cache).insert(offset, None);
            cache.order.push_back(T::tag(offset));
            cache.bytes += charge;
        }
        Ok(Lease {
            value: Some(value),
            reader: self,
            offset,
            cached,
        })
    }
    fn store<T: Resident>(&self, offset: u64, value: T) -> ScratchResult<()> {
        let charge = value.charge();
        let mut cache = self.cache.borrow_mut();
        debug_assert!(!T::slots(&mut cache).contains_key(&offset));
        if Self::reserve(&mut cache, charge, self.budget) {
            cache.order.try_reserve(1).map_err(oom)?;
            T::slots(&mut cache).try_reserve(1).map_err(oom)?;
            T::slots(&mut cache).insert(offset, Some(value));
            cache.order.push_back(T::tag(offset));
            cache.bytes += charge;
        }
        Ok(())
    }
    fn charge(node: &Node) -> usize {
        256 + node.entries.capacity() * std::mem::size_of::<Entry>() + node.key_bytes.capacity()
    }
    fn reserve(cache: &mut Cache, charge: usize, budget: usize) -> bool {
        if charge > budget {
            return false;
        }
        // Each queue entry is examined at most once. Pinned parents remain
        // charged; a full pinned cache simply leaves the child uncached.
        let mut remaining = cache.order.len();
        while cache.bytes.checked_add(charge).is_none_or(|n| n > budget) {
            if remaining == 0 {
                return false;
            }
            remaining -= 1;
            let tag = cache
                .order
                .pop_front()
                .expect("cache accounting has an owner");
            let released = match tag {
                Cached::Page(offset) => match cache.pages.entry(offset) {
                    std::collections::hash_map::Entry::Occupied(entry) if entry.get().is_some() => {
                        Some(Self::charge(&entry.remove().unwrap()))
                    }
                    _ => None,
                },
                Cached::Key(offset) => match cache.keys.entry(offset) {
                    std::collections::hash_map::Entry::Occupied(entry) if entry.get().is_some() => {
                        Some(entry.remove().unwrap().capacity() + 128)
                    }
                    _ => None,
                },
            };
            if let Some(bytes) = released {
                cache.bytes -= bytes;
            } else {
                cache.order.push_back(tag);
            }
        }
        true
    }
    fn read_key_bytes(&self, offset: u64, bytes: &mut [u8]) -> ScratchResult<()> {
        read_at(&self.file, offset, bytes)?;
        #[cfg(test)]
        self.key_reads.set(self.key_reads.get() + 1);
        Ok(())
    }
    fn long_key(&self, key: &Key) -> ScratchResult<Lease<'_, Vec<u8>>> {
        if let Some(bytes) = self.cached::<Vec<u8>>(key.offset) {
            if bytes.len() != key.len || bytes[..16] != key.prefix {
                return Err(corrupt("inconsistent cached index key"));
            }
            return Ok(bytes);
        }
        let len = key
            .len
            .checked_add(4)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
        let mut bytes = buffer(len)?;
        self.read_key_bytes(key.offset, &mut bytes)?;
        let checksum = u32::from_le_bytes(bytes[key.len..].try_into().unwrap());
        if self.verify_metadata
            && (crc32fast::hash(&bytes[..key.len]) != checksum || bytes[..16] != key.prefix)
        {
            return Err(corrupt("index key checksum mismatch"));
        }
        bytes.truncate(key.len);
        self.retain(key.offset, bytes)
    }
    fn key(&self, key: &Key, packed: &[u8]) -> ScratchResult<Vec<u8>> {
        if let Some(bytes) = key.cached(packed) {
            copy_bytes(bytes)
        } else {
            copy_bytes(&self.long_key(key)?)
        }
    }
    fn compare(
        &self,
        stored: &Key,
        key: &[u8],
        packed: &[u8],
    ) -> ScratchResult<std::cmp::Ordering> {
        if let Some(bytes) = stored.cached(packed) {
            return Ok(bytes.cmp(key));
        }
        let prefix = &stored.prefix[..stored.len.min(16)];
        let comparison = prefix.cmp(&key[..key.len().min(16)]);
        if comparison != std::cmp::Ordering::Equal || stored.len <= 16 || key.len() <= 16 {
            return Ok(comparison.then(stored.len.cmp(&key.len())));
        }
        Ok(self.long_key(stored)?.as_slice().cmp(key))
    }
    fn search(&self, node: &Node, key: &[u8]) -> ScratchResult<Result<usize, usize>> {
        let entries = &node.entries;
        let (mut low, mut high) = (0, entries.len());
        while low < high {
            let mid = low + (high - low) / 2;
            match self.compare(&entries[mid].key, key, &node.key_bytes)? {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => return Ok(Ok(mid)),
            }
        }
        Ok(Err(low))
    }
    fn cached_search(
        cache: &Cache,
        node: &Node,
        key: &[u8],
    ) -> ScratchResult<Option<Result<usize, usize>>> {
        let (mut low, mut high) = (0, node.entries.len());
        while low < high {
            let mid = low + (high - low) / 2;
            let stored = &node.entries[mid].key;
            let order = if let Some(bytes) = stored.cached(&node.key_bytes) {
                bytes.cmp(key)
            } else {
                let prefix = stored.prefix[..stored.len.min(16)].cmp(&key[..key.len().min(16)]);
                if !prefix.is_eq() || stored.len <= 16 || key.len() <= 16 {
                    prefix.then(stored.len.cmp(&key.len()))
                } else if let Some(Some(bytes)) = cache.keys.get(&stored.offset) {
                    if bytes.len() != stored.len || bytes[..16] != stored.prefix {
                        return Err(corrupt("inconsistent cached index key"));
                    }
                    bytes.as_slice().cmp(key)
                } else {
                    return Ok(None);
                }
            };
            match order {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => return Ok(Some(Ok(mid))),
            }
        }
        Ok(Some(Err(low)))
    }
    pub(super) fn get(
        &self,
        mut root: Root,
        key: &[u8],
    ) -> ScratchResult<Option<[u8; LATEST_LEN]>> {
        if root.offset == 0 {
            if root.count != 0 {
                return Err(corrupt("invalid empty index"));
            }
            return Ok(None);
        }
        enum Step {
            Done(Option<[u8; LATEST_LEN]>),
            Child(Root, u8, Key),
        }
        let step = |node: &Node, position: Result<usize, usize>| {
            if node.height == 0 {
                return Step::Done(position.ok().map(|i| node.entries[i].value));
            }
            let at = match position {
                Ok(i) => i,
                Err(0) => return Step::Done(None),
                Err(i) => i - 1,
            };
            Step::Child(
                node.entries[at].child(),
                node.height - 1,
                node.entries[at].key.clone(),
            )
        };
        let mut expected_height = None;
        let mut minimum: Option<Key> = None;
        loop {
            let validate = |node: &Node| -> ScratchResult<()> {
                if node.birth != root.birth {
                    return Err(reclaimed_page());
                }
                if node.count != root.count {
                    return Err(corrupt("index subtree count mismatch"));
                }
                if !height_matches(expected_height, node.height) {
                    return Err(corrupt("index height mismatch"));
                }
                if minimum.as_ref().is_some_and(|k| *k != node.entries[0].key) {
                    return Err(corrupt("index separator mismatch"));
                }
                Ok(())
            };
            // Warm point reads borrow the resident value once. They neither
            // move cache entries nor increment reference counts. A cold long
            // key releases this borrow before the fallible cache fill below.
            let (cached, resident) = {
                let cache = self.cache.borrow();
                match cache.pages.get(&root.offset) {
                    Some(Some(node)) => {
                        validate(node)?;
                        (
                            Self::cached_search(&cache, node, key)?
                                .map(|position| step(node, position)),
                            true,
                        )
                    }
                    Some(None) => (None, true),
                    None => (None, false),
                }
            };
            let next = match cached {
                Some(step) => step,
                None if !resident => {
                    let node = self.read_node(root)?;
                    validate(&node)?;
                    let next = step(&node, self.search(&node, key)?);
                    self.store(root.offset, node)?;
                    next
                }
                None => {
                    let node = self.node(root)?;
                    validate(&node)?;
                    step(&node, self.search(&node, key)?)
                }
            };
            match next {
                Step::Done(value) => return Ok(value),
                Step::Child(child, height, key) => {
                    root = child;
                    expected_height = Some(height);
                    minimum = Some(key);
                }
            }
        }
    }
    pub(super) fn visit(
        &self,
        root: Root,
        visitor: &mut impl FnMut(Vec<u8>, [u8; LATEST_LEN]) -> ScratchResult<()>,
    ) -> ScratchResult<()> {
        if root.offset == 0 {
            if root.count != 0 {
                return Err(corrupt("invalid empty index"));
            }
            return Ok(());
        }
        // Nodes occupy disjoint PAGE-byte extents in a valid snapshot. Include
        // historical pages and key extents: this conservative ceiling cannot
        // reject a valid tree, even with unaligned append offsets or old roots.
        self.visit_at(
            root,
            None,
            None,
            None,
            &mut (self.end / PAGE as u64),
            visitor,
        )
    }
    fn before(
        &self,
        left: &Key,
        left_packed: &[u8],
        right: &Key,
        right_packed: &[u8],
    ) -> ScratchResult<bool> {
        let order = left.prefix[..left.len.min(16)].cmp(&right.prefix[..right.len.min(16)]);
        if !order.is_eq() || left.len <= 16 || right.len <= 16 {
            return Ok(order.then(left.len.cmp(&right.len)).is_lt());
        }
        if let Some(bytes) = right.cached(right_packed) {
            Ok(self.compare(left, bytes, left_packed)?.is_lt())
        } else {
            Ok(self
                .compare(left, &self.long_key(right)?, left_packed)?
                .is_lt())
        }
    }
    fn visit_at(
        &self,
        root: Root,
        height: Option<u8>,
        minimum: Option<&Key>,
        upper: Option<(&Key, &[u8])>,
        remaining: &mut u64,
        visitor: &mut impl FnMut(Vec<u8>, [u8; LATEST_LEN]) -> ScratchResult<()>,
    ) -> ScratchResult<()> {
        take_visit(remaining)
            .ok_or_else(|| corrupt("index traversal exceeds checkpoint extent"))?;
        let node = self.node(root)?;
        if minimum.is_some_and(|key| *key != node.entries[0].key) {
            return Err(corrupt("index separator mismatch"));
        }
        if !height_matches(height, node.height) {
            return Err(corrupt("index height mismatch"));
        }
        if let Some((bound, packed)) = upper
            && !self.before(
                &node.entries.last().unwrap().key,
                &node.key_bytes,
                bound,
                packed,
            )?
        {
            return Err(corrupt("index child exceeds separator range"));
        }
        for (i, entry) in node.entries.iter().enumerate() {
            if node.height == 0 {
                visitor(self.key(&entry.key, &node.key_bytes)?, entry.value)?;
            } else {
                self.visit_at(
                    entry.child(),
                    Some(node.height - 1),
                    Some(&entry.key),
                    node.entries
                        .get(i + 1)
                        .map(|next| (&next.key, node.key_bytes.as_slice()))
                        .or(upper),
                    remaining,
                    visitor,
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
/// Rewrites each affected node once per batch, retaining unchanged subtrees.
pub(super) fn apply(
    file: &File,
    reader: &Reader,
    root: Root,
    updates: &BTreeMap<Vec<u8>, [u8; LATEST_LEN]>,
) -> ScratchResult<Root> {
    apply_with_limit(file, reader, root, updates.iter(), None, None)
}

#[cfg(test)]
/// [`apply`] for a reuse-format tree: pages come from, and are freed to,
/// `alloc`.
pub(super) fn apply_reusing(
    file: &File,
    reader: &Reader,
    root: Root,
    updates: &BTreeMap<Vec<u8>, [u8; LATEST_LEN]>,
    alloc: &mut PageAlloc,
) -> ScratchResult<Root> {
    apply_with_limit(file, reader, root, updates.iter(), None, Some(alloc))
}

pub(super) fn apply_with_limit<'a>(
    file: &File,
    reader: &Reader,
    root: Root,
    updates: impl ExactSizeIterator<Item = (&'a Vec<u8>, &'a [u8; LATEST_LEN])>,
    maximum: Option<u64>,
    alloc: Option<&mut PageAlloc>,
) -> ScratchResult<Root> {
    if updates.len() == 0 {
        return Ok(root);
    }
    if (reader.format == PageFormat::Reuse) != alloc.is_some() {
        return Err(corrupt("index page format and allocator disagree"));
    }
    let mut writer = Writer {
        file,
        reader,
        end: file.metadata()?.len().max(PAGE as u64),
        maximum,
        alloc,
    };
    let mut sorted = Vec::new();
    sorted.try_reserve_exact(updates.len()).map_err(oom)?;
    sorted.extend(updates);
    let updates = sorted;
    let height = if root.offset == 0 {
        0
    } else {
        reader.node(root)?.height
    };
    let mut branches = writer.update(root, height, &updates)?;
    let mut level = height;
    while branches.len() > 1 {
        level = level
            .checked_add(1)
            .filter(|h| *h <= 31)
            .ok_or_else(|| corrupt("index height exhausted"))?;
        branches = writer.nodes(level, branches)?;
    }
    Ok(branches[0].child())
}

struct Writer<'a> {
    file: &'a File,
    reader: &'a Reader,
    end: u64,
    maximum: Option<u64>,
    alloc: Option<&'a mut PageAlloc>,
}

impl Writer<'_> {
    fn append(&mut self, bytes: &[u8]) -> ScratchResult<u64> {
        let start = self.end;
        self.end = start
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| corrupt("index file size overflow"))?;
        crate::spill_file::check_extent(self.maximum, self.end)?;
        write_at(self.file, start, bytes)?;
        Ok(start)
    }
    fn key(&mut self, bytes: &[u8]) -> ScratchResult<Key> {
        if bytes.is_empty() || bytes.len() > self.reader.max_key || bytes.len() > u32::MAX as usize
        {
            return Err(corrupt("invalid index update key"));
        }
        let mut prefix = [0; 16];
        prefix[..bytes.len().min(16)].copy_from_slice(&bytes[..bytes.len().min(16)]);
        let offset = if bytes.len() > 16 {
            let offset = self.append(bytes)?;
            self.append(&crc32fast::hash(bytes).to_le_bytes())?;
            offset
        } else {
            0
        };
        Ok(Key {
            offset,
            len: bytes.len(),
            prefix,
            decoded: None,
        })
    }
    /// Writes one page into a reusable page if the allocator has one, else
    /// at the end of the file.
    fn page(&mut self, bytes: &[u8; PAGE]) -> ScratchResult<u64> {
        if let Some(offset) = self.alloc.as_deref_mut().and_then(PageAlloc::take) {
            write_at(self.file, offset, bytes)?;
            return Ok(offset);
        }
        self.append(bytes)
    }
    fn nodes(&mut self, height: u8, entries: Vec<Entry>) -> ScratchResult<Vec<Entry>> {
        let format = self.reader.format;
        let birth = self.alloc.as_ref().map_or(0, |alloc| alloc.building);
        let mut output = Vec::new();
        output
            .try_reserve_exact(entries.len().div_ceil(fanout(format, height)))
            .map_err(oom)?;
        for chunk in entries.chunks(fanout(format, height)) {
            let mut bytes = [0; PAGE];
            bytes[..8].copy_from_slice(match format {
                PageFormat::Append => MAGIC,
                PageFormat::Reuse => MAGIC_REUSE,
            });
            bytes[8] = height;
            bytes[10..12].copy_from_slice(&crate::width::field16(chunk.len())?.to_le_bytes());
            bytes[20..28].copy_from_slice(&birth.to_le_bytes());
            let mut count = 0u64;
            for (entry, into) in chunk
                .iter()
                .zip(bytes[HEADER..].chunks_exact_mut(entry_size(format, height)))
            {
                into[..8].copy_from_slice(&entry.key.offset.to_le_bytes());
                into[8..12].copy_from_slice(&crate::width::field32(entry.key.len)?.to_le_bytes());
                into[12..28].copy_from_slice(&entry.key.prefix);
                let value_len = into.len() - 28;
                into[28..].copy_from_slice(&entry.value[..value_len]);
                count = count
                    .checked_add(if height == 0 { 1 } else { entry.child().count })
                    .ok_or_else(|| corrupt("index count overflow"))?;
            }
            let checksum = crc32fast::hash(&bytes);
            bytes[16..20].copy_from_slice(&checksum.to_le_bytes());
            let offset = self.page(&bytes)?;
            output.push(Entry::branch(
                chunk[0].key.clone(),
                Root {
                    offset,
                    count,
                    birth,
                },
            ));
        }
        Ok(output)
    }
    fn update(
        &mut self,
        root: Root,
        height: u8,
        updates: &[(&Vec<u8>, &[u8; LATEST_LEN])],
    ) -> ScratchResult<Vec<Entry>> {
        let node = if root.offset == 0 {
            None
        } else {
            Some(self.reader.node(root)?)
        };
        if node.as_ref().is_some_and(|n| n.height != height) {
            return Err(corrupt("index height mismatch"));
        }
        let entries = node.as_ref().map_or(&[][..], |n| n.entries.as_slice());
        let packed = node.as_ref().map_or(&[][..], |n| n.key_bytes.as_slice());
        let mut output = Vec::new();
        output
            .try_reserve(entries.len().saturating_add(updates.len()))
            .map_err(oom)?;
        if height == 0 {
            let mut old = 0;
            for (key, value) in updates {
                while old < entries.len()
                    && self.reader.compare(&entries[old].key, key, packed)?.is_lt()
                {
                    output.push(entries[old].clone());
                    old += 1;
                }
                let stored_key = if old < entries.len()
                    && self.reader.compare(&entries[old].key, key, packed)?.is_eq()
                {
                    let k = entries[old].key.clone();
                    old += 1;
                    k
                } else {
                    self.key(key)?
                };
                output.push(Entry {
                    key: stored_key,
                    value: **value,
                });
            }
            output.extend_from_slice(&entries[old..]);
        } else {
            let mut consumed = 0;
            for (i, entry) in entries.iter().enumerate() {
                let begin = consumed;
                while consumed < updates.len()
                    && (i + 1 == entries.len()
                        || self
                            .reader
                            .compare(&entries[i + 1].key, updates[consumed].0, packed)?
                            .is_gt())
                {
                    consumed += 1;
                }
                if begin == consumed {
                    output.push(entry.clone());
                } else {
                    let children =
                        self.update(entry.child(), height - 1, &updates[begin..consumed])?;
                    output.try_reserve(children.len()).map_err(oom)?;
                    output.extend(children);
                }
            }
            if consumed != updates.len() {
                return Err(corrupt("unapplied index updates"));
            }
        }
        // The node is rewritten whole, so its page is free once this batch's
        // root replaces the one that reached it.
        if root.offset != 0
            && let Some(alloc) = self.alloc.as_deref_mut()
        {
            alloc.free(root.offset, root.birth)?;
        }
        self.nodes(height, output)
    }
}

#[cfg(test)]
mod tests;

#[cfg_attr(kani, kani::ensures(|result: &bool| *result == expected.is_none_or(|height| height == actual)))]
fn height_matches(expected: Option<u8>, actual: u8) -> bool {
    expected.is_none_or(|height| height == actual)
}

// Success consumes exactly one visit before reading attacker-controlled nodes.
#[cfg_attr(kani, kani::modifies(remaining))]
#[cfg_attr(kani, kani::ensures(|result: &Option<()>| {
    let before = old(*remaining);
    result.is_some() == (before != 0)
        && *remaining == if before == 0 { 0 } else { before - 1 }
}))]
fn take_visit(remaining: &mut u64) -> Option<()> {
    *remaining = remaining.checked_sub(1)?;
    Some(())
}

#[cfg(kani)]
#[path = "../verification/traversal.rs"]
mod resource_proofs;

#[cfg(kani)]
#[path = "../verification/traversal_contracts.rs"]
mod contract_proofs;

include!("tree/corruption_guards.rs");
