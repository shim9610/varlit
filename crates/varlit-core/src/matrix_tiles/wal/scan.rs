// Reading the ring back: checking frames and reporting their entries.

// Included by `wal.rs`, whose module it shares.

/// What [`scan`] reports, in ring order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScanEvent {
    /// An entry of a committed generation.
    Entry(u64, ScannedEntry),
    /// The on-disk index of a committed generation: its ranges staged after
    /// the generation's ring entries, so they win over them.
    Index(u64, IndexRoot),
    /// Generation `.0` committed; its last frame ends at ring offset `.1`.
    Committed(u64, u64),
    /// Generation `.0` wrote `.2` bytes straight to the file at `.1`, whose
    /// CRC32 is `.3`.
    Check(u64, u64, u32, u32),
}

/// One entry of a scanned frame: where its bytes go and where they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScannedEntry {
    pub target: u64,
    /// Logical offset of the bytes inside the ring.
    pub at: u64,
    pub len: u32,
}

/// What a scan found: committed generations and where the ring ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScanEnd {
    /// The newest committed generation seen (or the start generation - 1).
    pub published: u64,
    /// Ring offset just past its commit frame.
    pub head: u64,
    /// Ring offset where its frames start: just past the commit frame of
    /// the generation before it, or where the scan started. A wrap marker
    /// of the generation, or the unused end of a segment, may lie there.
    pub start: u64,
    /// The longest file length a frame of a committed generation depends on
    /// (`requires`), `0` when none was seen.
    pub requires: u64,
}

/// Reads `[pos, end)` front to back through a caller's buffer, hashing every
/// byte it passes: into `digest` when there is one, else into `hasher`. A
/// read error ends the stream like its end does: a scan treats both as the
/// end of what the ring proves.
struct Stream<'b> {
    pos: u64,
    end: u64,
    buf: &'b mut [u8],
    /// Buffered bytes `[lo, hi)` start at file offset `buf_at`.
    lo: usize,
    hi: usize,
    hasher: crc32fast::Hasher,
    digest: Option<Digest64>,
}

/// Whether a read of the ring brought bytes. One that ended past the end of
/// the file, or that the source refuses, names no frame. Any other failure of
/// the read says nothing about what the ring holds and is returned: taken for
/// the end of the ring, it made a writer's open forget the publications after
/// it and clear them away.
fn held(read: Result<()>) -> Result<bool> {
    match read {
        Ok(()) => Ok(true),
        Err(Error::Io(error)) if error.kind() != std::io::ErrorKind::UnexpectedEof => {
            Err(Error::Io(error))
        }
        Err(_) => Ok(false),
    }
}

impl<'b> Stream<'b> {
    fn new(start: u64, end: u64, buf: &'b mut [u8]) -> Self {
        Self {
            pos: start,
            end,
            buf,
            lo: 0,
            hi: 0,
            hasher: crc32fast::Hasher::new(),
            digest: None,
        }
    }

    fn fill<S: TileSource + ?Sized>(&mut self, source: &S) -> Result<bool> {
        let n = crate::width::bounded(self.end - self.pos, self.buf.len());
        if n == 0 || !held(source.read_at(self.pos, &mut self.buf[..n]))? {
            return Ok(false);
        }
        self.lo = 0;
        self.hi = n;
        Ok(true)
    }

    /// Passes `n` bytes, copying them into `out` when given.
    fn advance<S: TileSource + ?Sized>(
        &mut self,
        source: &S,
        mut n: u64,
        mut out: Option<&mut [u8]>,
    ) -> Result<bool> {
        if self.end - self.pos < n {
            return Ok(false);
        }
        let mut written = 0usize;
        while n > 0 {
            if self.lo == self.hi && !self.fill(source)? {
                return Ok(false);
            }
            let take = crate::width::bounded(n, self.hi - self.lo);
            let bytes = &self.buf[self.lo..self.lo + take];
            match self.digest.as_mut() {
                Some(digest) => digest.update(bytes),
                None => self.hasher.update(bytes),
            }
            if let Some(out) = out.as_deref_mut() {
                out[written..written + take].copy_from_slice(bytes);
            }
            written += take;
            self.lo += take;
            self.pos += take as u64;
            n -= take as u64;
        }
        Ok(true)
    }

