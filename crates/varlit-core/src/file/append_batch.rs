// Batch appends: many records of one block staged in the caller's buffer and
// written a buffer at a time. Included into `file.rs` with `include!`, so it
// shares that module's scope.
//
// The writer owns no staging buffer and keeps no table of what a chunk holds.
// The staged bytes are whole records, header first, so the chunk describes
// itself: the anchor a write reaches and the bookkeeping after the write are
// both read back from the caller's buffer, and what a chunk needs beyond that
// is the fixed-size `StagedChunk` on the stack.

/// The chunk a batch push is staging in the caller's buffer.
struct StagedChunk {
    /// The end of the file the chunk will be written at.
    start: u64,
    /// Bytes staged so far, from the start of the buffer.
    len: usize,
    /// The sequence of the first staged record; each next record takes the
    /// next sequence.
    first_sequence: u64,
    /// Where the newest staged record starts: the next record's predecessor
    /// in the block offset chain.
    newest: Option<u64>,
    /// The directory rows reserved for the staged records.
    reserved: ReservedIndexRows,
}

impl StagedChunk {
    const fn empty() -> Self {
        Self {
            start: 0,
            len: 0,
            first_sequence: 0,
            newest: None,
            reserved: ReservedIndexRows::none(),
        }
    }

    const fn records(&self) -> usize {
        self.reserved.records()
    }
}

/// The header of the staged record at `bytes[at..]`, and the record's whole
/// length.
fn staged_record(
    bytes: &[u8],
    at: usize,
    footer_len: usize,
) -> Result<(RecordHeaderFields, usize)> {
    const TORN: Error = Error::InvalidCanonicalEncoding("staged batch record is not whole");
    let mut header = bytes.get(at..).ok_or(TORN)?;
    let room = header.len();
    let fields = read_native_record_header(&mut header, 0)
        .map_err(|_| TORN)?
        .fields;
    let len = usize::try_from(fields.payload_len)
        .ok()
        .and_then(|payload| payload.checked_add(crate::width::small(RECORD_HEADER_LEN)))
        .and_then(|len| len.checked_add(footer_len))
        .filter(|len| *len <= room)
        .ok_or(TORN)?;
    Ok((fields, len))
}

/// The writer's block tails with one block's tail replaced (or added, in
/// order), without a table of its own.
struct TailsWith<'a> {
    tails: &'a [(u32, u64)],
    replaced: Option<(u32, u64)>,
    left: usize,
}

impl<'a> TailsWith<'a> {
    fn new(tails: &'a [(u32, u64)], replaced: Option<(u32, u64)>) -> Self {
        let added = replaced.is_some_and(|(id, _)| {
            tails
                .binary_search_by_key(&id, |(block_id, _)| *block_id)
                .is_err()
        });
        Self {
            tails,
            replaced,
            left: tails.len() + usize::from(added),
        }
    }
}

impl Iterator for TailsWith<'_> {
    type Item = (u32, u64);

    fn next(&mut self) -> Option<(u32, u64)> {
        let item = match (self.tails.first().copied(), self.replaced) {
            (Some(tail), Some(replaced)) if tail.0 < replaced.0 => {
                self.tails = &self.tails[1..];
                tail
            }
            (tail, Some(replaced)) => {
                if tail.is_some_and(|tail| tail.0 == replaced.0) {
                    self.tails = &self.tails[1..];
                }
                self.replaced = None;
                replaced
            }
            (Some(tail), None) => {
                self.tails = &self.tails[1..];
                tail
            }
            (None, None) => return None,
        };
        self.left = self.left.saturating_sub(1);
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for TailsWith<'_> {}

/// The anchors a staged chunk reaches, described from the staged bytes: the
/// record spanning each anchor, and the open summary of the state before that
/// record, which is the writer's state before the chunk advanced by the
/// chunk's records before it. This is what [`WriterSummary`] stores for a
/// record written on its own.
struct StagedAnchors<'a> {
    bytes: &'a [u8],
    /// The logical offset of `bytes[0]`.
    start: u64,
    footer_len: usize,
    block_id: u32,
    resident: bool,
    /// The writer's state before the chunk.
    tails: &'a BlockTails,
    records_before: Option<usize>,
    segment: &'a SegmentCursor,
    /// The walk through `bytes`: the record at `at` is the chunk's record
    /// number `index`, and `previous` is where the record before it starts.
    /// Anchors are asked for in ascending order, so the walk only resumes.
    at: usize,
    index: usize,
    previous: Option<u64>,
    /// The sequence of the record spanning the last anchor asked for.
    spanning: Option<u64>,
}

