// Stream spec checks, roots, positions and chunk anchors.

// Included by `stream.rs`, whose module it shares.

/// A plain stream has no matrix engine, no keyed-storage heap and no log
/// region, so the public stream entry points refuse a format declaring
/// matrix blocks, keyed storage or `log_storage: region`. A stream writer
/// would otherwise append keyed blocks or region records as ordinary
/// records and leave a file whose keyed storage or region cannot be opened.
fn refuse_matrix_stream(spec: FormatSpec) -> Result<()> {
    // A stream writer writes no chain; a chained format is written with the
    // native handles.
    if spec.has_matrix_blocks()
        || spec.keyed_storage.is_some()
        || spec.hash_chain().is_some()
        || matches!(spec.log_storage, crate::LogStorage::Region)
    {
        return Err(Error::StreamingUnsupported);
    }
    Ok(())
}

/// Lets a stream writer's file handle publish into the file's `VPUB` block,
/// when it has one (every stream-created file does; older ones do not).
fn adopt_published_end(file: &mut PrimaryFile, header_len: u64, extensions: &[u8]) -> Result<()> {
    if let Some(slots_at) = crate::file::published_end_slots_at(header_len, extensions)? {
        file.adopt_writer_published(slots_at)?;
    }
    Ok(())
}

fn stream_spec(spec: FormatSpec, options: StreamOptions, create: bool) -> Result<FormatSpec> {
    let spec = spec
        .with_resource_limits(options.limits)
        .resolve_entrypoint();
    spec.validate()?;
    let _ = create;
    if spec.commit_policy.is_transaction_marker()
        || spec.index_policy.checkpoint_on_flush
        || spec.layout.preset != LayoutPreset::VarlitNative
    {
        return Err(Error::StreamingUnsupported);
    }
    if !matches!(
        spec.commit_policy,
        CommitPolicy::None | CommitPolicy::RecordFooter
    ) {
        return Err(Error::StreamingUnsupported);
    }
    Ok(spec)
}

/// Derives the batch summary that *will* describe `summary` once `records` are
/// published, without touching `summary`.
///
/// This is deliberately a pure function rather than an in-place update: every
/// fallible step (all of it checked arithmetic) has to run *before* the native
/// write, so that the only thing left after publication is an infallible
/// assignment. An in-place update run after the write could fail with the
/// records already durable, and the caller would then be handed a summary that
/// under-reports what is in the file - which is exactly what
/// `BatchAppendError::written` is relied on to report accurately.
pub(crate) fn next_batch_summary(
    summary: &BatchAppendInfo,
    records: &[(u32, AppendInfo)],
    end_offset: u64,
) -> Result<BatchAppendInfo> {
    let first = records.first().expect("non-empty prepared chunk").1;
    let last = records.last().expect("non-empty prepared chunk").1;
    let mut next = *summary;
    next.first_sequence.get_or_insert(first.sequence);
    next.last_sequence = Some(last.sequence);
    next.records = next
        .records
        .checked_add(u64::try_from(records.len()).map_err(|_| {
            Error::ResourceArithmeticOverflow {
                resource: "batch record count",
            }
        })?)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "batch record count",
        })?;
    next.end_offset = end_offset;
    next.write_calls =
        next.write_calls
            .checked_add(1)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "batch write call count",
            })?;
    Ok(next)
}

fn initial_block_tails(spec: FormatSpec) -> Vec<(u32, Option<StreamTail>)> {
    if !spec.index_policy.block_offset_chain {
        return Vec::new();
    }
    // Allocated once at open and uncharged: both terms are compile-time shape
    // -- the declared block count and a fixed array of internal ids -- so no
    // file content can size this.
    let mut tails = Vec::with_capacity(spec.blocks.len() + INTERNAL_BLOCK_IDS.len());
    tails.extend(spec.blocks.iter().map(|block| (block.id, None)));
    tails.extend(INTERNAL_BLOCK_IDS.map(|block_id| (block_id, None)));
    tails.sort_unstable_by_key(|(block_id, _)| *block_id);
    tails
}

fn set_tail(tails: &mut [(u32, Option<StreamTail>)], block_id: u32, offset: u64, sequence: u64) {
    // `tails` is sorted by block id; see `initial_block_tails`.
    if let Ok(index) = tails.binary_search_by_key(&block_id, |(candidate, _)| *candidate) {
        tails[index].1 = Some(StreamTail {
            block_id,
            record_offset: offset,
            sequence,
        });
    }
}

fn resident_state(spec: FormatSpec) -> StreamResidentState {
    StreamResidentState {
        declared_block_tails: if spec.index_policy.block_offset_chain {
            spec.blocks.len()
        } else {
            0
        },
        retained_record_entries: 0,
        retained_key_entries: 0,
        active_payload_bytes: 0,
    }
}