    fn take<S: TileSource + ?Sized>(&mut self, source: &S, out: &mut [u8]) -> Result<bool> {
        self.advance(source, out.len() as u64, Some(out))
    }
}

/// An entry header taken from a frame with `remaining` body bytes after it:
/// `(target, len)` when all its bytes lie inside the body.
pub(crate) fn stream_entry(
    header: &[u8; crate::width::small(ENTRY_HEADER)],
    remaining: u64,
) -> Option<(u64, u32)> {
    let target = u64::from_le_bytes(header[..8].try_into().expect("eight"));
    let len = u32::from_le_bytes(header[8..12].try_into().expect("four"));
    (u64::from(len) <= remaining).then_some((target, len))
}

/// What a scan calls for each event, with the source it reads.
type ScanVisit<'v, S> = dyn FnMut(&mut S, ScanEvent) -> Result<()> + 'v;

/// What one checked frame is.
enum Checked {
    /// A wrap marker whose stored CRC32 is `crc`: the scan continues where
    /// the ring goes on after the marker's segment.
    Wrap { crc: u32 },
    /// A frame of `generation`, ending where the next one starts, whose
    /// stored CRC32 is `crc`.
    Frame {
        generation: u64,
        commit: bool,
        next: u64,
        requires: u64,
        len: u64,
        crc: u32,
    },
}

/// What every frame check of one scan shares: the ring, the logical length
/// of the file the frames' entries may point into, and how the ring's
/// frames are checked.
#[derive(Clone, Copy)]
struct Frames {
    ring: Ring,
    available: u64,
    rule: FrameRule,
}

/// Where a frame check stands in its generation: the generation a frame
/// must name, and what its checksum follows ([`frame_hasher`]): `None` for
/// the first frame of a generation.
#[derive(Clone, Copy)]
struct Expected {
    generation: u64,
    link: Option<u32>,
}