impl crate::primary_file::AnchorSource for StagedAnchors<'_> {
    fn anchor(&mut self, k: u64, logical: u64) -> Result<crate::anchor::Anchor> {
        let target = logical
            .checked_sub(self.start)
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or(Error::InvalidCanonicalEncoding(
                "anchor precedes the records being written",
            ))?;
        if target < self.at {
            self.at = 0;
            self.index = 0;
            self.previous = None;
        }
        loop {
            if self.at >= self.bytes.len() {
                return Err(Error::InvalidCanonicalEncoding(
                    "anchor follows the records being written",
                ));
            }
            let (fields, len) = staged_record(self.bytes, self.at, self.footer_len)?;
            let record_start = self.start + self.at as u64;
            if target < self.at + len {
                self.spanning = Some(fields.sequence);
                return Ok(crate::anchor::Anchor {
                    k,
                    logical,
                    record_start,
                    record_end: record_start + len as u64,
                    sequence: fields.sequence,
                });
            }
            self.previous = Some(record_start);
            self.at += len;
            self.index += 1;
        }
    }

    fn summary(&self) -> Option<&dyn crate::anchor::SummarySource> {
        self.spanning
            .map(|_| self as &dyn crate::anchor::SummarySource)
    }
}

impl crate::anchor::SummarySource for StagedAnchors<'_> {
    fn write_summary(&self, out: &mut [u8]) -> bool {
        let (Some(sequence), Some(records)) = (self.spanning, self.records_before) else {
            return false;
        };
        let staged_before = if self.resident { self.index } else { 0 };
        let segment = self
            .segment
            .covered_start
            .map(|covered| (self.segment.next_position as u64, covered));
        crate::anchor::encode_summary(
            out,
            (records + staged_before) as u64,
            sequence.checked_sub(1),
            segment,
            TailsWith::new(
                self.tails.as_slice(),
                self.previous.map(|offset| (self.block_id, offset)),
            ),
        )
    }
}

/// Puts a lent batch buffer back in the writer when a push through it ends,
/// on every way out, an unwind included.
struct LentBatchBuffer<'a> {
    file: &'a mut VarlitFile,
    buffer: Option<Vec<u8>>,
}

impl Drop for LentBatchBuffer<'_> {
    fn drop(&mut self) {
        self.file.batch_buffer = self.buffer.take();
    }
}