fn canonical_write_path(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(std::fs::canonicalize(path)?);
    }
    let parent = std::fs::canonicalize(
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(".")),
    )?;
    let name = path
        .file_name()
        .ok_or(Error::InvalidFormatSpec("file path has no name"))?;
    Ok(parent.join(name))
}

/// Where a stream file's durable boundary is read from.
#[derive(Clone, Copy, Debug)]
struct RootSource {
    header_len: u64,
    /// The file's `VPUB` slots; `None` in a file written before the block
    /// existed.
    slots_at: Option<u64>,
}

/// What a stream file's `VPUB` block says about its durable boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamRoot {
    /// The end of the newest sync the writer published.
    Published(u64),
    /// No end is published, so the boundary is found by framing.
    /// `takeover` when a native writer withdrew the end a stream published.
    Scan { takeover: bool },
}

impl RootSource {
    /// Reads both slots once, through any snapshot of the file (the header
    /// precedes every record). A slot a writer is rewriting fails its
    /// checksum and the other one holds, so a concurrent read sees the
    /// previous end at worst.
    ///
    /// `len` is the file's length measured *after* this read: the writer
    /// publishes an end only once the file reaches it, so a later
    /// measurement reaches it too, and one that does not means records were
    /// lost.
    fn read(
        &self,
        snapshot: &SnapshotFile,
        len: impl FnOnce() -> Result<u64>,
    ) -> Result<(StreamRoot, u64)> {
        use crate::published_end::{ACTIVE, SLOT_LEN, decode_slot};
        let Some(slots_at) = self.slots_at else {
            return Ok((StreamRoot::Scan { takeover: false }, len()?));
        };
        let mut slots = [0u8; 2 * SLOT_LEN];
        snapshot.read_exact_at(slots_at, &mut slots)?;
        let len = len()?;
        let mut newest: Option<crate::published_end::Slot> = None;
        for bytes in slots.as_chunks::<SLOT_LEN>().0 {
            if let Some(slot) = decode_slot(bytes)
                && newest.is_none_or(|held| slot.seq > held.seq)
            {
                newest = Some(slot);
            }
        }
        let root = match newest {
            Some(slot) if slot.flags & ACTIVE != 0 => {
                // A published end is durable: a file that no longer reaches
                // it lost acknowledged records.
                if slot.end < self.header_len || slot.end > len {
                    return Err(Error::CorruptTail {
                        offset: slot.end.min(len),
                    });
                }
                StreamRoot::Published(slot.end)
            }
            Some(_) => StreamRoot::Scan { takeover: true },
            None => StreamRoot::Scan { takeover: false },
        };
        Ok((root, len))
    }
}

/// What framing a stream's records keeps track of on the way to its
/// boundary.
trait Track {
    fn see(&mut self, entry: &crate::RecordIndexEntry) -> Result<()>;
    /// Forgets everything seen, for a walk that starts over from the header.
    fn forget(&mut self);
}

/// A reader's walk: only where it ends matters.
struct NoPosition;

impl Track for NoPosition {
    fn see(&mut self, _entry: &crate::RecordIndexEntry) -> Result<()> {
        Ok(())
    }
    fn forget(&mut self) {}
}

/// A follow's walk: how many records it adopts.
struct CountPosition(u64);

impl Track for CountPosition {
    fn see(&mut self, _entry: &crate::RecordIndexEntry) -> Result<()> {
        self.0 += 1;
        Ok(())
    }
    fn forget(&mut self) {
        self.0 = 0;
    }
}

/// A writer's walk: the state it appends from.
struct StreamPosition {
    record_count: u64,
    sequence: Option<u64>,
    block_tails: Vec<(u32, Option<StreamTail>)>,
}

impl StreamPosition {
    fn initial(spec: FormatSpec) -> Self {
        Self {
            record_count: 0,
            sequence: Some(0),
            block_tails: initial_block_tails(spec),
        }
    }

    /// Holds the count of records seen so far, the ones an anchor's summary
    /// stands for included, to `max_records`.
    fn check_record_limit(&self, spec: FormatSpec) -> Result<()> {
        spec.read_limits
            .check(crate::format::ReadLimitKey::Records, self.record_count)
    }