/// Checks the frame at ring offset `at`: header, sequence, bounds, entries
/// and checksum, streamed through `scratch`. With `report`, every entry and
/// the index of the frame are passed to it as they are read; the scan only
/// reports frames it already checked once. `None` ends the scan.
fn check_frame<S: TileSource + ?Sized>(
    source: &mut S,
    frames: Frames,
    at: u64,
    expected: Expected,
    max_gen: u64,
    scratch: &mut [u8],
    mut report: Option<&mut ScanVisit<'_, S>>,
) -> Result<Option<Checked>> {
    let Frames {
        ring,
        available,
        rule,
    } = frames;
    let mut header = [0u8; crate::width::small(FRAME_HEADER)];
    if at >= ring.area()
        || !held(source.read_at(ring.at(at), &mut header))?
        || &header[0..4] != FRAME_MAGIC
    {
        return Ok(None);
    }
    let flags = u32::from_le_bytes(header[4..8].try_into().expect("four"));
    let generation = u64::from_le_bytes(header[8..16].try_into().expect("eight"));
    let len = u64::from(u32::from_le_bytes(header[16..20].try_into().expect("four")));
    let count = u32::from_le_bytes(header[20..24].try_into().expect("four"));
    let requires = u64::from_le_bytes(header[24..32].try_into().expect("eight"));
    // A frame pointing past the end of the file depends on records that are
    // not there: a recovery cut them off (a primary is cut back to its last
    // acknowledged sync), so the frame never counted.
    if requires > available
        || flags & !(FRAME_COMMIT | FRAME_WRAP | FRAME_INDEX | FRAME_CHECKS) != 0
    {
        return Ok(None);
    }
    let Some(next) = ring.after_frame(at, len) else {
        return Ok(None);
    };
    if generation != expected.generation || generation > max_gen {
        return Ok(None);
    }
    let start = ring.at(at);
    let body_end = start + len - 4;
    // The link and the header go into the CRC32; the bytes after the
    // header go into it too, or under a rule that digests them into the
    // digest that the CRC32 then covers.
    let mut head = frame_hasher(expected.link);
    head.update(&header);
    let mut stream = Stream::new(start + FRAME_HEADER, body_end, scratch);
    if rule.digests() {
        stream.digest = Some(Digest64::new());
    } else {
        stream.hasher = head.clone();
    }
    let mut index = None;
    if flags & FRAME_WRAP != 0 {
        if count != 0 || flags != FRAME_WRAP {
            return Ok(None);
        }
    } else if flags & FRAME_INDEX != 0 {
        let mut descriptor = [0u8; crate::width::small(INDEX_DESCRIPTOR)];
        if len != INDEX_FRAME_LEN || count != 0 || !stream.take(&*source, &mut descriptor)? {
            return Ok(None);
        }
        let Some(root) = IndexRoot::decode(&descriptor) else {
            return Ok(None);
        };
        index = Some(root);
    } else if flags & FRAME_CHECKS != 0 {
        if flags != FRAME_CHECKS {
            return Ok(None);
        }
        for _ in 0..count {
            let mut entry = [0u8; crate::width::small(CHECK_ENTRY)];
            if !stream.take(&*source, &mut entry)? {
                return Ok(None);
            }
            let target = u64::from_le_bytes(entry[..8].try_into().expect("eight"));
            let len = u32::from_le_bytes(entry[8..12].try_into().expect("four"));
            let crc = u32::from_le_bytes(entry[12..16].try_into().expect("four"));
            if target
                .checked_add(u64::from(len))
                .is_none_or(|end| end > available)
            {
                return Ok(None);
            }
            if let Some(report) = report.as_deref_mut() {
                report(source, ScanEvent::Check(generation, target, len, crc))?;
            }
        }
    } else {
        for _ in 0..count {
            let mut entry = [0u8; crate::width::small(ENTRY_HEADER)];
            if !stream.take(&*source, &mut entry)? {
                return Ok(None);
            }
            let Some((target, n)) = stream_entry(&entry, stream.end - stream.pos) else {
                return Ok(None);
            };
            // An entry rewrites bytes the file held when it was staged, so
            // its range lies inside the file. One that does not was never
            // written by a writer: replayed, it would be written past the
            // end of the file.
            if target
                .checked_add(u64::from(n))
                .is_none_or(|end| end > available)
            {
                return Ok(None);
            }
            let bytes_at = stream.pos;
            if !stream.advance(&*source, u64::from(n), None)? {
                return Ok(None);
            }
            if let Some(report) = report.as_deref_mut() {
                report(
                    source,
                    ScanEvent::Entry(
                        generation,
                        ScannedEntry {
                            target,
                            at: bytes_at,
                            len: n,
                        },
                    ),
                )?;
            }
        }
    }
    // Padding up to the checksum.
    let rest = stream.end - stream.pos;
    if !stream.advance(&*source, rest, None)? {
        return Ok(None);
    }
    let mut stored = [0u8; 4];
    if !held(source.read_at(body_end, &mut stored))? {
        return Ok(None);
    }
    let crc = u32::from_le_bytes(stored);
    let computed = match stream.digest {
        Some(digest) => BodySum::Digest(digest).check(head),
        None => stream.hasher.finalize(),
    };
    if computed != crc {
        return Ok(None);
    }
    if let (Some(root), Some(report)) = (index, report) {
        report(source, ScanEvent::Index(generation, root))?;
    }
    Ok(Some(if flags & FRAME_WRAP != 0 {
        Checked::Wrap { crc }
    } else {
        Checked::Frame {
            generation,
            commit: flags & FRAME_COMMIT != 0,
            next,
            requires,
            len,
            crc,
        }
    }))
}