impl VarlitFile {
    /// Appends every value of `values`, staging the records in `buffer` and
    /// writing a full buffer with one positional write instead of one write
    /// per record.
    ///
    /// The file ends up exactly as the same values pushed one by one with
    /// [`VarlitFile::push_info`] leave it: the same bytes, sequences, block
    /// offset chain, anchors and anchor summaries, and the same writer state
    /// (directory rows, block tails, commit accounting, immediate policy).
    /// Only the number of writes differs.
    ///
    /// `buffer` is the caller's and is used as scratch: the writer allocates
    /// no staging buffer and keeps nothing of it after the call. Its length
    /// is the most bytes one write carries. Its size never refuses anything:
    ///
    /// - a batch longer than the buffer goes through it a buffer at a time;
    /// - a record that does not fit the buffer is written on its own, as
    ///   `push_info` writes it, after the records staged before it;
    /// - an empty or tiny buffer therefore still appends everything, one
    ///   write per record.
    ///
    /// A value marked immediate, or one the writer's
    /// [`ImmediatePolicy`](crate::ImmediatePolicy) selects, ends its chunk
    /// and is synced before the next value is taken, as after a single push.
    /// The policy's predicate is evaluated before the record is written.
    ///
    /// # Errors
    ///
    /// [`crate::BatchAppendError::written`] says how many records were appended
    /// before the error; those are in the file and in the writer's state as
    /// after as many single pushes. A failed write appends none of the
    /// records staged with it: the file is cut back to where that write
    /// began and the writer stays usable, as after a failed single push
    /// (and is poisoned, with [`Error::WriteRollbackFailed`], only if the
    /// cut itself fails). When a value fails to encode, the records staged
    /// before it are written first.
    ///
    /// A keyed block is refused with [`Error::KeyedChainRequiresKeyedApi`]
    /// when the format keeps a keyed offset chain, and with
    /// [`Error::KeyedStorageRequiresPut`] when the format places it in keyed
    /// storage, as `push_info` refuses them.
    pub fn push_batch<T, I>(
        &mut self,
        values: I,
        buffer: &mut [u8],
    ) -> std::result::Result<crate::BatchAppendInfo, crate::BatchAppendError>
    where
        T: VarlitBlock,
        I: IntoIterator,
        I::Item: std::borrow::Borrow<T>,
    {
        self.push_batch_bounded::<T, I>(values, buffer, usize::MAX)
    }

    /// Lends the writer a staging buffer for [`VarlitFile::push_iter`], and
    /// returns the one lent before, if any.
    ///
    /// The buffer is the caller's allocation and stays that allocation: the
    /// writer never allocates a staging buffer, never grows or shrinks this
    /// one, and gives the same allocation back from
    /// [`VarlitFile::take_batch_buffer`]. The whole capacity is used: the
    /// length is raised to the capacity here (which cannot reallocate), and
    /// the contents are scratch from then on.
    pub fn lend_batch_buffer(&mut self, mut buffer: Vec<u8>) -> Option<Vec<u8>> {
        // Within the capacity, so the allocation is neither moved nor grown.
        buffer.resize(buffer.capacity(), 0);
        self.batch_buffer.replace(buffer)
    }

    /// Takes back the buffer lent with [`VarlitFile::lend_batch_buffer`]:
    /// the same allocation, its length equal to its capacity, its contents
    /// unspecified. `None` when none is lent.
    pub fn take_batch_buffer(&mut self) -> Option<Vec<u8>> {
        self.batch_buffer.take()
    }

    /// [`VarlitFile::push_batch`] through the buffer lent with
    /// [`VarlitFile::lend_batch_buffer`].
    ///
    /// One write carries at most `options.max_bytes` bytes (and never more
    /// than the lent buffer holds) and at most `options.max_records`
    /// records. Both bounds only split the batch into more writes.
    ///
    /// With no buffer lent this appends nothing and returns
    /// [`Error::BatchBufferNotLent`]: the writer does not allocate one in
    /// the caller's place. The buffer is back in the writer when this
    /// returns, whether it succeeded or failed, and also when a panic of the
    /// iterator or of a block's encoder unwinds through it.
    pub fn push_iter<T, I>(
        &mut self,
        values: I,
        options: crate::BatchOptions,
    ) -> std::result::Result<crate::BatchAppendInfo, crate::BatchAppendError>
    where
        T: VarlitBlock,
        I: IntoIterator,
        I::Item: std::borrow::Borrow<T>,
    {
        let refused = |file: &Self, source| crate::BatchAppendError {
            written: crate::BatchAppendInfo {
                start_offset: file.snapshot.len(),
                end_offset: file.snapshot.len(),
                ..crate::BatchAppendInfo::default()
            },
            source,
        };
        let options = match options.validate() {
            Ok(options) => options,
            Err(source) => return Err(refused(self, source)),
        };
        let Some(buffer) = self.batch_buffer.take() else {
            return Err(refused(self, Error::BatchBufferNotLent));
        };
        let mut lent = LentBatchBuffer {
            file: self,
            buffer: Some(buffer),
        };
        let LentBatchBuffer { file, buffer } = &mut lent;
        let buffer = buffer.as_deref_mut().unwrap_or(&mut []);
        let bound = options.max_bytes.min(buffer.len());
        file.push_batch_bounded::<T, I>(values, &mut buffer[..bound], options.max_records)
    }

