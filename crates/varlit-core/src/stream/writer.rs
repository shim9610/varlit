// The stream writer.

// Included by `stream.rs`, whose module it shares.

/// Dropping a writer is a release, not a sync: what was appended since the
/// last `sync` is in the file but promised nothing. A debug build says so.
impl Drop for VarlitStreamWriter {
    fn drop(&mut self) {
        if self._lock.is_some() && !self.poison.is_refusing() && self.immediate_state.is_unsynced()
        {
            crate::immediate::warn_unsynced_drop("stream writer");
        }
    }
}

/// An append-only writer for the native container that keeps no per-record index in memory. Records
/// are staged in one fixed buffer and written from it.
pub struct VarlitStreamWriter {
    spec: FormatSpec,
    file: PrimaryFile,
    snapshot: SnapshotFile,
    sequence: Option<u64>,
    record_count: u64,
    block_tails: Vec<(u32, Option<StreamTail>)>,
    poison: PoisonFlag,
    /// Staging buffer for every append, allocated once when the writer is
    /// created or opened ([`STAGING_CAPACITY`]) and reused for its life.
    ///
    /// Records are encoded here and written from here. A batch larger than
    /// [`STAGING_CHUNK_BYTES`] is split into chunks that each pass through it,
    /// so a batch is never refused for its size and never grows the buffer.
    /// It is cleared at the start of each use and never read across calls; it
    /// is a buffer, not state.
    staging: Vec<u8>,
    /// Descriptors of the records staged in [`Self::staging`], allocated once
    /// with room for [`STAGING_RECORDS`] entries.
    staged_records: Vec<(u32, AppendInfo)>,
    immediate_state: crate::immediate::ImmediateState,
    /// The open link of this writer's sync-marker chain; `Some` once the
    /// writer is created or opened.
    /// See [`crate::sync_marker`].
    sync_chain: Option<crate::sync_marker::SyncChain>,
    /// The end the last completed barrier covered: always a chain boundary.
    confirmed: u64,
    /// `None` only once [`Self::close`] has given it back.
    _lock: Option<WriterLock>,
}

impl GuardedWriter for VarlitStreamWriter {
    fn poison_flag(&self) -> &PoisonFlag {
        &self.poison
    }
    fn poison_flag_mut(&mut self) -> &mut PoisonFlag {
        &mut self.poison
    }
}