/// Reads committed frames from ring offset `from`, whose first frame has
/// generation `first_gen` and is the first frame of that generation,
/// reporting every entry and index of every **committed** generation and
/// each commit, in ring order. Stops at the first frame that is torn,
/// foreign, out of sequence or, under `rule` [`FrameRule::Chained`], does
/// not follow the frame read before it in its generation. Frames of a
/// generation that never committed are not reported.
///
/// `max_gen` bounds what is reported (a reader stops at its snapshot).
/// Frames stream through `scratch`: a generation's frames are checked as
/// they are read and read again, to report them, once its commit frame
/// proves it whole. Nothing is allocated.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan<S: TileSource + ?Sized>(
    source: &mut S,
    ring: Ring,
    rule: FrameRule,
    from: u64,
    first_gen: u64,
    max_gen: u64,
    scratch: &mut [u8],
    visit: &mut dyn FnMut(&mut S, ScanEvent) -> Result<()>,
) -> Result<ScanEnd> {
    scan_frames(
        source,
        Frames {
            ring,
            available: source.len()?,
            rule,
        },
        from,
        first_gen,
        max_gen,
        scratch,
        true,
        visit,
    )
}

/// As [`scan`], reporting only each commit ([`ScanEvent::Committed`]): for
/// a caller that wants where generations end and not what they hold. A
/// generation's frames are checked as they are read and not read again.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_commits<S: TileSource + ?Sized>(
    source: &mut S,
    ring: Ring,
    rule: FrameRule,
    from: u64,
    first_gen: u64,
    max_gen: u64,
    scratch: &mut [u8],
    visit: &mut dyn FnMut(&mut S, ScanEvent) -> Result<()>,
) -> Result<ScanEnd> {
    scan_frames(
        source,
        Frames {
            ring,
            available: source.len()?,
            rule,
        },
        from,
        first_gen,
        max_gen,
        scratch,
        false,
        visit,
    )
}

/// The scan behind [`scan`] and [`scan_commits`]: with `entries`, a
/// committed generation's frames are read again to report what they hold.
#[allow(clippy::too_many_arguments)]
fn scan_frames<S: TileSource + ?Sized>(
    source: &mut S,
    frames: Frames,
    from: u64,
    first_gen: u64,
    max_gen: u64,
    scratch: &mut [u8],
    entries: bool,
    visit: &mut dyn FnMut(&mut S, ScanEvent) -> Result<()>,
) -> Result<ScanEnd> {
    let ring = frames.ring;
    let mut at = from;
    let mut published = first_gen.saturating_sub(1);
    let mut head = from;
    let mut start = from;
    let mut current: Option<u64> = None;
    // What the next frame of the generation being read follows: nothing
    // at its first frame, which may be a wrap marker.
    let mut link: Option<u32> = None;
    // Where the frames of the generation being read start: just past the
    // commit frame before them.
    let mut gen_start = from;
    // What the committed frames depend on, and with them the ones read since.
    let mut requires = 0u64;
    let mut open_requires = 0u64;
    let mut walked = 0u64;
    loop {
        if walked >= ring.area() {
            break;
        }
        if ring.seg_end(at) - at < FRAME_MIN {
            walked += ring.seg_end(at) - at;
            at = ring.next_start(at);
            continue;
        }
        let expected = Expected {
            generation: current.unwrap_or(published + 1),
            link,
        };
        let Some(checked) = check_frame(source, frames, at, expected, max_gen, scratch, None)?
        else {
            break;
        };
        match checked {
            Checked::Wrap { crc } => {
                walked += ring.seg_end(at) - at;
                at = ring.next_start(at);
                link = frames.rule.link(crc);
                continue;
            }
            Checked::Frame {
                generation,
                commit,
                next,
                requires: needs,
                len,
                crc,
            } => {
                walked += len;
                open_requires = open_requires.max(needs);
                at = next;
                if commit {
                    if entries
                        && !replay(source, frames, gen_start, at, generation, scratch, visit)?
                    {
                        break;
                    }
                    visit(source, ScanEvent::Committed(generation, at))?;
                    published = generation;
                    requires = open_requires;
                    start = gen_start;
                    head = at;
                    gen_start = at;
                    current = None;
                    link = None;
                } else {
                    current = Some(generation);
                    link = frames.rule.link(crc);
                }
            }
        }
        if at == from {
            break;
        }
    }
    Ok(ScanEnd {
        published,
        head,
        start,
        requires,
    })
}

