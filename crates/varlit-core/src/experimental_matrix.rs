//! Experimental, opt-in matrix page reuse.
//!
//! `MatrixOptions::reuse` defaults to false, selecting ordinary snapshot readers.
//! With reuse enabled, each read retries against the latest confirmed generation;
//! it does not retain a historical snapshot. Only owned reads are exposed.
//! The experimental file format is separate from the native format and may change.
use crate::TryClone;
use crate::fallible::Arc;
use crate::format::ReadLimitKey;
use crate::{
    BlockKind, Decoder, FormatSpec, MatrixDimensions, MatrixKey, VarlitMatrixBlock, VarlitReader,
    VarlitWriter,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const PAGE: u64 = 4096;
const HEADER: u64 = 3 * PAGE;
const SLOT_HEADER: u64 = 64;
const JOURNAL_ENTRY: u64 = 96;
const BITMAP_WINDOW: usize = 512;
const MAGIC: &[u8; 8] = b"STREUSE2";
const SLOT_MAGIC: &[u8; 8] = b"STRSLOT2";
const HEAD_MAGIC: &[u8; 8] = b"STRHEAD2";
const INTENT_MAGIC: &[u8; 8] = b"STRINTN2";

/// Thread-local I/O accounting for contract tests; counts positional calls, not
/// filesystem/device traffic. Absent from builds without fault instrumentation.
#[doc(hidden)]
#[cfg(feature = "__test-fault-injection")]
#[derive(Default, Clone, Copy, Debug)]
pub struct TestIo {
    pub read_calls: u64,
    pub read_bytes: u64,
    pub write_calls: u64,
    pub write_bytes: u64,
}
#[cfg(feature = "__test-fault-injection")]
thread_local! {static TEST_IO: Cell<TestIo> = Cell::new(TestIo::default());}
#[doc(hidden)]
#[cfg(feature = "__test-fault-injection")]
pub fn take_test_io() -> TestIo {
    TEST_IO.with(|s| s.replace(TestIo::default()))
}

#[cfg(feature = "__test-fault-injection")]
type TestHook = Box<dyn FnMut(&'static str) -> io::Result<()>>;
#[cfg(feature = "__test-fault-injection")]
thread_local! {static TEST_HOOK: RefCell<Option<TestHook>> = RefCell::new(None);}
/// Thread-local deterministic interleaving/failure hook for dedicated tests only.
#[doc(hidden)]
#[cfg(feature = "__test-fault-injection")]
pub fn set_test_hook(hook: Option<TestHook>) {
    TEST_HOOK.with(|slot| *slot.borrow_mut() = hook);
}
fn fault(point: &'static str) -> Result<()> {
    crate::scalable_fault_point(point);
    #[cfg(feature = "__test-fault-injection")]
    TEST_HOOK.with(|slot| {
        let mut hook = slot.borrow_mut().take();
        let result = match hook.as_mut() {
            Some(h) => h(point),
            None => Ok(()),
        };
        *slot.borrow_mut() = hook;
        result
    })?;
    Ok(())
}

/// Independent build-time and runtime opt-in. No existing file is converted.
#[derive(Clone, Copy, Debug)]
pub struct MatrixOptions {
    /// False preserves the ordinary storage and explicit-follow contract.
    pub reuse: bool,
    /// First-axis rows per experimental chunk (also used for fixed matrices).
    pub rows_per_chunk: u64,
    /// Page payload bytes: a power of two from 4 KiB through 64 KiB.
    pub page_bytes: u64,
    /// Writer page-cache budget (legacy field name); no limit on logical chunk size.
    /// Must hold at least one page. Independent of total file size.
    pub max_chunk_bytes: u64,
    /// Reader-local cache capacity; zero disables retention.
    pub cache_bytes: u64,
    /// Maximum attempts per owned read while publications race it.
    pub read_retries: u32,
}
impl Default for MatrixOptions {
    fn default() -> Self {
        Self {
            reuse: false,
            rows_per_chunk: 4096,
            page_bytes: 4096,
            max_chunk_bytes: 16 * 1024 * 1024,
            cache_bytes: 2 * 1024 * 1024,
            read_retries: 8,
        }
    }
}
/// Experimental errors; a failed sync poisons that writer, requiring reopen.
#[derive(Debug, thiserror::Error)]
pub enum MatrixReuseError {
    #[error(transparent)]
    Native(#[from] crate::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("experimental matrix format: {0}")]
    Invalid(&'static str),
    #[error("experimental matrix writer is poisoned; drop and reopen for recovery")]
    Poisoned,
    #[error("matrix changed during {attempts} read attempts; retry the read")]
    Retry { attempts: u32 },
    #[error("cell is not committed")]
    Missing,
    #[error("experimental matrix limit exceeded: {0}")]
    Limit(&'static str),
    #[error("generation {generation} may have been published; reopen before retrying: {source}")]
    PublicationIndeterminate {
        generation: u64,
        #[source]
        source: Box<MatrixReuseError>,
    },
    #[error("generation {generation} is durable but post-publication cleanup failed: {source}")]
    Published {
        generation: u64,
        #[source]
        source: Box<MatrixReuseError>,
    },
}
type Result<T> = std::result::Result<T, MatrixReuseError>;
fn invalid(s: &'static str) -> MatrixReuseError {
    MatrixReuseError::Invalid(s)
}
fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b).ok_or_else(|| invalid("offset overflow"))
}
fn mul(a: u64, b: u64) -> Result<u64> {
    a.checked_mul(b).ok_or_else(|| invalid("size overflow"))
}
fn align(n: u64, unit: u64) -> Result<u64> {
    mul(n.div_ceil(unit), unit)
}
fn alloc(n: u64) -> Result<Vec<u8>> {
    let n = usize::try_from(n).map_err(|_| MatrixReuseError::Limit("address space"))?;
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| MatrixReuseError::Limit("allocation"))?;
    v.resize(n, 0);
    Ok(v)
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn put(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
fn seal(b: &mut [u8]) {
    let n = b.len() - 4;
    let crc = crc32fast::hash(&b[..n]);
    b[n..].copy_from_slice(&crc.to_le_bytes());
}
fn valid(b: &[u8]) -> bool {
    let n = b.len() - 4;
    crc32fast::hash(&b[..n]) == u32::from_le_bytes(b[n..].try_into().unwrap())
}
fn read_at(f: &File, mut at: u64, mut out: &mut [u8]) -> io::Result<()> {
    while !out.is_empty() {
        let n = match crate::snapshot::read_at(f, out, at) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => r?,
        };
        #[cfg(feature = "__test-fault-injection")]
        TEST_IO.with(|s| {
            let mut v = s.get();
            v.read_calls += 1;
            v.read_bytes += n as u64;
            s.set(v);
        });
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        at += n as u64;
        out = &mut out[n..];
    }
    Ok(())
}
fn write_at(f: &File, mut at: u64, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        #[cfg(unix)]
        let r = std::os::unix::fs::FileExt::write_at(f, bytes, at);
        #[cfg(windows)]
        let r = std::os::windows::fs::FileExt::seek_write(f, bytes, at);
        #[cfg(not(any(unix, windows)))]
        let r: io::Result<usize> = Err(io::ErrorKind::Unsupported.into());
        let n = match r {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => r?,
        };
        #[cfg(feature = "__test-fault-injection")]
        TEST_IO.with(|s| {
            let mut v = s.get();
            v.write_calls += 1;
            v.write_bytes += n as u64;
            s.set(v);
        });
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        at += n as u64;
        bytes = &bytes[n..];
    }
    Ok(())
}
fn open_sidecar(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(crate::win32::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path)?;
    crate::file::verify_dedicated_lock_marker(path, &file)?;
    Ok(file)
}
fn companion(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_os_string();
    s.push(suffix);
    s.into()
}
fn path_hash(path: &Path) -> u64 {
    // Bind sidecar names to the original absolute primary path. Renames/hard-link
    // aliases require an explicit future migration, never an empty recovery log.
    let mut h = 0xcbf29ce484222325u64;
    for b in path.as_os_str().as_encoded_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x100000001b3);
    }
    h
}
#[derive(Clone)]
struct Block {
    id: u32,
    cols: u64,
    stride: u64,
    bitmap: u64,
    slots: u64,
}
#[derive(Clone)]
struct Geometry {
    spec: FormatSpec,
    options: MatrixOptions,
    blocks: Vec<Block>,
    bytes: u64,
    chunk_bytes: u64,
    cache_capacity: u64,
    material_limit: u64,
    stage_bytes: u64,
    stride: u64,
    fixed_rows: Option<u64>,
    hash: u64,
}
impl Geometry {
    fn new(spec: FormatSpec, dims: &MatrixDimensions, options: MatrixOptions) -> Result<Self> {
        let spec = spec.resolve_entrypoint();
        spec.validate()?;
        spec.read_limits.check(ReadLimitKey::FileLen, HEADER)?;
        if options.rows_per_chunk == 0
            || !options.page_bytes.is_power_of_two()
            || !(4096..=65536).contains(&options.page_bytes)
            || options.max_chunk_bytes < options.page_bytes
            || options.read_retries == 0
            || options.read_retries > 1024
        {
            return Err(invalid("zero geometry/budget or invalid retry count"));
        }
        if spec.matrix_blocks.is_empty()
            || spec.blocks.iter().any(|b| b.kind != BlockKind::Matrix)
            || !spec.matrix_aux.is_empty()
        {
            return Err(invalid(
                "reuse currently supports uncompressed matrix-only schemas without auxiliary regions",
            ));
        }
        if spec.layout.preset != crate::LayoutPreset::VarlitNative
            || !spec.layout.parts.is_empty()
            || spec.commit_policy != crate::CommitPolicy::None
            || spec.manifest_policy != crate::ManifestPolicy::None
            || spec.header_slots.capacity != 0
            || !spec.block_compression.is_empty()
            || spec
                .matrix_commits
                .iter()
                .any(|c| c.kind != crate::MatrixCommitKind::Cell)
            || spec
                .block_identities
                .iter()
                .any(|identity| identity.is_keyed())
        {
            return Err(invalid(
                "unsupported native layout, record policy or commit category in reuse schema",
            ));
        }
        for (i, b) in spec.matrix_blocks.iter().enumerate() {
            if spec.matrix_blocks[..i]
                .iter()
                .any(|other| other.category == b.category)
            {
                return Err(invalid(
                    "reuse requires a distinct cell category per matrix block",
                ));
            }
        }
        let first = spec.matrix_blocks[0].dimensions[0];
        let fixed_rows = if let Some(g) = spec.growing_matrix {
            if g.name != first {
                return Err(invalid("growing dimension must be the first matrix axis"));
            }
            None
        } else {
            Some(
                dims.get(first)
                    .ok_or_else(|| invalid("missing first dimension"))?,
            )
        };
        let mut blocks = Vec::new();
        let mut bytes = 0;
        let mut h = spec.computed_schema_hash();
        for descriptor in spec.matrix_blocks {
            if descriptor.dimensions[0] != first {
                return Err(invalid("matrix blocks must share the first axis"));
            }
            let cols = dims
                .get(descriptor.dimensions[1])
                .ok_or_else(|| invalid("missing second dimension"))?;
            if cols == 0 || descriptor.slot_stride == 0 {
                return Err(invalid("zero column extent or cell stride"));
            }
            let cells = mul(options.rows_per_chunk, cols)?;
            let bitmap = bytes;
            bytes = align(add(bytes, cells.div_ceil(8))?, options.page_bytes)?;
            let slots = bytes;
            bytes = align(
                add(bytes, mul(cells, descriptor.slot_stride)?)?,
                options.page_bytes,
            )?;
            blocks.push(Block {
                id: descriptor.block_id,
                cols,
                stride: descriptor.slot_stride,
                bitmap,
                slots,
            });
            for v in [u64::from(descriptor.block_id), cols, descriptor.slot_stride] {
                h = (h ^ v).wrapping_mul(0x100000001b3);
            }
        }
        h = (h ^ fixed_rows.unwrap_or(u64::MAX)).wrapping_mul(0x100000001b3);
        h = (h ^ options.rows_per_chunk).wrapping_mul(0x100000001b3);
        h = (h ^ options.page_bytes).wrapping_mul(0x100000001b3);
        let chunk_bytes = bytes;
        let bytes = options.page_bytes;
        let stride = add(SLOT_HEADER, bytes)?;
        let limit = spec
            .read_limits
            .require(ReadLimitKey::MaterializedBytes)?
            .unwrap_or(u64::MAX);
        let cell = spec
            .matrix_blocks
            .iter()
            .map(|b| b.slot_stride)
            .max()
            .unwrap_or(0);
        // One transient full page plus a compact bitmap window/control state.
        let overhead = add(stride, add(cell, 1152)?)?;
        let stage_budget = (256 * 1024)
            .min(options.max_chunk_bytes)
            .min(limit.saturating_sub(overhead) / 2);
        let stage_bytes = mul((stage_budget / stride).max(1), stride)?;
        let available = limit.saturating_sub(add(overhead, stage_bytes)?);
        if available < bytes + 256 {
            return Err(MatrixReuseError::Limit("minimum page working set"));
        }
        let cache_capacity = (options.max_chunk_bytes.min(available) / (bytes + 256)).max(1);
        usize::try_from(cache_capacity)
            .map_err(|_| MatrixReuseError::Limit("writer cache address space"))?;
        Ok(Self {
            spec,
            options,
            blocks,
            bytes,
            chunk_bytes,
            cache_capacity,
            material_limit: limit,
            stage_bytes,
            stride,
            fixed_rows,
            hash: h,
        })
    }
    fn block<T: VarlitMatrixBlock>(&self) -> Result<&Block> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.blocks
            .iter()
            .find(|b| b.id == T::ID)
            .ok_or_else(|| invalid("block absent"))
    }
    fn locate(&self, b: &Block, key: MatrixKey) -> Result<(u64, u64)> {
        if key.ch >= b.cols || self.fixed_rows.is_some_and(|n| key.scan >= n) {
            return Err(invalid("matrix key out of bounds"));
        }
        Ok((
            key.scan / self.options.rows_per_chunk,
            add(mul(key.scan % self.options.rows_per_chunk, b.cols)?, key.ch)?,
        ))
    }
    fn at(&self, id: u64, slot: u64) -> Result<u64> {
        add(HEADER, mul(add(mul(id, 2)?, slot)?, self.stride)?)
    }
    fn stage_at(&self, id: u64) -> Result<u64> {
        add(PAGE, mul(id, self.stride)?)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Head {
    generation: u64,
    rows: u64,
    end: u64,
}
fn head_bytes(h: Head, creation_id: [u8; 16]) -> [u8; crate::width::small(PAGE)] {
    let mut b = [0; crate::width::small(PAGE)];
    b[..8].copy_from_slice(HEAD_MAGIC);
    b[8..24].copy_from_slice(&creation_id);
    put(&mut b, 24, h.generation);
    put(&mut b, 32, h.rows);
    put(&mut b, 40, h.end);
    seal(&mut b);
    b
}
fn read_head(file: &File, creation_id: [u8; 16]) -> Result<Head> {
    let mut found = None;
    for slot in 0..2 {
        let mut b = [0; crate::width::small(PAGE)];
        read_at(file, PAGE * (slot + 1), &mut b)?;
        if &b[..8] == HEAD_MAGIC && b[8..24] == creation_id && valid(&b) {
            let h = Head {
                generation: u64_at(&b, 24),
                rows: u64_at(&b, 32),
                end: u64_at(&b, 40),
            };
            if found.is_none_or(|old: Head| h.generation > old.generation) {
                found = Some(h);
            }
        }
    }
    let h = found.ok_or_else(|| invalid("no valid publication head"))?;
    if h.generation == u64::MAX || h.end < HEADER || file.metadata()?.len() < h.end {
        return Err(invalid("truncated confirmed extent"));
    }
    Ok(h)
}
fn read_slot(file: &File, at: u64, id: u64) -> Result<Option<(u64, u32, u64)>> {
    let mut b = [0; crate::width::small(SLOT_HEADER)];
    match read_at(file, at, &mut b) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        r => r?,
    };
    parse_slot(&b, id)
}
fn parse_slot(b: &[u8], id: u64) -> Result<Option<(u64, u32, u64)>> {
    if b.iter().all(|v| *v == 0) {
        return Ok(None);
    }
    if &b[..8] != SLOT_MAGIC || !valid(b) || u64_at(b, 16) != id {
        return Err(invalid("slot header checksum or identity"));
    }
    Ok(Some((
        u64_at(b, 8),
        u32::from_le_bytes(b[24..28].try_into().unwrap()),
        u64_at(b, 32),
    )))
}
// Only a torn/absent header uses this slow, bounded-memory path. A durable
// intent contains the old committed header, so readers can still serve `base`
// while retirement metadata is being changed or the writer has crashed.
#[allow(clippy::type_complexity)]
fn original_slot(
    journal: &File,
    creation_id: [u8; 16],
    h: Head,
    id: u64,
    slot: u64,
) -> Result<Option<Option<(u64, u32, u64)>>> {
    let mut b = [0; crate::width::small(PAGE)];
    read_at(journal, 0, &mut b)?;
    if &b[..8] != INTENT_MAGIC
        || b[8..24] != creation_id
        || !valid(&b)
        || u64_at(&b, 24) != h.generation
    {
        return Ok(None);
    }
    let count = u64_at(&b, 40);
    if journal.metadata()?.len() != add(PAGE, mul(count, JOURNAL_ENTRY)?)? {
        return Ok(None);
    }
    for i in 0..count {
        let mut entry = [0; crate::width::small(JOURNAL_ENTRY)];
        read_at(journal, add(PAGE, mul(i, JOURNAL_ENTRY)?)?, &mut entry)?;
        if !valid(&entry) {
            return Ok(None);
        }
        if u64_at(&entry, 0) != id {
            continue;
        }
        let mut again = [0; crate::width::small(PAGE)];
        read_at(journal, 0, &mut again)?;
        if b != again {
            return Ok(None);
        }
        if slot == u64_at(&entry, 8) {
            return Ok(Some(None));
        }
        let old = &entry[16..80];
        if old.iter().all(|b| *b == 0) {
            return Ok(Some(None));
        }
        if &old[..8] != SLOT_MAGIC || !valid(old) || u64_at(old, 16) != id {
            return Err(invalid("undo slot header"));
        }
        return Ok(Some(Some((
            u64_at(old, 8),
            u32::from_le_bytes(old[24..28].try_into().unwrap()),
            u64_at(old, 32),
        ))));
    }
    Ok(None)
}
fn slot_header(id: u64, generation: u64, payload: &[u8]) -> [u8; crate::width::small(SLOT_HEADER)] {
    let mut b = [0; crate::width::small(SLOT_HEADER)];
    b[..8].copy_from_slice(SLOT_MAGIC);
    put(&mut b, 8, generation);
    put(&mut b, 16, id);
    b[24..28].copy_from_slice(&crc32fast::hash(payload).to_le_bytes());
    put(&mut b, 32, u64::MAX);
    seal(&mut b);
    b
}
fn selected(file: &File, g: &Geometry, h: Head, id: u64) -> Result<Option<(u64, u32)>> {
    selected_with_undo(file, g, h, id, None)
}
fn selected_with_undo(
    file: &File,
    g: &Geometry,
    h: Head,
    id: u64,
    undo: Option<(&File, [u8; 16])>,
) -> Result<Option<(u64, u32)>> {
    let mut result = None;
    let mut retired = false;
    for slot in 0..2 {
        let read = read_slot(file, g.at(id, slot)?, id);
        let entry = match read {
            Ok(Some(v)) => Some(v),
            other => {
                if let Some((journal, creation_id)) = undo {
                    match original_slot(journal, creation_id, h, id, slot)? {
                        Some(v) => v,
                        None => other?,
                    }
                } else {
                    other?
                }
            }
        };
        if let Some((generation, crc, until)) = entry {
            retired |= until <= h.generation;
            if generation > 0
                && generation <= h.generation
                && h.generation < until
                && result.is_none_or(|(_, _, old)| generation > old)
            {
                result = Some((slot, crc, generation));
            }
        }
    }
    if result.is_none() && retired {
        return Err(invalid("confirmed slot missing; predecessor is retired"));
    }
    Ok(result.map(|(slot, crc, _)| (slot, crc)))
}
type PageTarget = (u64, [u8; crate::width::small(SLOT_HEADER)]);
fn payload(file: &File, g: &Geometry, h: Head, id: u64) -> Result<(Vec<u8>, PageTarget)> {
    let mut bytes = alloc(g.bytes)?;
    let mut original = [0; crate::width::small(SLOT_HEADER)];
    let target = if let Some((slot, crc)) = selected(file, g, h, id)? {
        let at = g.at(id, slot)?;
        read_at(file, at, &mut original)?;
        read_at(file, add(at, SLOT_HEADER)?, &mut bytes)?;
        if crc32fast::hash(&bytes) != crc {
            return Err(invalid("page payload checksum"));
        }
        1 - slot
    } else {
        0
    };
    Ok((bytes, (target, original)))
}
fn metadata(g: &Geometry, creation_id: [u8; 16], path: &Path) -> [u8; crate::width::small(PAGE)] {
    let mut b = [0; crate::width::small(PAGE)];
    b[..8].copy_from_slice(MAGIC);
    b[8..24].copy_from_slice(&creation_id);
    put(&mut b, 24, g.hash);
    put(&mut b, 32, g.bytes);
    put(&mut b, 40, g.options.rows_per_chunk);
    put(&mut b, 48, path_hash(path));
    put(&mut b, 56, g.chunk_bytes);
    seal(&mut b);
    b
}
fn inspect(file: &File, g: &Geometry, path: &Path) -> Result<[u8; 16]> {
    let mut b = [0; crate::width::small(PAGE)];
    read_at(file, 0, &mut b)?;
    let creation_id = b[8..24].try_into().unwrap();
    if b != metadata(g, creation_id, path) {
        return Err(invalid(
            "reuse mode, schema, geometry, pathname or metadata checksum mismatch",
        ));
    }
    Ok(creation_id)
}
fn sidecar(file: &File, creation_id: [u8; 16]) -> Result<()> {
    let mut b = [0; crate::width::small(PAGE)];
    read_at(file, 0, &mut b)?;
    if b != sidecar_header(creation_id) {
        return Err(invalid("sidecar identity"));
    }
    Ok(())
}
fn sidecar_header(creation_id: [u8; 16]) -> [u8; crate::width::small(PAGE)] {
    let mut b = [0; crate::width::small(PAGE)];
    b[..8].copy_from_slice(MAGIC);
    b[8..24].copy_from_slice(&creation_id);
    seal(&mut b);
    b
}