    /// Takes the stream summary of the newest intact anchor before `root`
    /// and returns where framing resumes: that anchor's spanning record, or
    /// the header when no anchor before `root` carries one. Looks at a few
    /// anchors at most; the framing after the one it takes covers the rest.
    fn resume_from_anchor(
        &mut self,
        file: &PrimaryFile,
        header_len: u64,
        root: u64,
    ) -> Result<u64> {
        const TRIES: u32 = 4;
        let Some(layout) = file.layout() else {
            return Ok(header_len);
        };
        let mut bytes = [0u8; 4096];
        let mut k = layout.anchors_before(root);
        for _ in 0..TRIES {
            if k == 0 {
                break;
            }
            if let Some((anchor, len)) = file.anchor_into(k, &mut bytes)?
                && anchor.record_start >= header_len
                && anchor.record_end <= root
            {
                self.forget();
                let mut fits = true;
                let tails = &mut self.block_tails;
                let summary = crate::anchor::StreamSummary::decode(
                    &bytes[..len],
                    header_len,
                    anchor.record_start,
                    |block_id, record_offset, sequence| match tails
                        .binary_search_by_key(&block_id, |(id, _)| *id)
                    {
                        Ok(index) => {
                            tails[index].1 = Some(StreamTail {
                                block_id,
                                record_offset,
                                sequence,
                            });
                        }
                        Err(_) => fits = false,
                    },
                );
                if let Some(summary) = summary
                    && fits
                    && summary.next_sequence == anchor.sequence
                {
                    self.record_count = summary.records_before;
                    self.sequence = Some(summary.next_sequence);
                    return Ok(anchor.record_start);
                }
            }
            k -= 1;
        }
        self.forget();
        Ok(header_len)
    }
}

impl Track for StreamPosition {
    fn see(&mut self, entry: &crate::RecordIndexEntry) -> Result<()> {
        if self.sequence.is_none_or(|next| entry.sequence < next) {
            return Err(Error::CorruptTail {
                offset: entry.record_offset,
            });
        }
        self.sequence = entry.sequence.checked_add(1);
        self.record_count =
            self.record_count
                .checked_add(1)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "record count",
                })?;
        if entry.block_id != crate::sync_marker::SYNC_BLOCK_ID {
            set_tail(
                &mut self.block_tails,
                entry.block_id,
                entry.record_offset,
                entry.sequence,
            );
        }
        Ok(())
    }

    fn forget(&mut self) {
        self.record_count = 0;
        self.sequence = Some(0);
        for (_, tail) in &mut self.block_tails {
            *tail = None;
        }
    }
}

/// Frames the records in `[from, until)`, handing each to `track`, and
/// returns the end of the last one: `until`, unless a record before it does
/// not frame. Storage errors are returned; a record that does not frame
/// ends the walk.
fn frame_until(
    spec: FormatSpec,
    physical: &SnapshotFile,
    header_len: u64,
    from: u64,
    until: u64,
    track: &mut impl Track,
) -> Result<u64> {
    if from >= until {
        return Ok(from);
    }
    let mut scanner = NativeStreamScanner::at_offset_framing_only(
        spec,
        physical.with_len(until)?,
        header_len,
        from,
    )?;
    let mut end = from;
    loop {
        let entry = match scanner.next_entry() {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(Error::Io(error)) => return Err(Error::Io(error)),
            // The record count is the caller's limit, not a property of the
            // bytes: passing it is not where the records end.
            Err(Error::LimitExceeded {
                resource,
                actual,
                limit,
            }) if resource == crate::format::ReadLimitKey::Records.resource() => {
                return Err(Error::LimitExceeded {
                    resource,
                    actual,
                    limit,
                });
            }
            Err(_) => break,
        };
        track.see(&entry)?;
        end = entry.checked_physical_end()?;
    }
    Ok(end)
}

/// Finds the boundary of a file that publishes none, framing from its
/// header and handing every record before it to `track`.
///
/// A file a native writer took over has no markers past its stream part to
/// verify: every record that frames is kept. Otherwise the file predates the
/// published end, and its sync chain began where its state sidecar left off,
/// at the start of the first marker's link, which is where the walk verifies
/// from. A file with no marker, or whose first link does not start on a
/// record boundary, keeps every record that frames.
fn scan_root(
    spec: FormatSpec,
    physical: &SnapshotFile,
    header_len: u64,
    takeover: bool,
    track: &mut impl Track,
) -> Result<u64> {
    if !takeover && let Some(start) = first_link_start(spec, physical, header_len)? {
        if frame_until(spec, physical, header_len, header_len, start, track)? == start {
            return Ok(start);
        }
        track.forget();
    }
    frame_until(
        spec,
        physical,
        header_len,
        header_len,
        physical.len(),
        track,
    )
}