/// The logical file length what the ring at `ring` (payload offset, length)
/// has published depends on: storage records that start at or past it were
/// appended for a publication that never committed, and nothing names them.
/// `None` when the ring does not say; `u64::MAX`, more than any file holds,
/// when it no longer has frames its header names published.
///
/// Outside a region file (`region` false) an application's records may lie
/// beside the storage, and only writers that know this length record them in
/// it: a ring earlier releases also write to does not say.
///
/// The newest header records the length as of its writing. The header is not
/// durable when a publication is acknowledged, so the frames after the tail
/// it names count too: an older header keeps every frame published since.
/// The header a ring is created with names no length, and until the next one
/// is durable the frames alone tell.
///
/// A header that records `enough` answers by itself, and the frames are not
/// read.
pub(crate) fn acknowledged_len(
    source: &dyn TileSource,
    ring: (u64, u64),
    region: bool,
    enough: u64,
) -> Result<Option<u64>> {
    let ring = Ring::within(ring.0, ring.1, source)?;
    let (header, recorded) = ring.read_header_with_len(source)?;
    let said = region || header.rule == FrameRule::Digested;
    if !said || !header.fits(ring.area()) {
        return Ok(None);
    }
    if recorded >= enough {
        return Ok(Some(recorded));
    }
    let mut source = source;
    let mut scratch = [0u8; 4096];
    let end = scan_commits(
        &mut source,
        ring,
        header.rule,
        header.tail,
        header.checkpointed + 1,
        u64::MAX,
        &mut scratch,
        &mut |_, _| Ok(()),
    )?;
    if end.published < header.published {
        // Frames the header knows published are gone: whatever the file still
        // holds, it is less than they depend on.
        return Ok(Some(u64::MAX));
    }
    let len = recorded.max(end.requires);
    Ok((len != 0).then_some(len))
}

/// Reads the frames of `generation` from `start` up to `end` again,
/// reporting their entries. `false` when a frame no longer checks out: the
/// ring changed under a reader since the first read, which its header shows.
fn replay<S: TileSource + ?Sized>(
    source: &mut S,
    frames: Frames,
    start: u64,
    end: u64,
    generation: u64,
    scratch: &mut [u8],
    visit: &mut dyn FnMut(&mut S, ScanEvent) -> Result<()>,
) -> Result<bool> {
    let ring = frames.ring;
    let mut at = start;
    let mut link = None;
    for _ in 0..=ring.area() / FRAME_MIN {
        if at == end {
            return Ok(true);
        }
        if ring.seg_end(at) - at < FRAME_MIN {
            at = ring.next_start(at);
            continue;
        }
        let report: &mut ScanVisit<'_, S> = &mut *visit;
        let expected = Expected { generation, link };
        match check_frame(
            source,
            frames,
            at,
            expected,
            generation,
            scratch,
            Some(report),
        )? {
            None => return Ok(false),
            Some(Checked::Wrap { crc }) => {
                at = ring.next_start(at);
                link = frames.rule.link(crc);
            }
            Some(Checked::Frame { next, crc, .. }) => {
                at = next;
                link = frames.rule.link(crc);
            }
        }
    }
    Ok(false)
}