/// Writer for either ordinary storage (`reuse=false`) or experimental reuse.
/// Dropping a reuse writer discards un-synced changes; `sync` is the publication boundary.
pub struct MatrixWriter {
    inner: WriterInner,
    spec: FormatSpec,
    dims: MatrixDimensions,
    options: MatrixOptions,
    path: PathBuf,
}
enum WriterInner {
    Native(Box<VarlitWriter>),
    Reuse(Box<ReuseWriter>),
}
struct OpenPage {
    bytes: Vec<u8>,
    target: Option<(u64, [u8; 64])>,
    logged: bool,
    dirty: bool,
}
struct LockedFile(File);
impl std::ops::Deref for LockedFile {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}
impl LockedFile {
    fn new(file: File) -> Result<Self> {
        // Reuse the native writer admission: on Windows a whole-file lock is
        // mandatory and would block readers. The existing guard locks only a
        // reserved byte outside every data extent on that platform.
        match crate::file::try_lock_native_guard(&file) {
            Ok(()) => Ok(Self(file)),
            Err(crate::file::WriterGuardLockError::WouldBlock) => {
                Err(io::Error::from(io::ErrorKind::WouldBlock).into())
            }
            Err(crate::file::WriterGuardLockError::Io(error)) => Err(error.into()),
        }
    }
}
impl Drop for LockedFile {
    fn drop(&mut self) {
        let _ = crate::file::unlock_native_guard(&self.0);
    }
}
// Only the one-page cache needs this owner-local presence window. It holds
// 512 useful bitmap bytes, not another cached full page. Materialization limits
// separately charge the window and the transient full-page read/flush scratch.
struct BitmapWindow {
    page: u64,
    start: usize,
    bytes: Vec<u8>,
    dirty: bool,
}
struct ReuseWriter {
    file: LockedFile,
    stage: File,
    journal: File,
    geometry: Geometry,
    creation_id: [u8; 16],
    head: Head,
    rows: u64,
    count: u64,
    pages: BTreeMap<u64, OpenPage>,
    eviction: VecDeque<u64>,
    hot: [Option<(u64, OpenPage)>; 2],
    hot_last: usize,
    bitmap_window: Option<BitmapWindow>,
    poisoned: bool,
    publishing: Option<u64>,
    notify: Arc<AtomicU64>,
}
impl MatrixWriter {
    /// Creates a new file; the runtime option selects its on-disk format.
    pub fn create(
        spec: FormatSpec,
        path: impl AsRef<Path>,
        dims: MatrixDimensions,
        options: MatrixOptions,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let inner = if !options.reuse {
            WriterInner::Native(crate::fallible::try_box(
                spec.create_writer_with_dims(&path, dims.try_clone()?)?,
            )?)
        } else {
            let geometry = Geometry::new(spec, &dims, options)?;
            let file = LockedFile::new(File::create_new(&path)?)?;
            let path = path.canonicalize()?;
            let creation_id = crate::file::fresh_stream_creation_nonce();
            let stage = File::create_new(companion(&path, ".reuse-work"))?;
            let journal = File::create_new(companion(&path, ".reuse-journal"))?;
            let head = Head {
                generation: 0,
                rows: 0,
                end: HEADER,
            };
            write_at(&file, 0, &metadata(&geometry, creation_id, &path))?;
            write_at(&file, PAGE, &head_bytes(head, creation_id))?;
            write_at(&file, 2 * PAGE, &head_bytes(head, creation_id))?;
            for f in [&stage, &journal] {
                write_at(f, 0, &sidecar_header(creation_id))?;
                crate::durability::sync_all(f, spec.device_flush)?;
            }
            crate::durability::sync_all(&file, spec.device_flush)?;
            crate::file::sync_parent_directory(&path, spec.device_flush)?;
            WriterInner::Reuse(crate::fallible::try_box(ReuseWriter {
                file,
                stage,
                journal,
                geometry,
                creation_id,
                head,
                rows: 0,
                count: 0,
                pages: BTreeMap::new(),
                eviction: VecDeque::new(),
                hot: [None, None],
                hot_last: 0,
                bitmap_window: None,
                poisoned: false,
                publishing: None,
                notify: crate::fallible::try_arc(AtomicU64::new(0))?,
            })?)
        };
        Ok(Self {
            inner,
            spec,
            dims,
            options,
            path: path.canonicalize()?,
        })
    }
    /// Opens a writer and rolls back an interrupted reuse transaction before returning.
    pub fn open(
        spec: FormatSpec,
        path: impl AsRef<Path>,
        dims: MatrixDimensions,
        options: MatrixOptions,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let inner = if !options.reuse {
            WriterInner::Native(crate::fallible::try_box(spec.open_writer(&path)?)?)
        } else {
            let geometry = Geometry::new(spec, &dims, options)?;
            let path = path.canonicalize()?;
            let file = LockedFile::new(crate::primary_file::open_data_file(
                OpenOptions::new().read(true).write(true),
                &path,
            )?)?;
            let creation_id = inspect(&file, &geometry, &path)?;
            let head = read_head(&file, creation_id)?;
            let stage = open_sidecar(&companion(&path, ".reuse-work"))?;
            let journal = open_sidecar(&companion(&path, ".reuse-journal"))?;
            sidecar(&stage, creation_id)?;
            let mut w = ReuseWriter {
                file,
                stage,
                journal,
                geometry,
                creation_id,
                head,
                rows: head.rows,
                count: 0,
                pages: BTreeMap::new(),
                eviction: VecDeque::new(),
                hot: [None, None],
                hot_last: 0,
                bitmap_window: None,
                poisoned: false,
                publishing: None,
                notify: crate::fallible::try_arc(AtomicU64::new(head.generation))?,
            };
            w.recover()?;
            WriterInner::Reuse(crate::fallible::try_box(w)?)
        };
        Ok(Self {
            inner,
            spec,
            dims,
            options,
            path: path.canonicalize()?,
        })
    }
    /// Opens an independent reader. Reuse readers share only a generation notification
    /// with this writer, never their caches. Separately opened/process readers use the
    /// authoritative disk heads and have the same retry correctness contract.
    pub fn reader(&self) -> Result<MatrixReader> {
        let mut r =
            MatrixReader::open(self.spec, &self.path, self.dims.try_clone()?, self.options)?;
        if let (WriterInner::Reuse(w), ReaderInner::Reuse(v)) = (&self.inner, &mut r.inner) {
            if v.creation_id != w.creation_id {
                return Err(invalid("writer pathname was replaced"));
            }
            v.notify = Some(w.notify.clone());
        }
        Ok(r)
    }
    /// Writes and marks one cell present in the next publication.
    pub fn put<T: VarlitMatrixBlock>(&mut self, key: MatrixKey, value: &T) -> Result<()> {
        match &mut self.inner {
            WriterInner::Native(w) => {
                w.write_matrix_cell(key, value)?;
                w.commit_matrix_cell::<T>(key)?;
            }
            WriterInner::Reuse(w) => w.put(key, value)?,
        }
        if T::IMMEDIATE || value.immediate_if() {
            self.sync()?;
        }
        Ok(())
    }
    /// Clears one cell in the next publication.
    pub fn delete<T: VarlitMatrixBlock>(&mut self, key: MatrixKey) -> Result<()> {
        match &mut self.inner {
            WriterInner::Native(w) => w.clear_matrix_cell::<T>(key)?,
            WriterInner::Reuse(w) => w.delete::<T>(key)?,
        }
        if T::IMMEDIATE {
            self.sync()?;
        }
        Ok(())
    }
    /// Durably publishes the batch. Reuse never waits for readers.
    /// An error after publication starts is indeterminate: reopen and inspect; do
    /// not assume rollback or blindly replay non-idempotent application actions.
    pub fn sync(&mut self) -> Result<()> {
        match &mut self.inner {
            WriterInner::Native(w) => {
                w.sync()?;
                Ok(())
            }
            WriterInner::Reuse(w) => {
                if w.poisoned {
                    return Err(MatrixReuseError::Poisoned);
                }
                w.poisoned = true;
                match w.publish() {
                    Ok(()) => {
                        w.poisoned = false;
                        w.publishing = None;
                        Ok(())
                    }
                    Err(source) => match w.publishing {
                        Some(generation) if w.head.generation == generation => {
                            Err(match crate::fallible::try_box(source) {
                                Ok(source) => MatrixReuseError::Published { generation, source },
                                Err(_) => MatrixReuseError::Native(
                                    crate::Error::ErrorContextAllocationFailed {
                                        context: crate::AllocationFailureContext::ReusePublished {
                                            generation,
                                        },
                                    },
                                ),
                            })
                        }
                        Some(generation) => Err(match crate::fallible::try_box(source) {
                            Ok(source) => {
                                MatrixReuseError::PublicationIndeterminate { generation, source }
                            }
                            Err(_) => MatrixReuseError::Native(
                                crate::Error::ErrorContextAllocationFailed {
                                    context:
                                        crate::AllocationFailureContext::ReusePublicationUncertain {
                                            generation,
                                        },
                                },
                            ),
                        }),
                        None => Err(source),
                    },
                }
            }
        }
    }
}

include!("experimental_matrix/reuse_writer.rs");
include!("experimental_matrix/reader.rs");