    fn push_batch_bounded<T, I>(
        &mut self,
        values: I,
        buffer: &mut [u8],
        max_records: usize,
    ) -> std::result::Result<crate::BatchAppendInfo, crate::BatchAppendError>
    where
        T: VarlitBlock,
        I: IntoIterator,
        I::Item: std::borrow::Borrow<T>,
    {
        let start_offset = self.snapshot.len();
        let mut written = crate::BatchAppendInfo {
            start_offset,
            end_offset: start_offset,
            ..crate::BatchAppendInfo::default()
        };
        match self.push_batch_checked::<T, I>(values, buffer, max_records, &mut written) {
            Ok(()) => Ok(written),
            Err(source) => Err(crate::BatchAppendError { written, source }),
        }
    }

    /// The refusals of [`VarlitFile::push_info`], once for the batch, then
    /// the records.
    fn push_batch_checked<T, I>(
        &mut self,
        values: I,
        buffer: &mut [u8],
        max_records: usize,
        written: &mut crate::BatchAppendInfo,
    ) -> Result<()>
    where
        T: VarlitBlock,
        I: IntoIterator,
        I::Item: std::borrow::Borrow<T>,
    {
        // A keyed block under a keyed offset chain needs the previous record
        // of each key, which only the keyed entry points maintain.
        if self.spec.index_policy.keyed_offset_chain && T::IS_KEYED {
            return Err(Error::KeyedChainRequiresKeyedApi { block_id: T::ID });
        }
        // As `push_with_prev_key_info`: the records' keys are not observed
        // here, so a tail map cached for this block is no longer exact.
        self.keyed_tails.invalidate(T::ID);
        self.check_write()?;
        if T::IS_KEYED && self.spec.keyed_block_in_place(T::ID) {
            return Err(Error::KeyedStorageRequiresPut { block_id: T::ID });
        }
        self.ensure_user_block::<T>()?;
        if T::KIND == BlockKind::Matrix {
            return Err(Error::BlockKindMismatch {
                expected: BlockKind::Fixed,
                actual: T::KIND,
            });
        }
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        // The writer's own record buffer holds each value's encoding, as for
        // a single push: taken out and put back on every path.
        let mut record = std::mem::take(&mut self.record_buffer);
        let mut chunk = StagedChunk::empty();
        let staged = self.stage_batch_values::<T, I>(
            values,
            buffer,
            max_records,
            &mut record,
            &mut chunk,
            written,
        );
        self.record_buffer = record;
        // What is still staged is written on both ways out. After a failure
        // that was not a write (a value that does not encode, a limit), the
        // records before it are appended, as single pushes would have
        // appended them. A failed write left nothing staged.
        self.write_batch_chunk::<T>(buffer, &mut chunk, written)?;
        staged
    }