/// The start of the link the file's first sync marker closes.
fn first_link_start(
    spec: FormatSpec,
    physical: &SnapshotFile,
    header_len: u64,
) -> Result<Option<u64>> {
    use crate::sync_marker::{SYNC_BLOCK_ID, SYNC_PAYLOAD_LEN};
    if header_len >= physical.len() {
        return Ok(None);
    }
    let mut scanner =
        NativeStreamScanner::from_offset_framing_only(spec, physical.clone(), header_len)?;
    loop {
        let entry = match scanner.next_entry() {
            Ok(Some(entry)) => entry,
            Ok(None) => return Ok(None),
            Err(Error::Io(error)) => return Err(Error::Io(error)),
            Err(_) => return Ok(None),
        };
        if entry.block_id != SYNC_BLOCK_ID {
            continue;
        }
        if entry.payload_len != SYNC_PAYLOAD_LEN as u64 {
            return Ok(None);
        }
        let mut payload = [0u8; SYNC_PAYLOAD_LEN];
        physical.read_exact_at(entry.payload_offset, &mut payload)?;
        return Ok(crate::sync_marker::decode(&payload)
            .map(|marker| marker.start)
            .filter(|start| (header_len..=entry.record_offset).contains(start)));
    }
}

/// The anchor a prepared chunk reaches: the record in it that spans the
/// anchor's logical offset, and the stream summary of the state before that
/// record (what a stream open resumes from).
struct ChunkAnchors<'a> {
    records: &'a [(u32, AppendInfo)],
    end: u64,
    /// The writer's tails and record count before this chunk.
    tails: &'a [(u32, Option<StreamTail>)],
    record_count: u64,
    /// The index in `records` of the record spanning the last anchor asked
    /// for: what [`Self::summary`] describes.
    spanning: Option<usize>,
}

impl crate::primary_file::AnchorSource for ChunkAnchors<'_> {
    fn anchor(&mut self, k: u64, logical: u64) -> Result<crate::anchor::Anchor> {
        let index = self
            .records
            .partition_point(|(_, info)| info.record_offset <= logical)
            .checked_sub(1)
            .ok_or(Error::InvalidCanonicalEncoding(
                "anchor precedes the chunk being written",
            ))?;
        let info = self.records[index].1;
        let record_end = self
            .records
            .get(index + 1)
            .map_or(self.end, |(_, next)| next.record_offset);
        self.spanning = Some(index);
        Ok(crate::anchor::Anchor {
            k,
            logical,
            record_start: info.record_offset,
            record_end,
            sequence: info.sequence,
        })
    }

    fn summary(&self) -> Option<&dyn crate::anchor::SummarySource> {
        self.spanning
            .map(|_| self as &dyn crate::anchor::SummarySource)
    }
}

impl crate::anchor::SummarySource for ChunkAnchors<'_> {
    /// The state before the spanning record: the writer's state before the
    /// chunk, advanced by the chunk's records before it. Computed from the
    /// borrowed slices, with nothing allocated.
    fn write_summary(&self, out: &mut [u8]) -> bool {
        let Some(index) = self.spanning else {
            return false;
        };
        let before = &self.records[..index];
        let tails = self.tails.iter().filter_map(|(block_id, base)| {
            before
                .iter()
                .rev()
                .find(|(id, _)| id == block_id)
                .map(|(_, info)| (*block_id, info.record_offset, info.sequence))
                .or_else(|| {
                    base.as_ref()
                        .map(|tail| (*block_id, tail.record_offset, tail.sequence))
                })
        });
        // `filter_map` loses the exact size the encoder bounds by; count once.
        let count = self
            .tails
            .iter()
            .filter(|(block_id, base)| {
                base.is_some() || before.iter().any(|(id, _)| id == block_id)
            })
            .count();
        crate::anchor::encode_stream_summary(
            out,
            self.record_count + index as u64,
            self.records[index].1.sequence,
            ExactCount {
                inner: tails,
                left: count,
            },
        )
    }
}

/// An iterator whose length was counted beforehand.
struct ExactCount<I> {
    inner: I,
    left: usize,
}

impl<I: Iterator> Iterator for ExactCount<I> {
    type Item = I::Item;
    fn next(&mut self) -> Option<Self::Item> {
        let item = self.inner.next()?;
        self.left = self.left.saturating_sub(1);
        Some(item)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl<I: Iterator> ExactSizeIterator for ExactCount<I> {}

pub(crate) const fn silent_scan_options() -> ScanOptions<'static> {
    ScanOptions {
        progress: ScanProgressOptions {
            every_records: None,
            every_bytes: None,
        },
        cancellation: None,
    }
}

pub(crate) const fn scan_cancelled(cancelled: ScanCancelled) -> Error {
    Error::ScanCancelled {
        progress: cancelled.progress,
    }
}
