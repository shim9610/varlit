// The matrix reader and its page cache.

// Included by `experimental_matrix.rs`, whose module it shares.

/// Independent `Send + !Sync` reader. Reuse reads automatically follow, returning
/// only caller-owned values. A successful range call is from one generation.
///
/// ```compile_fail
/// use varlit_core::experimental_matrix::MatrixReader;
/// fn require_sync<T: Sync>() {}
/// require_sync::<MatrixReader>();
/// ```
pub struct MatrixReader {
    inner: ReaderInner,
    _not_sync: Cell<()>,
}
enum ReaderInner {
    Native(Box<VarlitReader>),
    Reuse(Box<ReuseReader>),
}
struct ReuseReader {
    file: File,
    journal: File,
    geometry: Geometry,
    creation_id: [u8; 16],
    notify: Option<Arc<AtomicU64>>,
    cache: RefCell<Option<CachedPages>>,
}
struct CachedPages {
    generation: u64,
    first: u64,
    count: u64,
    bytes: Vec<u8>,
}
impl MatrixReader {
    /// Opens without taking writer admission. An option/format mismatch is refused.
    pub fn open(
        spec: FormatSpec,
        path: impl AsRef<Path>,
        dims: MatrixDimensions,
        options: MatrixOptions,
    ) -> Result<Self> {
        let inner = if !options.reuse {
            ReaderInner::Native(crate::fallible::try_box(spec.open_reader(path)?)?)
        } else {
            let geometry = Geometry::new(spec, &dims, options)?;
            let path = path.as_ref().canonicalize()?;
            let file =
                crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), &path)?;
            let creation_id = inspect(&file, &geometry, &path)?;
            geometry
                .spec
                .read_limits
                .check(ReadLimitKey::FileLen, file.metadata()?.len())?;
            read_head(&file, creation_id)?;
            ReaderInner::Reuse(crate::fallible::try_box(ReuseReader {
                journal: crate::primary_file::open_data_file(
                    std::fs::OpenOptions::new().read(true),
                    companion(&path, ".reuse-journal"),
                )?,
                file,
                geometry,
                creation_id,
                notify: None,
                cache: RefCell::new(None),
            })?)
        };
        Ok(Self {
            inner,
            _not_sync: Cell::new(()),
        })
    }
    /// Reads one cell; reuse readers retry automatically when its generation changes.
    /// Decodes into `out`, reusing what it owns.
    pub fn get<T: VarlitMatrixBlock>(&self, key: MatrixKey, out: &mut T) -> Result<()> {
        match &self.inner {
            ReaderInner::Native(r) => Ok(r.read_matrix_cell(key, out)?),
            ReaderInner::Reuse(r) => {
                let b = r.geometry.block::<T>()?;
                let bytes = r.read(b, key, 1)?;
                Ok(Decoder::decode_from_slice_limited_into(
                    &bytes,
                    T::ENDIAN.unwrap_or(r.geometry.spec.endian),
                    r.decode_budget(bytes.len() as u64)?,
                    out,
                )?)
            }
        }
    }
    /// Copies a contiguous range in declaration order. On a decode error discard
    /// the output. Reuse validates one generation for the complete range.
    pub fn read_run_into<T: VarlitMatrixBlock>(
        &self,
        start: MatrixKey,
        out: &mut [T],
    ) -> Result<()> {
        match &self.inner {
            ReaderInner::Native(r) => Ok(r.read_matrix_run_into(start, out)?),
            ReaderInner::Reuse(r) => {
                let b = r.geometry.block::<T>()?;
                let bytes = r.read(b, start, out.len() as u64)?;
                let output = mul(out.len() as u64, std::mem::size_of::<T>() as u64)?;
                let mut budget = r.decode_budget(add(bytes.len() as u64, output)?)?;
                for (dest, part) in out
                    .iter_mut()
                    .zip(bytes.chunks(crate::width::index(b.stride)?))
                {
                    *dest = Decoder::decode_from_slice_accounted(
                        part,
                        T::ENDIAN.unwrap_or(r.geometry.spec.endian),
                        &mut budget,
                    )?;
                }
                Ok(())
            }
        }
    }
    /// Explicit follow remains available when reuse is disabled. With reuse it
    /// returns the disk publication number; ordinary reads already auto-follow.
    pub fn follow(&mut self) -> Result<u64> {
        match &mut self.inner {
            ReaderInner::Native(r) => Ok(r.follow()?),
            ReaderInner::Reuse(r) => Ok(read_head(&r.file, r.creation_id)?.generation),
        }
    }
}
impl ReuseReader {
    fn window_bytes(&self) -> u64 {
        let pair = self.geometry.stride * 2;
        // No retention still uses one pair as scratch. Bulk reads coalesce up
        // to 256 KiB, independent of logical chunk/file size.
        let limit = self.geometry.material_limit;
        self.geometry
            .options
            .cache_bytes
            .min(limit / 4)
            .clamp(pair, (256 * 1024).max(pair))
    }
    fn copy_bytes(&self, h: Head, mut at: u64, mut out: &mut [u8]) -> Result<()> {
        let g = &self.geometry;
        while !out.is_empty() {
            let id = at / g.bytes;
            let local = crate::width::index(at % g.bytes)?;
            let take = out.len().min(crate::width::index(g.bytes)? - local);
            let mut cache = self.cache.borrow_mut();
            if !cache.as_ref().is_some_and(|c| {
                c.generation == h.generation && c.first <= id && id - c.first < c.count
            }) {
                *cache = None;
                let wanted = (local as u64 + out.len() as u64).div_ceil(g.bytes);
                let count = wanted.min(self.window_bytes() / (2 * g.stride)).max(1);
                let mut bytes = alloc(mul(count, mul(2, g.stride)?)?)?;
                // The last inactive payload may not exist yet. Read up to the
                // captured confirmed extent, leaving never-allocated slots zero.
                let start = g.at(id, 0)?;
                let read =
                    crate::width::index(h.end.saturating_sub(start).min(bytes.len() as u64))?;
                if read > 0 {
                    read_at(&self.file, start, &mut bytes[..read])?;
                }
                *cache = Some(CachedPages {
                    generation: h.generation,
                    first: id,
                    count,
                    bytes,
                });
            }
            let c = cache.as_ref().unwrap();
            let base = crate::width::index((id - c.first) * 2 * g.stride)?;
            let mut result = None;
            let mut retired = false;
            for slot in 0..2 {
                let offset = base + crate::width::index(slot)? * crate::width::index(g.stride)?;
                let header = &c.bytes[offset..offset + crate::width::small(SLOT_HEADER)];
                let parsed = parse_slot(header, id);
                let entry = match parsed {
                    Ok(Some(v)) => Some(v),
                    other => match original_slot(&self.journal, self.creation_id, h, id, slot)? {
                        Some(v) => v,
                        None => other?,
                    },
                };
                if let Some((generation, crc, until)) = entry {
                    retired |= until <= h.generation;
                    if generation > 0
                        && generation <= h.generation
                        && h.generation < until
                        && result.is_none_or(|(_, _, old)| generation > old)
                    {
                        result = Some((offset + crate::width::small(SLOT_HEADER), crc, generation));
                    }
                }
            }
            if let Some((offset, crc, _)) = result {
                let bytes = &c.bytes[offset..offset + crate::width::index(g.bytes)?];
                if crc32fast::hash(bytes) != crc {
                    return Err(invalid("page payload checksum"));
                }
                out[..take].copy_from_slice(&bytes[local..local + take]);
            } else if retired {
                return Err(invalid("confirmed page missing; predecessor is retired"));
            } else {
                out[..take].fill(0);
            }
            // Test-only cut inside the copy, after releasing the private cache borrow.
            // This allows a publisher to reuse both slots before the range completes.
            drop(cache);
            #[cfg(feature = "__test-fault-injection")]
            fault("matrix_reuse.page_copied")?;
            at += take as u64;
            out = &mut out[take..];
        }
        Ok(())
    }
    fn decode_budget(&self, used: u64) -> Result<u64> {
        let limit = self
            .geometry
            .spec
            .read_limits
            .require(ReadLimitKey::MaterializedBytes)?
            .unwrap_or(u64::MAX);
        // A bounded read window, one scratch bitmap page and an undo payload.
        let used = add(
            used,
            add(self.window_bytes(), mul(self.geometry.bytes, 2)?)?,
        )?;
        limit
            .checked_sub(used)
            .ok_or(MatrixReuseError::Limit("reader working memory"))
    }
    fn read(&self, b: &Block, start: MatrixKey, count: u64) -> Result<Vec<u8>> {
        self.geometry.locate(b, start)?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let first = add(mul(start.scan, b.cols)?, start.ch)?;
        let end = add(first, count)?;
        if let Some(rows) = self.geometry.fixed_rows
            && end > mul(rows, b.cols)?
        {
            return Err(invalid("range exceeds fixed extent"));
        }
        let bytes = mul(count, b.stride)?;
        self.decode_budget(bytes)?;
        let mut out = alloc(bytes)?;
        let attempts = self.geometry.options.read_retries;
        let mut last_error = None;
        for _ in 0..attempts {
            let signal = self.notify.as_ref().map(|s| s.load(Ordering::Acquire));
            let before = read_head(&self.file, self.creation_id)?;
            let result = (|| {
                if end > mul(before.rows, b.cols)? {
                    return Err(MatrixReuseError::Missing);
                }
                let cells = mul(self.geometry.options.rows_per_chunk, b.cols)?;
                let mut ordinal = first;
                let mut written = 0usize;
                while ordinal < end {
                    let id = ordinal / cells;
                    let local = ordinal % cells;
                    let take = (end - ordinal).min(cells - local);
                    let base = mul(id, self.geometry.chunk_bytes)?;
                    // Presence is paged independently, so value-only overwrites never
                    // rewrite the bitmap. Check at most one bitmap page at a time.
                    let mut cell = local;
                    while cell < local + take {
                        let bit_at = add(base, add(b.bitmap, cell / 8)?)?;
                        let bit_len = ((local + take).div_ceil(8) - cell / 8)
                            .min(self.geometry.bytes - bit_at % self.geometry.bytes);
                        let mut bits = alloc(bit_len)?;
                        self.copy_bytes(before, bit_at, &mut bits)?;
                        let stop = (local + take).min((cell / 8 + bit_len) * 8);
                        for (i, byte) in bits.iter().enumerate() {
                            let lo = if i == 0 { cell % 8 } else { 0 };
                            let hi = if i + 1 == bits.len() {
                                (stop - 1) % 8 + 1
                            } else {
                                8
                            };
                            #[allow(
                                clippy::cast_possible_truncation,
                                reason = "lo < hi <= 8, so the mask is below 256"
                            )]
                            let mask = ((1u16 << hi) - (1u16 << lo)) as u8;
                            if byte & mask != mask {
                                return Err(MatrixReuseError::Missing);
                            }
                        }
                        cell = stop;
                    }
                    let at = add(base, add(b.slots, mul(local, b.stride)?)?)?;
                    let len = crate::width::index(mul(take, b.stride)?)?;
                    self.copy_bytes(before, at, &mut out[written..written + len])?;
                    written += len;
                    ordinal += take;
                }
                Ok(())
            })();
            fault("matrix_reuse.read_copied")?;
            let after = read_head(&self.file, self.creation_id)?;
            let signal_after = self.notify.as_ref().map(|s| s.load(Ordering::Acquire));
            if before == after && signal == signal_after {
                match result {
                    Ok(()) => {
                        if self.cache.borrow().as_ref().is_some_and(|c| {
                            c.bytes.len() as u64 > self.geometry.options.cache_bytes
                        }) {
                            *self.cache.borrow_mut() = None;
                        }
                        return Ok(out);
                    }
                    Err(MatrixReuseError::Missing) => {
                        if self.cache.borrow().as_ref().is_some_and(|c| {
                            c.bytes.len() as u64 > self.geometry.options.cache_bytes
                        }) {
                            *self.cache.borrow_mut() = None;
                        }
                        return Err(MatrixReuseError::Missing);
                    }
                    Err(e) => last_error = Some(e),
                }
            } else {
                last_error = None;
            }
            *self.cache.borrow_mut() = None;
        }
        if let Some(e) = last_error {
            return Err(e);
        }
        Err(MatrixReuseError::Retry { attempts })
    }
}