    fn stage_batch_values<T, I>(
        &mut self,
        values: I,
        buffer: &mut [u8],
        max_records: usize,
        record: &mut Vec<u8>,
        chunk: &mut StagedChunk,
        written: &mut crate::BatchAppendInfo,
    ) -> Result<()>
    where
        T: VarlitBlock,
        I: IntoIterator,
        I::Item: std::borrow::Borrow<T>,
    {
        use std::borrow::Borrow;
        let endian = T::ENDIAN.unwrap_or(self.spec.endian);
        // See `push_with_prev_key_info_unlinked` for what the room is for.
        let room = if T::KIND == BlockKind::Variable {
            record_chunks::plain_prefix_room(
                self.spec
                    .read_limits
                    .require(ReadLimitKey::LogicalPayloadLen)?
                    .unwrap_or(u64::MAX),
            )
            .unwrap_or(0)
        } else {
            0
        };
        let framing = crate::width::small(RECORD_HEADER_LEN)
            + crate::width::small(record_footer_len(self.spec));
        let resident = self.spec.block_is_resident(T::ID);
        for value in values {
            let value = value.borrow();
            let mandatory = T::IMMEDIATE || value.immediate_if();
            keep_room(record, room)?;
            encode_logical_payload_limited_after(self.spec, value, endian, record)?;
            self.check_write()?;
            // A transaction that reached the format's limit, staged bytes
            // included, is committed before this record is staged: the
            // staged ones are written first, so the marker follows them.
            if self.transaction_full(chunk.len as u64)? {
                self.write_batch_chunk::<T>(buffer, chunk, written)?;
                self.commit_if_transaction_full()?;
            }
            let payload = prepare_user_record_payload_in_room(
                self.spec,
                T::ID,
                T::KIND,
                &mut record[..],
                room,
            )?;
            let fits = payload
                .bytes
                .len()
                .checked_add(framing)
                .filter(|total| *total <= buffer.len());
            let Some(total) = fits else {
                // Longer than the whole buffer: written on its own, after
                // what was staged before it.
                self.write_batch_chunk::<T>(buffer, chunk, written)?;
                let info = self.ensure_write()?.write_record_with_prev_key(
                    T::ID,
                    T::VERSION,
                    payload.flags,
                    payload.uncompressed_len_hint,
                    &payload.bytes,
                    None,
                )?;
                written.records = written.records.saturating_add(1);
                written.first_sequence.get_or_insert(info.sequence);
                written.last_sequence = Some(info.sequence);
                written.end_offset = self.snapshot.len();
                written.write_calls = written.write_calls.saturating_add(1);
                self.apply_immediate::<T>(info, crate::ImmediateOperation::Append, mandatory)?;
                continue;
            };
            if total > buffer.len() - chunk.len || chunk.records() >= max_records {
                self.write_batch_chunk::<T>(buffer, chunk, written)?;
            }
            let staged = self.ensure_write()?.stage_batch_record(
                T::ID,
                T::VERSION,
                resident,
                &payload,
                chunk,
                buffer,
            )?;
            let info = match staged {
                Some(info) => info,
                None => {
                    // The directory cannot take one more row before the
                    // staged ones are installed: write them, then stage.
                    self.write_batch_chunk::<T>(buffer, chunk, written)?;
                    self.ensure_write()?
                        .stage_batch_record(T::ID, T::VERSION, resident, &payload, chunk, buffer)?
                        .ok_or(Error::InvalidCanonicalEncoding(
                            "an empty batch chunk cannot take a record",
                        ))?
                }
            };
            // What `apply_immediate` sees after a single push: the counters
            // since the last sync with this record included.
            let event = self.immediate_state.event(
                T::ID,
                crate::ImmediateOperation::Append,
                info,
                total as u64,
                chunk.records() as u64,
                chunk.len as u64,
            );
            if mandatory || self.immediate_state.policy.matches(event) {
                self.write_batch_chunk::<T>(buffer, chunk, written)?;
                if let Err(error) = self.immediate() {
                    self.poison.poison();
                    return Err(crate::immediate::appended_immediate_error(
                        info.sequence,
                        error,
                    ));
                }
            }
        }
        Ok(())
    }

    /// Writes the staged chunk, if it holds a record, and folds it into
    /// `written`. The chunk is empty afterwards on every path: a failed
    /// write appended none of its records.
    fn write_batch_chunk<T: VarlitBlock>(
        &mut self,
        buffer: &[u8],
        chunk: &mut StagedChunk,
        written: &mut crate::BatchAppendInfo,
    ) -> Result<()> {
        let records = chunk.records() as u64;
        if records == 0 {
            return Ok(());
        }
        let chunk = std::mem::replace(chunk, StagedChunk::empty());
        let first_sequence = chunk.first_sequence;
        let len = chunk.len;
        let resident = self.spec.block_is_resident(T::ID);
        self.ensure_write()?.append_staged_chunk(
            T::ID,
            T::VERSION,
            resident,
            &buffer[..len],
            chunk,
        )?;
        written.records = written.records.saturating_add(records);
        written.first_sequence.get_or_insert(first_sequence);
        written.last_sequence = Some(first_sequence + (records - 1));
        written.end_offset = self.snapshot.len();
        written.write_calls = written.write_calls.saturating_add(1);
        Ok(())
    }
}