impl VarlitStreamWriter {
    /// A permit through the stream's one poison flag, for the compile-fail
    /// instance-binding probes.
    #[cfg(feature = "__test-fault-injection")]
    pub(crate) fn mutation_permit(
        &mut self,
        context: &'static str,
    ) -> Result<StreamMutationPermit<'_>> {
        self.writer_permit(context)
    }

    /// Creates a stream file at `path` and syncs it and its parent directory before returning.
    ///
    /// Fails with [`Error::StreamingUnsupported`] when the format declares matrix blocks, keyed
    /// storage, a hash chain or a log region, when
    /// another writer holds the lock, and with the I/O error. With
    /// [`Error::PublishedButParentSyncPending`] the file itself is complete and durable.
    #[deprecated(since = "0.14.0", note = "write with the native handles (`VarlitFile`, `VarlitWriter`) and a `transaction_marker` format; convert existing stream files with `VarlitFile::convert_from_stream`")]
    pub fn create(
        spec: FormatSpec,
        path: impl AsRef<Path>,
        options: StreamOptions,
    ) -> Result<Self> {
        refuse_matrix_stream(spec)?;
        let path = canonical_write_path(path.as_ref())?;
        let mut writer = Self::create_unmanaged(spec, &path, options)?;
        // The nonce and manifest open the sync chain: they are published and
        // made durable with the file itself, so the first sync's marker
        // verifies from here and a reader never sees a record before it.
        writer
            .file
            .write_published_end(Some(writer.snapshot.len()), None)?;
        crate::scalable_fault_point("create.native_sync");
        let sync = writer.file.sync_all();
        crate::scalable_fault_point("create.native_sync");
        sync?;
        // The file is durable; its name is once the directory holding it is.
        // A failure here leaves a complete file a plain open resumes.
        crate::file::sync_parent_directory(&path, writer.spec.device_flush).map_err(|error| {
            crate::fallible::boxed_path_error(
                error,
                &path,
                Error::ErrorContextAllocationFailed {
                    context: crate::AllocationFailureContext::ParentSyncPending,
                },
                |path, source| Error::PublishedButParentSyncPending { path, source },
            )
        })?;
        writer.begin_sync_chain();
        Ok(writer)
    }

    pub(crate) fn create_unmanaged(
        spec: FormatSpec,
        path: impl AsRef<Path>,
        options: StreamOptions,
    ) -> Result<Self> {
        let spec = stream_spec(spec, options, true)?;
        let path = canonical_write_path(path.as_ref())?;
        let mut lock = WriterLock::acquire(&path)?;
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false),
                &path,
            )?,
            None,
        )
        .with_device_flush(spec.device_flush)
        .with_len_limit(spec.read_limits.file_len_limit());
        // Bind the authoritative object lock onto the freshly created file. The
        // acquire-time probe cannot lock a file that did not exist yet, so
        // without this a hard-link alias opened after creation would win a
        // second writer role. Mirrors VarlitFile::create_impl and
        // VarlitLayoutWriter::create_inner.
        //
        // the bind must happen before any destructive initialization.
        // Opening with `.truncate(true)` would clear the object inside the
        // pre-bind window, so a losing concurrent creator could truncate the
        // winner's freshly initialized file before its own bind fails. Open
        // without truncate, bind, then truncate through the bound handle.
        lock.bind_native(file.raw(), &path)?;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        let header_extensions = write_stream_file_header(spec, &mut file)?;
        let header_len = file.stream_position()?;
        adopt_published_end(&mut file, header_len, &header_extensions)?;
        let snapshot = SnapshotFile::new(file.try_clone()?)?;
        let mut writer = Self {
            spec,
            file,
            snapshot,
            sequence: Some(0),
            record_count: 0,
            block_tails: initial_block_tails(spec),
            poison: PoisonFlag::healthy(),
            staging: staging_bytes()?,
            staged_records: staging_records()?,
            immediate_state: Default::default(),
            sync_chain: None,
            confirmed: 0,
            _lock: Some(lock),
        };
        // stamp the per-create nonce as the very first record of the
        // log, before anything else can be appended. It has to live inside the
        // primary because an equal-length in-place rewrite preserves the OS
        // object, the schema hash and every header byte a witness looks at —
        // everything except the primary's own content. (The one header byte
        // range a witness no longer looks at is a declared `header_tails`
        // region's payload, which `primary_generation` blanks; the nonce sits
        // in a record after the header and is unaffected either way.) One
        // record at create; zero cost per append.
        {
            let sequence = writer.next_sequence()?;
            let offset = writer.snapshot.len();
            let record = prepare_stream_creation_nonce_record(
                spec,
                fresh_stream_creation_nonce(),
                sequence,
                offset,
            )?;
            writer.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
            writer
                .ensure_writable()?
                .append_prepared(CREATION_NONCE_BLOCK_ID, record)?;
        }
        if spec.manifest_policy == ManifestPolicy::Embedded {
            let sequence = writer.next_sequence()?;
            let offset = writer.snapshot.len();
            let record = prepare_stream_manifest_record(spec, sequence, offset)?;
            writer.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
            writer
                .ensure_writable()?
                .append_prepared(MANIFEST_BLOCK_ID, record)?;
        }
        // The nonce and manifest are the format's own records, not writes the
        // caller made: an immediate policy counts from the first caller write.
        writer.immediate_state.reset();
        Ok(writer)
    }

    /// Opens the writer at the file's confirmed prefix, recovering first.
    ///
    /// The durable boundary is the end the last sync published in the
    /// file's `VPUB` block. The state there (next sequence, record count,
    /// block tails) is the stream summary of the newest intact anchor before
    /// it, advanced over the records framed from that anchor on; a file with
    /// no such anchor is framed from its header. Every later sync whose marker
    /// verifies is kept, everything after the last one is cut, and the kept
    /// end is synced and published before the first append. A file with no
    /// published end (one written before the block existed, or last written by
    /// a native writer) is framed from its header to find it.
    #[deprecated(since = "0.14.0", note = "write with the native handles (`VarlitFile`, `VarlitWriter`) and a `transaction_marker` format; convert existing stream files with `VarlitFile::convert_from_stream`")]
    pub fn open(spec: FormatSpec, path: impl AsRef<Path>, options: StreamOptions) -> Result<Self> {
        refuse_matrix_stream(spec)?;
        Self::open_recovered(spec, path.as_ref(), options)
    }

    fn open_recovered(spec: FormatSpec, path: &Path, options: StreamOptions) -> Result<Self> {
        let mut spec = stream_spec(spec, options, false)?;
        let path = std::fs::canonicalize(path)?;
        let lock = WriterLock::acquire(&path)?;
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(OpenOptions::new().read(true).write(true), &path)?,
            None,
        )
        .with_device_flush(spec.device_flush)
        .with_len_limit(spec.read_limits.file_len_limit());
        let (header_len, extensions) = read_primary_header(&mut spec, &mut file)?;
        let root = RootSource {
            header_len,
            slots_at: crate::file::published_end_slots_at(header_len, &extensions)?,
        };
        if let Some(slots_at) = root.slots_at {
            file.adopt_writer_published(slots_at)?;
        }
        // Logical: an anchored file's anchors are not part of the log.
        let header = SnapshotFile::from_file_with_len(file.try_clone()?, header_len)?;
        let (published, len) = root.read(&header, || Ok(file.len()?))?;
        spec.read_limits.check_file_len(len)?;
        let physical = header.with_len(len)?;
        let mut position = StreamPosition::initial(spec);
        let start = match published {
            StreamRoot::Published(end) => {
                let from = position.resume_from_anchor(&file, header_len, end)?;
                // The records an anchor's summary counts were not framed
                // here; they are part of the file's count all the same.
                position.check_record_limit(spec)?;
                // Durable: a record before it that does not frame is damage,
                // not a torn tail.
                let reached = frame_until(spec, &physical, header_len, from, end, &mut position)?;
                if reached != end {
                    return Err(Error::CorruptTail { offset: reached });
                }
                end
            }
            StreamRoot::Scan { takeover } => {
                scan_root(spec, &physical, header_len, takeover, &mut position)?
            }
        };
        let mut tail = crate::sync_marker::MarkedTail::new(header_len, start);
        tail.advance(spec, &physical)?;
        let kept = tail.committed();
        let reached = frame_until(spec, &physical, header_len, start, kept, &mut position)?;
        if reached != kept {
            return Err(Error::CorruptTail { offset: reached });
        }
        position.check_record_limit(spec)?;
        crate::publication_protocol::restore(
            &mut file,
            |file| -> Result<()> {
                if len == kept {
                    return Ok(());
                }
                crate::scalable_fault_point("restore.native_truncate");
                let truncate = file.set_len(kept);
                crate::scalable_fault_point("restore.native_truncate");
                truncate?;
                Ok(())
            },
            |file| -> Result<()> {
                if len == start && kept == start {
                    return Ok(());
                }
                crate::scalable_fault_point("restore.native_sync");
                let sync = file.sync_all();
                crate::scalable_fault_point("restore.native_sync");
                sync?;
                Ok(())
            },
            // Published once durable, and made durable itself by the next
            // barrier. A crash before then leaves the earlier end, which
            // only lengthens the next open's walk.
            |file| file.write_published_end(Some(kept), None),
        )?;
        file.seek(SeekFrom::Start(kept))?;
        let snapshot = SnapshotFile::from_file_with_len(file.try_clone()?, kept)?;
        let mut writer = Self {
            spec,
            file,
            snapshot,
            sequence: position.sequence,
            record_count: position.record_count,
            block_tails: position.block_tails,
            poison: PoisonFlag::healthy(),
            staging: staging_bytes()?,
            staged_records: staging_records()?,
            immediate_state: Default::default(),
            sync_chain: None,
            confirmed: 0,
            _lock: Some(lock),
        };
        writer.begin_sync_chain();
        Ok(writer)
    }

    /// Appends one record of block `T` and returns where it was written and its sequence.
    ///
    /// Fails with [`Error::StreamingUnsupported`] for a keyed block of a format with the keyed
    /// offset chain, and as [`Self::push_with_prev_key_info`] does.
    pub fn push_info<T: VarlitBlock>(&mut self, value: &T) -> Result<AppendInfo> {
        if self.spec.index_policy.keyed_offset_chain && T::IS_KEYED {
            return Err(Error::StreamingUnsupported);
        }
        self.push_with_prev_key_info(value, None)
    }

    /// Appends the records of `values` in batches bounded by `options` and returns what was
    /// written.
    ///
    /// On failure the error carries what had been written before it. If any record was
    /// written, the writer then refuses further writes.
    pub fn push_iter<T, I>(
        &mut self,
        values: I,
        options: BatchOptions,
    ) -> std::result::Result<BatchAppendInfo, BatchAppendError>
    where
        T: VarlitBlock,
        I: IntoIterator,
        I::Item: Borrow<T>,
    {
        let options = options.validate().map_err(|source| BatchAppendError {
            written: BatchAppendInfo {
                start_offset: self.snapshot.len(),
                end_offset: self.snapshot.len(),
                ..BatchAppendInfo::default()
            },
            source,
        })?;
        let start_offset = self.snapshot.len();
        let mut written = BatchAppendInfo {
            start_offset,
            end_offset: start_offset,
            ..BatchAppendInfo::default()
        };
        let result = self.push_iter_inner::<T, I>(values, options, &mut written);
        if written.records != 0 {
            self.immediate_state.note_unsynced();
        }
        if let Err(source) = result {
            if written.records != 0 {
                self.poison.poison();
            }
            return Err(BatchAppendError { written, source });
        }
        Ok(written)
    }

    /// Appends one record of block `T` with `previous` stored as the offset of the previous
    /// record of the same key, when given.
    ///
    /// Fails when `T` is not a block of the format or has a reserved id, with
    /// [`Error::StreamingUnsupported`] for a matrix block and for a keyed block of a format
    /// with the keyed offset chain, and when the writer is refusing after an earlier failure.
    pub fn push_with_prev_key_info<T: VarlitBlock>(
        &mut self,
        value: &T,
        previous: Option<u64>,
    ) -> Result<AppendInfo> {
        self.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
        ensure_registered_block::<T>(self.spec)?;
        if self.spec.index_policy.keyed_offset_chain && T::IS_KEYED {
            return Err(Error::StreamingUnsupported);
        }
        if T::ID >= 0xFFFF_FF00 {
            return Err(Error::ReservedBlockId(T::ID));
        }
        if T::KIND == BlockKind::Matrix {
            return Err(Error::StreamingUnsupported);
        }
        let mandatory = T::IMMEDIATE || value.immediate_if();
        let sequence = self.next_sequence()?;
        let offset = self.snapshot.len();
        let previous_block = self.previous_block(T::ID);
        let mut buffer = std::mem::take(&mut self.staging);
        buffer.clear();
        let prepared = prepare_stream_user_record_into(
            self.spec,
            value,
            sequence,
            offset,
            previous_block,
            previous,
            &mut buffer,
        );
        // Taken out and put back on every path, including the error one: the
        // buffer belongs to the writer, and a failed encode must not cost it.
        let result = match prepared {
            Ok(parts) => {
                let info = parts.info;
                self.ensure_writable()?
                    .append_prepared_chunk(&buffer, &[(T::ID, info)])
                    .map(|()| info)
            }
            Err(err) => Err(err),
        };
        self.staging = buffer;
        let info = result?;
        self.immediate_state.note_unsynced();
        self.apply_immediate::<T>(info, crate::ImmediateOperation::Append, mandatory)?;
        Ok(info)
    }

    /// Appends a tombstone for `key` of keyed block `T`, with `previous` stored as the offset
    /// of the previous record of the key, when given.
    ///
    /// Fails when `T` is not a block of the format, with [`Error::StreamingUnsupported`] for a
    /// format with the keyed offset chain, and when the writer is refusing after an earlier
    /// failure.
    pub fn delete_with_prev_key_info<T: VarlitKeyedBlock>(
        &mut self,
        key: &T::Key,
        previous: Option<u64>,
    ) -> Result<AppendInfo> {
        // every public keyed generic entry point evaluates the
        // compile-time keyedness contract post-monomorphization; the
        // registration below stays as the runtime backstop.
        let () = KeyedBlockContract::<T>::OK;
        self.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
        ensure_registered_block::<T>(self.spec)?;
        if self.spec.index_policy.keyed_offset_chain {
            return Err(Error::StreamingUnsupported);
        }
        let sequence = self.next_sequence()?;
        let offset = self.snapshot.len();
        let record = prepare_stream_tombstone_record::<T>(
            self.spec,
            key,
            sequence,
            offset,
            self.previous_block(TOMBSTONE_BLOCK_ID),
            previous,
        )?;
        let info = self
            .ensure_writable()?
            .append_prepared(TOMBSTONE_BLOCK_ID, record)?;
        self.immediate_state.note_unsynced();
        self.apply_immediate::<T>(info, crate::ImmediateOperation::Delete, T::IMMEDIATE)?;
        Ok(info)
    }

    /// Flushes the file handle's buffered writes. Does not sync to the storage device.
    pub fn flush(&mut self) -> Result<()> {
        self.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
        self.file.flush()?;
        Ok(())
    }

    /// Makes every preceding record durable and visible to readers: a sync
    /// marker closes the records since the last sync, one storage barrier
    /// makes them durable, and the end is published in the file's `VPUB`
    /// block.
    pub fn sync(&mut self) -> Result<()> {
        self.sync_with()
    }

    /// Syncs through the verified commit driver: readiness and the sync
    /// marker, the primary barrier, the publication, then the bookkeeping.
    fn sync_with(&mut self) -> Result<()> {
        use crate::publication_protocol::CommitStep;
        crate::publication_protocol::commit(|step| {
            match step {
                CommitStep::Prepare => {
                    self.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
                    self.append_sync_marker()?;
                    self.check_after_failed_barrier()?;
                }
                CommitStep::PrimarySync => {
                    crate::scalable_fault_point("sync.native_sync");
                    let sync = self.file.sync_all();
                    crate::scalable_fault_point("sync.native_sync");
                    sync?;
                }
                CommitStep::Publish => {
                    // The end of this sync, after its barrier: the durable
                    // boundary readers and the next open start from. One
                    // 24-byte header write, made durable by the next barrier;
                    // until then a crash leaves the previous slot, an earlier
                    // boundary, which only lengthens the walk. Best-effort for
                    // the same reason.
                    let _ = self.file.write_published_end(Some(self.snapshot.len()), None);
                }
                CommitStep::Poison => self.poison.poison(),
                CommitStep::Finish => {
                    self.confirmed = self.snapshot.len();
                    self.immediate_state.reset();
                }
            }
            Ok(())
        })
    }

    /// Checks every record since the last completed barrier when the one after
    /// it failed: a file system may drop pages it could not write, and the
    /// file then reads as storage has it. The markers were computed from the
    /// records as they were appended, so they tell.
    fn check_after_failed_barrier(&mut self) -> Result<()> {
        if !self.file.barrier_has_failed() {
            return Ok(());
        }
        let header_len = self.file.log_start().unwrap_or(self.confirmed);
        let mut tail = crate::sync_marker::MarkedTail::new(header_len, self.confirmed);
        tail.advance(self.spec, &self.snapshot)?;
        if tail.committed() != self.snapshot.len() {
            return Err(Error::ChecksumMismatch {
                offset: tail.committed(),
            });
        }
        self.file.checked_after_barrier();
        Ok(())
    }

    /// Syncs, then releases the writer, reporting the failures a drop has
    /// to swallow.
    ///
    /// Dropping a writer releases it too, but promises no durability and
    /// cannot report an error. `close` makes everything appended durable and
    /// visible with [`Self::sync`] and gives back the writer lock, each step
    /// reporting its own failure.
    pub fn close(mut self) -> Result<()> {
        self.sync()?;
        if let Some(lock) = self._lock.take() {
            lock.release()?;
        }
        Ok(())
    }

    /// Persist all preceding records and publish their end.
    pub fn immediate(&mut self) -> Result<()> {
        self.sync()
    }

    /// Installs the conditions under which an append or deletion is persisted at once.
    ///
    /// Fails with [`Error::InvalidImmediatePolicy`] for a zero record or byte threshold, and
    /// then leaves the installed policy unchanged.
    pub fn set_immediate_policy(&mut self, policy: crate::ImmediatePolicy) -> Result<()> {
        let _permit = self.ensure_writable()?;
        self.immediate_state.policy = policy.validate()?;
        Ok(())
    }

    fn apply_immediate<T: VarlitBlock>(
        &mut self,
        info: AppendInfo,
        operation: crate::ImmediateOperation,
        mandatory: bool,
    ) -> Result<()> {
        let bytes = self.snapshot.len().saturating_sub(info.record_offset);
        let event = self
            .immediate_state
            .event(T::ID, operation, info, bytes, 0, 0);
        if mandatory || self.immediate_state.policy.matches(event) {
            self.immediate().map_err(|source| {
                crate::immediate::appended_immediate_error(info.sequence, source)
            })?;
        }
        Ok(())
    }

    /// The spec this handle was opened with, after the stream's resource
    /// limits were applied.
    pub fn spec(&self) -> FormatSpec {
        self.spec
    }

    /// Returns the counts of what this handle keeps in memory.
    pub fn resident_state(&self) -> StreamResidentState {
        resident_state(self.spec)
    }

    fn push_iter_inner<T, I>(
        &mut self,
        values: I,
        options: BatchOptions,
        written: &mut BatchAppendInfo,
    ) -> Result<()>
    where
        T: VarlitBlock,
        I: IntoIterator,
        I::Item: Borrow<T>,
    {
        let _permit = self.ensure_writable()?;
        ensure_registered_block::<T>(self.spec)?;
        if T::ID >= 0xFFFF_FF00 {
            return Err(Error::ReservedBlockId(T::ID));
        }
        if T::KIND == BlockKind::Matrix
            || (self.spec.index_policy.keyed_offset_chain && T::IS_KEYED)
        {
            return Err(Error::StreamingUnsupported);
        }

        // Both buffers belong to the writer: taken out here and put back on
        // every path before this returns.
        let mut bytes = std::mem::take(&mut self.staging);
        let mut records = std::mem::take(&mut self.staged_records);
        bytes.clear();
        records.clear();
        let result =
            self.push_iter_staged::<T, I>(values, options, written, &mut bytes, &mut records);
        self.staging = bytes;
        self.staged_records = records;
        result
    }

    fn push_iter_staged<T, I>(
        &mut self,
        values: I,
        options: BatchOptions,
        written: &mut BatchAppendInfo,
        bytes: &mut Vec<u8>,
        records: &mut Vec<(u32, AppendInfo)>,
    ) -> Result<()>
    where
        T: VarlitBlock,
        I: IntoIterator,
        I::Item: Borrow<T>,
    {
        // A chunk never outgrows the buffers allocated at open: a caller's
        // larger bounds split the batch into more chunks instead.
        let max_records = options.max_records.min(STAGING_RECORDS);
        let options = BatchOptions {
            max_records,
            max_bytes: options.max_bytes.min(STAGING_CHUNK_BYTES),
        };
        let mut next_sequence = self.sequence;
        let mut next_offset = self.snapshot.len();
        let mut previous_block = self.previous_block(T::ID);

        for value in values {
            let value = value.borrow();
            let mandatory = T::IMMEDIATE || value.immediate_if();
            let sequence = next_sequence.ok_or(Error::SequenceExhausted)?;
            // Straight into the chunk buffer. This used to encode into a
            // per-record `Vec`, copy it in here and drop it, so a batch of N
            // records took N allocations and N payload copies it did not need.
            let before = bytes.len();
            let parts = prepare_stream_user_record_into(
                self.spec,
                value,
                sequence,
                next_offset,
                previous_block,
                None,
                bytes,
            )?;
            let exceeds_records = records.len() >= max_records;
            let exceeds_bytes = before != 0 && bytes.len() > options.max_bytes;
            if exceeds_records || exceeds_bytes {
                // Flush what preceded this record and keep this one as the head
                // of the next chunk. Its offset is still right: the flush
                // advances the native eof to exactly `next_offset`, which is
                // what it was prepared against.
                //
                // The move is one record wide, and it is the price of staging
                // in place — the alternative is knowing the encoded length
                // before encoding, which is what the per-record `Vec` was
                // really buying.
                self.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
                self.ensure_writable()?.append_prepared_chunk_summarized(
                    &bytes[..before],
                    records,
                    written,
                )?;
                records.clear();
                bytes.copy_within(before.., 0);
                bytes.truncate(parts.len);
            }

            next_offset = next_offset.checked_add(parts.len as u64).ok_or(
                Error::ResourceArithmeticOverflow {
                    resource: "batch native offset",
                },
            )?;
            next_sequence = sequence.checked_add(1);
            previous_block = Some(parts.info.record_offset);
            records
                .try_reserve(1)
                .map_err(|_| Error::AllocationFailed {
                    resource: "batch record descriptors",
                    requested: std::mem::size_of::<(u32, AppendInfo)>() as u64,
                })?;
            records.push((T::ID, parts.info));

            let event = self.immediate_state.event(
                T::ID,
                crate::ImmediateOperation::Append,
                parts.info,
                parts.len as u64,
                records.len() as u64,
                bytes.len() as u64,
            );
            let immediate = mandatory || self.immediate_state.policy.matches(event);
            if immediate || bytes.len() >= options.max_bytes || records.len() >= max_records {
                self.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
                self.ensure_writable()?
                    .append_prepared_chunk_summarized(bytes, records, written)?;
                bytes.clear();
                records.clear();
                if immediate {
                    self.immediate().map_err(|source| {
                        crate::immediate::appended_immediate_error(sequence, source)
                    })?;
                    // The sync appended a marker: continue after it.
                    next_offset = self.snapshot.len();
                    next_sequence = self.sequence;
                }
            }
        }
        if !records.is_empty() {
            self.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
            self.ensure_writable()?
                .append_prepared_chunk_summarized(bytes, records, written)?;
        }
        Ok(())
    }

    /// Arms `count` injected native-append failures whose rollback also fails
    /// (round 12, ).
    ///
    /// Fault-testing hook only. Each armed failure makes the next prepared
    /// chunk append behave as
    /// though the native write failed *and* the truncate-or-seek that rolls it
    /// back failed too. That pair is the one path into
    /// `Error::WriteRollbackFailed`; the writer must poison itself so that the
    /// next single-record put or delete is refused.
    ///
    /// The observable contract under this fault is that the call returns
    /// `Error::WriteRollbackFailed` and that *every* later mutation of either
    /// writer - single-record put, single-record delete, and batch - is
    /// refused with `Error::WriterPoisoned`. Nothing is written and nothing is
    /// truncated, so the file is left exactly as a real rolled-back write
    /// leaves it. Thread-local.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_append_rollback_failures(count: u64) {
        INJECTED_APPEND_ROLLBACK_FAILURES.with(|armed| armed.set(count));
    }

    /// Checks the poison flag and issues the witness every mutating entry
    /// point demands. See [`writer_permit`].
    fn ensure_writable(&mut self) -> Result<StreamMutationPermit<'_>> {
        self.writer_permit(STREAM_WRITER_POISON_CONTEXT)
    }

    /// Opens the sync-marker chain at the current EOF, a confirmed end.
    pub(crate) fn begin_sync_chain(&mut self) {
        self.sync_chain = Some(crate::sync_marker::SyncChain::new(self.snapshot.len()));
        self.confirmed = self.snapshot.len();
    }

    /// Closes the open chain link with a sync marker, if the link is not
    /// empty. The marker is an ordinary append.
    pub(crate) fn append_sync_marker(&mut self) -> Result<Option<AppendInfo>> {
        self.check_mutation(STREAM_WRITER_POISON_CONTEXT)?;
        let Some(chain) = self.sync_chain.as_ref() else {
            return Ok(None);
        };
        let offset = self.snapshot.len();
        if chain.start() == offset {
            return Ok(None);
        }
        let payload = chain.payload(offset)?;
        let sequence = self.next_sequence()?;
        // Framed in the staging buffer, which belongs to the writer: taken
        // out here and put back on every path, as a push does.
        let mut bytes = std::mem::take(&mut self.staging);
        bytes.clear();
        let result = (|| -> Result<AppendInfo> {
            let parts = crate::file::prepare_stream_sync_record_into(
                self.spec, &payload, sequence, offset, &mut bytes,
            )?;
            self.ensure_writable()?.append_prepared_chunk(
                &bytes,
                &[(crate::sync_marker::SYNC_BLOCK_ID, parts.info)],
            )?;
            Ok(parts.info)
        })();
        self.staging = bytes;
        let info = result?;
        self.sync_chain = Some(crate::sync_marker::SyncChain::new(self.snapshot.len()));
        Ok(Some(info))
    }

    pub(crate) fn next_sequence(&self) -> Result<u64> {
        self.sequence.ok_or(Error::SequenceExhausted)
    }

    pub(crate) fn previous_block(&self, block_id: u32) -> Option<u64> {
        if !self.spec.index_policy.block_offset_chain {
            return None;
        }
        // `block_tails` is sorted by block id; see `initial_block_tails`.
        self.block_tails
            .binary_search_by_key(&block_id, |(candidate, _)| *candidate)
            .ok()
            .and_then(|index| {
                self.block_tails[index]
                    .1
                    .as_ref()
                    .map(|tail| tail.record_offset)
            })
    }
}