/// The log region a record offset names and its stream position there.
fn split_offset(offset: u64) -> (u8, u64) {
    use crate::matrix_tiles::log_region::{position_of, region_of};
    (region_of(offset), position_of(offset))
}

impl FileMutationPermit<'_> {
    /// Where a batch of `block_id` records starts: the end of the file, or
    /// in a file whose log is a region, the end of the block's region as a
    /// record offset.
    fn batch_start(&self, block_id: u32) -> u64 {
        if !self.has_log_region() {
            return self.snapshot.len();
        }
        let region = self.spec.log_region_of(block_id);
        crate::matrix_tiles::log_region::region_offset(region, self.snapshot.region_end(region))
    }

    /// Frames one user record at the end of the staged chunk in `buffer`:
    /// every check and every fallible step [`Self::write_record_payload`]
    /// makes before its write, against the file as it will be once the
    /// records staged before this one are in it.
    ///
    /// `None`, with nothing staged, when the directory cannot reserve one
    /// more row before the staged ones are installed. The caller has checked
    /// that the record fits the rest of `buffer`.
    fn stage_batch_record(
        &mut self,
        block_id: u32,
        block_version: u16,
        resident: bool,
        payload: &StoredPayload<'_>,
        chunk: &mut StagedChunk,
        buffer: &mut [u8],
    ) -> Result<Option<AppendInfo>> {
        self.check()?;
        let flags = payload.flags;
        let uncompressed_len_hint = payload.uncompressed_len_hint;
        let payload = &payload.bytes[..];
        let payload_len = payload.len() as u64;
        self.spec
            .read_limits
            .check(ReadLimitKey::RecordPayloadLen, payload_len)?;
        let logical_len = record_logical_len_from_parts(
            self.spec,
            block_id,
            flags,
            uncompressed_len_hint,
            payload,
        )?;
        self.spec
            .read_limits
            .check(ReadLimitKey::LogicalPayloadLen, logical_len)?;
        if self.spec.commit_policy.single_barrier() && !self.commit_scope.initialized {
            self.initialize_commit_scope()?;
        }
        let staged_rows = if resident { chunk.records() } else { 0 };
        let record_count = self
            .index
            .len()
            .checked_add(staged_rows)
            .and_then(|count| count.checked_add(1))
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "record count",
            })?;
        self.spec.read_limits.check(
            ReadLimitKey::Records,
            u64::try_from(record_count).map_err(|_| Error::ResourceArithmeticOverflow {
                resource: "record count",
            })?,
        )?;
        let (start, at, first_sequence) = if chunk.records() == 0 {
            let start = self.batch_start(block_id);
            if self.has_log_region() {
                // Room in the block's log region for as much as the buffer
                // can stage, before the chunk's first sequence is taken: a
                // chunk of the region is a record of the file and takes a
                // sequence of its own.
                let (region, position) = split_offset(start);
                self.reserve_log_region(region, position, buffer.len() as u64)?;
            }
            (start, 0, self.sequence_state.available()?)
        } else {
            (chunk.start, chunk.len, chunk.first_sequence)
        };
        let sequence = first_sequence
            .checked_add(chunk.records() as u64)
            .ok_or(Error::SequenceExhausted)?;
        let overflow = Error::ResourceArithmeticOverflow {
            resource: "file length",
        };
        let Some(record_offset) = start.checked_add(at as u64) else {
            return Err(overflow);
        };
        let Some(payload_offset) = record_offset.checked_add(RECORD_HEADER_LEN) else {
            return Err(overflow);
        };
        let Some(payload_end) = payload_offset.checked_add(payload_len) else {
            return Err(overflow);
        };
        let Some(record_end) = payload_end.checked_add(record_footer_len(self.spec)) else {
            return Err(overflow);
        };
        admit_append_end(self.spec, block_id, record_end)?;
        let prev_same_block_offset = if self.spec.index_policy.block_offset_chain {
            match (chunk.records(), chunk.newest) {
                (0, _) | (_, None) => self.block_tails.tail(block_id),
                (_, newest) => newest,
            }
        } else {
            None
        };
        let footer = if self.spec.spec_needs_record_footer() {
            Some(encode_record_footer(RecordFooterFields {
                prev_same_block_offset,
                prev_same_key_offset: None,
                // A record being appended is alive by construction.
                mutable_flags: 0,
            })?)
        } else {
            None
        };
        let footer_bytes = footer.as_ref().map_or(&[][..], |bytes| &bytes[..]);
        let header = RecordHeaderFields {
            block_id,
            block_version,
            flags,
            sequence,
            payload_len,
            checksum: 0,
            uncompressed_len_hint,
        };
        let checksum =
            checksum_record_fields(self.spec, record_offset, header, payload, footer_bytes)?;
        let header_bytes = encode_native_record_header(
            RecordHeaderFields { checksum, ..header },
            record_offset,
            record_footer_len(self.spec),
        )?;
        let total = header_bytes.len() + payload.len() + footer_bytes.len();
        let Some(room) = at
            .checked_add(total)
            .and_then(|end| buffer.get_mut(at..end))
        else {
            return Err(Error::InvalidCanonicalEncoding(
                "batch record staged past its buffer",
            ));
        };
        // The last fallible step, so a refusal leaves nothing reserved for a
        // record that was not staged.
        if !self.index.reserve_row(&mut chunk.reserved, resident, || {
            index_bytes_for_count(record_count)
        })? {
            return Ok(None);
        }
        let (staged_header, rest) = room.split_at_mut(header_bytes.len());
        let (staged_payload, staged_footer) = rest.split_at_mut(payload.len());
        staged_header.copy_from_slice(&header_bytes);
        staged_payload.copy_from_slice(payload);
        staged_footer.copy_from_slice(footer_bytes);
        chunk.start = start;
        chunk.len = at + total;
        chunk.first_sequence = first_sequence;
        chunk.newest = Some(record_offset);
        Ok(Some(AppendInfo {
            sequence,
            record_offset,
            payload_offset,
            payload_len,
            footer_offset: footer.is_some().then_some(payload_end),
            prev_same_block_offset,
            prev_same_key_offset: None,
            committed: !self.spec.commit_policy.is_transaction_marker(),
        }))
    }

    /// Writes a staged chunk at the end of the file with one append, then
    /// does for each of its records what [`Self::write_record_payload`] does
    /// after its write, in order.
    ///
    /// Nothing of the writer's state moves before the write, so a failed
    /// write is rolled back as a failed single append is: the file is cut
    /// back to where the chunk began and the state is the state before it.
    /// Every fallible step was made when the records were staged; what
    /// follows the write is infallible.
    fn append_staged_chunk(
        &mut self,
        block_id: u32,
        block_version: u16,
        resident: bool,
        bytes: &[u8],
        chunk: StagedChunk,
    ) -> Result<()> {
        self.check()?;
        self.require_chain_hash()?;
        let StagedChunk {
            start,
            first_sequence,
            mut reserved,
            ..
        } = chunk;
        if start != self.batch_start(block_id) {
            return Err(Error::InvalidCanonicalEncoding(
                "staged batch does not begin at the end of the file",
            ));
        }
        let footer_len = crate::width::small(record_footer_len(self.spec));
        let region = self.has_log_region();
        if region {
            // The log region takes the chunk in place of the file's end.
            // Nothing is rolled back when the write fails: the region's
            // end has not moved, and the next append writes over the bytes.
            let (mut at, mut records) = (0usize, 0u64);
            let mut newest = (start, first_sequence);
            while at < bytes.len() {
                let (fields, len) = staged_record(bytes, at, footer_len)?;
                newest = (start + at as u64, fields.sequence);
                records += 1;
                at += len;
            }
            let (region, position) = split_offset(start);
            self.write_log_region_chunk(
                region,
                position,
                bytes,
                records,
                split_offset(newest.0).1,
                newest.1,
            )?;
        }
        let snapshot = AppendSnapshot {
            eof: start,
            sequence_state: self.sequence_state,
            index_len: self.index.len(),
            segment_cursor: self.segment_cursor,
            block_id,
            previous_block_tail: self.block_tails.tail(block_id),
            uncommitted_since_commit: self.uncommitted_since_commit,
            appended_since_digest: self.appended_since_digest,
            commit_scope: self.commit_scope,
            last_resident_block_id: self.last_resident_block_id,
        };
        let writer: &mut VarlitFile = &mut *self;
        let mut anchors = StagedAnchors {
            bytes,
            start,
            footer_len,
            block_id,
            resident,
            tails: &writer.block_tails,
            records_before: writer.index.whole_file_count(),
            segment: &writer.segment_cursor,
            at: 0,
            index: 0,
            previous: None,
            spanning: None,
        };
        let new_snapshot = if region {
            // Written above; the view already ends after the chunk.
            writer.snapshot.clone()
        } else {
            let write_result =
                writer
                    .file
                    .append_records_at_end(&reserved, start, bytes, &mut anchors, || {
                        #[cfg(test)]
                        fail_append_after_header_if_requested()?;
                        Ok(())
                    });
            let written = match write_result {
                Ok(written) => written,
                Err(error) => return Err(self.rollback_append(snapshot, error)),
            };
            match self.snapshot.with_written_len(written) {
                Ok(snapshot) => snapshot,
                Err(error) => return Err(self.rollback_append(snapshot, error)),
            }
        };

        let committed = !self.spec.commit_policy.is_transaction_marker();
        let chained = self.spec.index_policy.block_offset_chain;
        let single_barrier = self.spec.commit_policy.single_barrier();
        let mut at = 0;
        let mut last_sequence = first_sequence;
        while at < bytes.len() {
            let (fields, len) = match staged_record(bytes, at, footer_len) {
                Ok(record) => record,
                Err(error) => {
                    // Unreachable: these are the records this writer framed
                    // a moment ago, in a buffer it holds exclusively. If it
                    // ever happened the file would hold records the state
                    // does not, so the writer stops here.
                    self.poison.poison();
                    return Err(error);
                }
            };
            let record_offset = start + at as u64;
            let payload_offset = record_offset + RECORD_HEADER_LEN;
            let payload_end = payload_offset + fields.payload_len;
            let record_end = record_offset + len as u64;
            let entry = RecordIndexEntry {
                block_id,
                block_version,
                flags: fields.flags,
                sequence: fields.sequence,
                record_offset,
                payload_offset,
                payload_len: fields.payload_len,
                checksum: fields.checksum,
                uncompressed_len_hint: fields.uncompressed_len_hint,
                footer_offset: (footer_len != 0).then_some(payload_end),
                prev_same_block_offset: if chained {
                    self.block_tails.tail(block_id)
                } else {
                    None
                },
                prev_same_key_offset: None,
                // Appended, therefore alive.
                mutable_flags: 0,
                committed,
            };
            self.index.install_row_boundary(record_offset, record_end);
            self.index.install_row(&mut reserved, resident, &entry);
            // A region keeps no segment and no per-block chain; its
            // offsets are stream positions, which neither may hold.
            if resident && !region {
                self.last_resident_block_id = Some(block_id);
                let ordinal = self.index.len() - 1;
                self.segment_cursor
                    .note_appended(ordinal, block_id, record_end);
            }
            if !region {
                self.block_tails.note_appended(block_id, record_offset);
            }
            if single_barrier {
                self.commit_scope.note(&entry);
            }
            self.immediate_state.note_unsynced();
            self.immediate_state.advance(1, len as u64);
            last_sequence = fields.sequence;
            at += len;
        }
        debug_assert_eq!(reserved.records(), 0);
        // User records only: each one is something a commit marker and a
        // digest have yet to cover.
        self.uncommitted_since_commit = true;
        self.appended_since_digest = true;
        self.snapshot = new_snapshot;
        let snapshot = self.snapshot.clone();
        self.index.rebind(snapshot);
        self.sequence_state = SequenceState::after_publishing(last_sequence);
        Ok(())
    }
}
