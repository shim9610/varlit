// Creating and opening native files: create, open for writing, read-only, scan
// and lazy opens, and the checks each runs before handing back a file. Included
// into `file.rs` with `include!`, so it shares that module's scope.

fn lazy_metadata_error(error: Error, source: LazyOpenSource) -> Error {
    match error {
        Error::InvalidIndexSegment => Error::LazyOpenMetadataUnavailable { metadata: source },
        other => other,
    }
}

fn ensure_lazy_verification_policy(spec: FormatSpec) -> Result<()> {
    if spec.read_limits.read_validation != Some(crate::ReadValidation::TRUSTED)
        && spec
            .read_limits
            .resolve()
            .effective_integrity_verification()
            == IntegrityVerification::AtOpen
    {
        return Err(Error::LazyOpenVerificationRequiresScan);
    }
    Ok(())
}

fn ensure_lazy_writer_policy(spec: FormatSpec) -> Result<()> {
    for (enabled, policy) in [
        (spec.index_policy.checkpoint_on_flush, "checkpoint_on_flush"),
        (spec.index_policy.segment_on_flush, "segment_on_flush"),
    ] {
        if enabled {
            return Err(Error::LazyWriterIndexPolicy { policy });
        }
    }
    Ok(())
}

impl VarlitFile {
    /// Creates the file at `path` and returns a read-write handle. An existing file is
    /// truncated; [`Self::create_new`] refuses an existing path instead.
    pub fn create<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Self::create_impl(spec, path.as_ref(), false)
    }

    /// Creates a new native file, failing if `path` already exists.
    ///
    /// Unlike [`VarlitFile::create`], this never truncates or reuses an
    /// existing file, so callers that must prove they created and own the
    /// file (for example diagnostic scaffolding) cannot destroy caller data.
    pub fn create_new<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Self::create_impl(spec, path.as_ref(), true)
    }

    fn create_impl(spec: FormatSpec, path: &Path, exclusive: bool) -> Result<Self> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_create()
            .resolve_positional_rule_for_create();
        spec.validate()?;
        ensure_native_write_limits(spec)?;
        if spec.has_matrix_blocks() {
            return Err(Error::MatrixDimensionsRequired);
        }
        let path = path.to_path_buf();
        let lock = WriterLock::acquire(&path)?;
        // Everything past the acquisition runs inside `with_writer_lock`, so a
        // failure gives the claim back before the error propagates instead of at
        // scope exit; see `release_writer_lock_after_failure`.
        with_writer_lock(lock, |lock| {
            Self::create_locked(spec, path, exclusive, lock)
        })
    }

    fn create_locked(
        spec: FormatSpec,
        path: PathBuf,
        exclusive: bool,
        lock: &mut WriterLock,
    ) -> Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        if exclusive {
            options.create_new(true);
        } else {
            options.create(true);
        }
        let file = PrimaryFile::new(
            crate::primary_file::open_data_file(&mut options, &path)?,
            None,
        );
        Self::create_on_open_file(spec, path, file, lock)
    }

    /// Creates on the rewrite temp of a keyed merge or compaction, through the
    /// handle that created it.
    ///
    /// `file` is the handle [`create_rewrite_temp_file`] opened with
    /// `create_new`, so the object written is the one this operation created
    /// whatever `path` names by now. Opening `path` a second time instead would
    /// follow a symbolic link left under that name in the meantime and truncate
    /// the file it points at. `path` still names the lock marker and is what
    /// the caller later renames; the caller checks it against the object before
    /// publishing.
    pub(super) fn create_on_rewrite_temp(
        spec: FormatSpec,
        path: &Path,
        file: PrimaryFile,
    ) -> Result<Self> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_create()
            .resolve_positional_rule_for_create();
        spec.validate()?;
        ensure_native_write_limits(spec)?;
        if spec.has_matrix_blocks() {
            return Err(Error::MatrixDimensionsRequired);
        }
        let path = path.to_path_buf();
        let lock = WriterLock::acquire(&path)?;
        with_writer_lock(lock, |lock| {
            Self::create_on_open_file(spec, path, file, lock)
        })
    }

    /// Everything a create does once it holds the file open: lock, truncate,
    /// header, handle state. It never opens `path`.
    fn create_on_open_file(
        spec: FormatSpec,
        path: PathBuf,
        mut file: PrimaryFile,
        lock: &mut WriterLock,
    ) -> Result<Self> {
        // bind the single-writer object lock before any destructive
        // initialization. Opening with `.truncate(true)` would clear the new
        // object inside the pre-bind window where a concurrent creator that
        // lost the race could still hold an unbound handle to it.
        lock.bind_native(file.raw(), &path)?;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        let header_extensions = write_file_header(spec, &mut file)?;
        let snapshot = SnapshotFile::new(file.try_clone()?)?;
        // Opened now so the first durability request opens nothing by name.
        let pending_parent_directory = open_parent_directory(&path).ok();
        let mut file = Self {
            spec,
            path,
            file: RecordFile::new(
                file.with_device_flush(spec.device_flush)
                    .with_len_limit(spec.read_limits.file_len_limit()),
            ),
            index: ResidentIndex::none_retained_created(snapshot.clone(), spec),
            snapshot,
            mode: OpenMode::ReadWrite,
            follow_scan: None,
            batch_buffer: None,
            header_extensions,
            sequence_state: SequenceState::Available(0),
            block_tails: BlockTails::new_empty().for_writer(spec)?,
            segment_cursor: SegmentCursor::new_empty(),
            uncommitted_since_commit: false,
            auto_commits: 0,
            commit_scope: CommitScope::FRESH,
            record_buffer: writer_record_buffer(spec)?,
            immediate_state: Default::default(),
            appended_since_digest: false,
            last_resident_block_id: None,
            keyed_tails: KeyedTails::new_empty(),
            // this handle established the pathname, so its
            // directory entry is not durable until the first durability
            // request syncs the parent directory.
            tiles: std::cell::OnceCell::new(),
            keyed: std::cell::OnceCell::new(),
            record_cache: std::cell::RefCell::new(ChunkCache::for_spec(spec)?),
            keyed_scratch: std::cell::RefCell::new(keyed_access::scratch_for_spec(spec)?),
            chain: std::cell::RefCell::new(chain_io::ChainIo::for_spec(spec)?),
            pending_pathname_parent_sync: true,
            pending_parent_directory,
            opened_after_crash: false,
            poison: PoisonFlag::healthy(),
            _lock: None,
            log: None,
        };
        // Keyed storage's metadata is the first record of the log, where an
        // open looks for it.
        file.create_keyed_storage()?;
        // A log region of a format without a matrix was laid out with keyed
        // storage: from here on the handle's records are the region's.
        if file.log_region_in_keyed_meta() {
            file.attach_log_region()?;
        }
        file.write_embedded_manifest_if_needed()?;
        file.mark_writer_open()?;
        file.open_published_end()?;
        Ok(file)
    }

    /// As [`Self::create`], for a format with matrix blocks: `dims` gives the extent of each
    /// declared matrix dimension, and a growing dimension must be given its `rows_per_chunk`. An
    /// existing file is truncated; [`Self::create_new_with_dims`] refuses one instead. A format
    /// without matrix blocks is created as by [`Self::create`].
    pub fn create_with_dims<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        dims: MatrixDimensions,
    ) -> Result<Self> {
        Self::create_with_dims_impl(spec, path.as_ref(), dims, false)
    }

    /// Creates a new native matrix file, failing if `path` already exists.
    ///
    /// Unlike [`VarlitFile::create_with_dims`], this never reuses or truncates
    /// an existing file object: the exclusive create *is* the ownership claim,
    /// and the same handle is kept locked from that claim through the complete
    /// matrix initialization. Diagnostic scaffolding (the format self-test)
    /// must use this instead of claiming the pathname with a separate handle
    /// and then re-opening it by name.
    pub fn create_new_with_dims<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        dims: MatrixDimensions,
    ) -> Result<Self> {
        Self::create_with_dims_impl(spec, path.as_ref(), dims, true)
    }

    fn create_with_dims_impl(
        spec: FormatSpec,
        path: &Path,
        dims: MatrixDimensions,
        exclusive: bool,
    ) -> Result<Self> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_create()
            .resolve_positional_rule_for_create();
        spec.validate()?;
        ensure_native_write_limits(spec)?;
        if !spec.has_matrix_blocks() {
            return Self::create_impl(spec, path, exclusive);
        }
        // The growing dimension's declared value must equal `rows_per_chunk`.
        // Tiled storage leaves dimension 0 unbounded and adds tiles as rows
        // arrive, so the value no longer routes anything; the check keeps the
        // declaration's meaning unchanged for formats written against it.
        if let Some(growing) = spec.growing_matrix {
            let declared = dims
                .get(growing.name)
                .ok_or_else(|| Error::MatrixDimensionMissing(growing.name.to_string()))?;
            if declared != growing.rows_per_chunk {
                return Err(Error::MatrixSizeMismatch {
                    expected: growing.rows_per_chunk,
                    actual: declared,
                });
            }
        }
        let path = path.to_path_buf();
        let lock = WriterLock::acquire(&path)?;
        // As in `create_impl`: a failure past the acquisition gives the claim
        // back before the error propagates.
        with_writer_lock(lock, |lock| {
            Self::create_with_dims_locked(spec, path, dims, exclusive, lock)
        })
    }

    fn create_with_dims_locked(
        spec: FormatSpec,
        path: PathBuf,
        dims: MatrixDimensions,
        exclusive: bool,
        lock: &mut WriterLock,
    ) -> Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        if exclusive {
            options.create_new(true);
        } else {
            options.create(true);
        }
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(&mut options, &path)?,
            None,
        );
        // bind the single-writer object lock before any destructive
        // initialization; see `create_impl`.
        lock.bind_native(file.raw(), &path)?;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        let header_extensions = write_file_header(spec, &mut file)?;
        // stamp a fresh creation nonce so this logical matrix is
        // distinguishable from any earlier matrix that lived in the same OS
        // file object at the same layout offsets.
        // Distinguishes this matrix from any earlier one that lived in the same
        // file object; kept in the matrix's metadata record.
        let creation_nonce = fresh_matrix_creation_nonce();
        let snapshot = SnapshotFile::new(file.try_clone()?)?;
        // Opened now so the first durability request opens nothing by name.
        let pending_parent_directory = open_parent_directory(&path).ok();
        let mut file = Self {
            spec,
            path,
            file: RecordFile::new(
                file.with_device_flush(spec.device_flush)
                    .with_len_limit(spec.read_limits.file_len_limit()),
            ),
            index: ResidentIndex::none_retained_created(snapshot.clone(), spec),
            snapshot,
            mode: OpenMode::ReadWrite,
            follow_scan: None,
            batch_buffer: None,
            header_extensions,
            sequence_state: SequenceState::Available(0),
            block_tails: BlockTails::new_empty().for_writer(spec)?,
            segment_cursor: SegmentCursor::new_empty(),
            uncommitted_since_commit: false,
            auto_commits: 0,
            commit_scope: CommitScope::FRESH,
            record_buffer: writer_record_buffer(spec)?,
            immediate_state: Default::default(),
            appended_since_digest: false,
            last_resident_block_id: None,
            keyed_tails: KeyedTails::new_empty(),
            // this handle established the pathname, so its
            // directory entry is not durable until the first durability
            // request syncs the parent directory.
            tiles: std::cell::OnceCell::new(),
            keyed: std::cell::OnceCell::new(),
            record_cache: std::cell::RefCell::new(ChunkCache::for_spec(spec)?),
            keyed_scratch: std::cell::RefCell::new(keyed_access::scratch_for_spec(spec)?),
            chain: std::cell::RefCell::new(chain_io::ChainIo::for_spec(spec)?),
            pending_pathname_parent_sync: true,
            pending_parent_directory,
            opened_after_crash: false,
            poison: PoisonFlag::healthy(),
            _lock: None,
            log: None,
        };
        file.create_tiles(&dims, creation_nonce)?;
        // Keyed storage in the same format shares the matrix's ring.
        file.create_keyed_storage_on_matrix()?;
        // The log region was laid out with the matrix: from here on the
        // handle's records are the region's.
        file.attach_log_region()?;
        file.write_embedded_manifest_if_needed()?;
        file.mark_writer_open()?;
        file.open_published_end()?;
        Ok(file)
    }

    /// Opens a read-only handle that keeps **no** record directory, and hands
    /// the directory to the caller.
    ///
    /// The last thing about an open that still scales with the file is the
    /// 16-byte directory slot per record. This is the option that removes it
    /// from varlit's side. It is not a reduction in capability: `blocks`,
    /// `scan`, `keyed_blocks`, `metadata`, `verify_all` and the rest all still
    /// work — through [`with_directory`](Self::with_directory), which is where
    /// the directory now is.
    ///
    /// ```ignore
    /// let mut index = Vec::new();
    /// let file = VarlitFile::open_readonly_without_directory(spec, path, &mut index)?;
    /// let points = file.with_directory(&index)?.blocks::<Point>()?;
    /// // and `file.blocks::<Point>()` refuses with `NoResidentDirectory`,
    /// // naming `with_directory`, rather than answering as if empty.
    /// ```
    ///
    /// **`index` is output, not scratch** — the one place in this crate where a
    /// caller-supplied buffer is kept rather than reused. That is deliberate
    /// and it is why the parameter is not optional: a handle that keeps no
    /// directory cannot produce one afterwards, so a caller who did not take it
    /// here would have no way to read the file positionally at all. Taking the
    /// buffer is what makes the option impossible to half-use.
    ///
    /// Read-only. A writer keeps its directory unconditionally: the checkpoint
    /// cadence, the segment cursor and the append rollback all resolve
    /// positions through it, so there is nothing to hand over.
    pub fn open_readonly_without_directory<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        index: &mut Vec<RecordIndexEntry>,
    ) -> Result<Self> {
        Self::open_readonly_inner(spec, path, index, DirectoryRetention::None)
    }

    /// Opens a read-write handle.
    ///
    /// **This allocates the scan's entry buffer.**
    /// [`open_with_scratch`](Self::open_with_scratch) takes the caller's
    /// instead; see [`open_readonly_with_scratch`](Self::open_readonly_with_scratch)
    /// for what that buffer is and why the caller owns it.
    pub fn open<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Self::open_with_lock_policy(spec, path, WriterLockBreakPolicy::Refuse)
    }

    /// Explicitly reconstructs writer state using the normal scanning open.
    /// Like [`Self::open`], this can recover/truncate an uncommitted tail.
    pub fn open_scan<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Self::open(spec, path)
    }

    /// Opens a read-write handle, scanning into the caller's buffer.
    ///
    /// See [`open_readonly_with_scratch`](Self::open_readonly_with_scratch):
    /// `scratch` is scratch, not output, and is cleared on entry.
    pub fn open_with_scratch<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        scratch: &mut Vec<RecordIndexEntry>,
    ) -> Result<Self> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_open(path.as_ref());
        spec.validate()?;
        ensure_native_open_limits(spec)?;
        let path = path.as_ref().to_path_buf();
        let lock = WriterLock::acquire(&path)?;
        // Every way this open can fail - a rejected header, a version or schema
        // mismatch, a read-limit refusal, a corrupt tail - happens after the
        // claim was taken, so all of them release it here. See
        // `with_writer_lock`.
        with_writer_lock(lock, |lock| {
            Self::open_locked_with_scratch(spec, path, lock, scratch)
        })
    }

    fn open_locked(spec: FormatSpec, path: PathBuf, lock: &mut WriterLock) -> Result<Self> {
        let mut scratch = BufferedScan::new(spec);
        Self::open_locked_with_scratch(spec, path, lock, &mut scratch)
    }

    fn open_locked_with_scratch<B: ScanBuffer>(
        mut spec: FormatSpec,
        path: PathBuf,
        lock: &mut WriterLock,
        scratch: &mut B,
    ) -> Result<Self> {
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(OpenOptions::new().read(true).write(true), &path)?,
            None,
        );
        lock.bind_native(file.raw(), &path)?;
        let (header_len, header_extensions) = read_primary_header(&mut spec, &mut file)?;
        // Logical: measured once the header has installed the anchor layout.
        check_open_file_len(spec, &file)?;
        let append_start = header_len;
        let until = linked_committed_end(spec, &file, append_start, &header_extensions)?;
        let mut index = load_generation_index_until(
            spec,
            &mut file,
            append_start,
            ScanIntent::Writer,
            scratch,
            until,
        )?;
        // The sequence high-water mark and the block tails come from the scan
        // rather than from the index, because the index is filtered: a
        // non-resident block's records are on disk and not in it.
        let sequence_state = index.sequence_state();
        let block_tails = index.block_tails()?.for_writer(spec)?;
        let frames_verified = index.frames_verified;
        let boundaries = index.boundaries.take();
        let base_records = index.base_records;
        let base_segment = index.base_segment;
        let index = &*scratch;
        // The crash verdict has to be read *before* the handle exists, because
        // truncation happens here and would destroy the evidence it decides
        // about. `mark_writer_open` re-reads it for the handle's own field; the
        // two agree because nothing has written the block in between.
        let previous_writer_crashed = decode_liveness_flags(header_len, &header_extensions)?
            .is_some_and(|flags| flags & LIVENESS_FLAG_DIRTY != 0);
        let pending_mark = truncate_uncommitted_tail_if_needed(
            spec,
            &mut file,
            append_start,
            index,
            previous_writer_crashed,
        )?;
        let derived = derive_index_state(index.entries(), false)?;
        let segment_cursor =
            SegmentCursor::rebased(derived.segment_cursor, base_records, base_segment);
        let snapshot = SnapshotFile::from_file_with_len(file.try_clone()?, file.len()?)?;
        let opened = Self {
            spec,
            path,
            file: RecordFile::new(
                file.with_device_flush(spec.device_flush)
                    .with_len_limit(spec.read_limits.file_len_limit()),
            ),
            index: ResidentIndex::none_retained_opened(
                snapshot.clone(),
                spec,
                opened_record_count(spec, base_records, index.record_count())?,
                frames_verified,
                boundaries,
            ),
            snapshot,
            mode: OpenMode::ReadWrite,
            follow_scan: None,
            batch_buffer: None,
            header_extensions,
            sequence_state,
            block_tails,
            tiles: std::cell::OnceCell::new(),
            keyed: std::cell::OnceCell::new(),
            record_cache: std::cell::RefCell::new(ChunkCache::for_spec(spec)?),
            keyed_scratch: std::cell::RefCell::new(keyed_access::scratch_for_spec(spec)?),
            chain: std::cell::RefCell::new(chain_io::ChainIo::for_spec(spec)?),
            segment_cursor,
            uncommitted_since_commit: false,
            auto_commits: 0,
            commit_scope: CommitScope::FRESH,
            record_buffer: writer_record_buffer(spec)?,
            immediate_state: Default::default(),
            appended_since_digest: false,
            last_resident_block_id: index.last_entry()?.map(|entry| entry.block_id),
            keyed_tails: KeyedTails::new_empty(),
            pending_pathname_parent_sync: false,
            pending_parent_directory: None,
            opened_after_crash: false,
            poison: PoisonFlag::healthy(),
            _lock: None,
            log: None,
        };
        let (opened, ()) = opened.finish_writer_open(|writer| {
            writer.check_keyed_storage_created()?;
            writer.mark_writer_open()?;
            if let Some(from) = pending_mark {
                writer.recover_marked_tail(from)?;
            }
            // Keyed storage on the matrix's ring reads through the matrix
            // writer's ring: both open now.
            // So does a log region: its end is what the matrix's ring published,
            // or keyed storage's own ring in a file without a matrix.
            // Keyed storage with a ring of its own opens its writer now too, so
            // that the writer's reads show what its ring published.
            if writer.spec.keyed_storage.is_some()
                || (matches!(writer.spec.log_storage(), crate::LogStorage::Region)
                    && writer.spec.has_matrix_blocks())
                || writer.log_region_in_keyed_meta()
            {
                writer.open_tiles_now()?;
            }
            writer.open_published_end()?;
            writer.clear_ring_free_space()?;
            Ok(())
        })?;
        Ok(opened)
    }

    /// As [`Self::open`], except that an existing writer lock is handled as `policy` says (see
    /// [`WriterLockBreakPolicy`]) instead of always being refused.
    pub fn open_with_lock_policy<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        policy: WriterLockBreakPolicy,
    ) -> Result<Self> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_open(path.as_ref());
        spec.validate()?;
        ensure_native_open_limits(spec)?;
        let path = path.as_ref().to_path_buf();
        let lock = WriterLock::acquire_with_policy(&path, policy)?;
        // A broken stale claim that then fails to open must not become a new
        // stale claim of this process's own making.
        with_writer_lock(lock, |lock| Self::open_locked(spec, path, lock))
    }

    /// Opens a read-only handle.
    ///
    /// Starts from the newest anchor that carries an open summary, so it
    /// frames about one anchor spacing whatever the file's size, and then
    /// keeps the record count rather than a list of every record. A file
    /// shorter than one spacing, or one with no usable anchor, is walked from
    /// the start and keeps its list, as before.
    /// [`open_readonly_with_scratch`](Self::open_readonly_with_scratch) instead
    /// fills a reusable caller-owned entry array, which retains its result-size limit.
    pub fn open_readonly<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        let mut scratch = BufferedScan::new(spec);
        Self::open_readonly_inner(spec, path, &mut scratch, DirectoryRetention::Keep)
    }

    /// Explicitly reconstructs read-only state by scanning, keeping no directory.
    /// Returns scan/I/O/resource errors; never changes the input file.
    pub fn open_readonly_scan<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        let mut scratch = BufferedScan::new(spec);
        Self::open_readonly_inner(spec, path, &mut scratch, DirectoryRetention::None)
    }

    /// Opens a read-only handle, scanning into the caller's buffer.
    ///
    /// `scratch` is where the open path builds the entries it reads out of the
    /// file. It is **scratch, not output**: the handle keeps a 16-byte
    /// directory slot per record and rebuilds each entry from the record when
    /// asked, so nothing in `scratch` is retained past this call and the caller
    /// may clear it, reuse it for the next open, or drop it.
    ///
    /// Taking it here is the point. The entry buffer is the largest allocation
    /// an open makes — it scales with record count — and a library that sizes
    /// and owns it decides the caller's memory for them. Opening a thousand
    /// files through one buffer allocates once, not a thousand times.
    ///
    /// The buffer is cleared on entry, so its previous contents never leak into
    /// this file's index.
    pub fn open_readonly_with_scratch<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        scratch: &mut Vec<RecordIndexEntry>,
    ) -> Result<Self> {
        Self::open_readonly_inner(spec, path, scratch, DirectoryRetention::Keep)
    }

    fn open_readonly_inner<P: AsRef<Path>, B: ScanBuffer>(
        spec: FormatSpec,
        path: P,
        scratch: &mut B,
        retention: DirectoryRetention,
    ) -> Result<Self> {
        let mut spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_open(path.as_ref());
        spec.validate()?;
        ensure_native_open_limits(spec)?;
        let path = path.as_ref().to_path_buf();
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(OpenOptions::new().read(true), &path)?,
            None,
        );
        let (header_len, header_extensions) = read_primary_header(&mut spec, &mut file)?;
        // A reader stops at the published end: what a writer has written but
        // not yet published (a durable commit whose barrier has not
        // returned) is not there for it.
        if let Some(slots_at) = published_end_slots_at(header_len, &header_extensions)? {
            file.bound_by_published_end(slots_at, header_len);
        }
        // Logical: measured once the header has installed the anchor layout.
        check_open_file_len(spec, &file)?;
        let append_start = header_len;
        let mut scanned =
            load_generation_index(spec, &mut file, append_start, ScanIntent::ReadOnly, scratch)?;

        let sequence_state = scanned.sequence_state();
        let block_tails = scanned.block_tails()?;
        let frames_verified = scanned.frames_verified;
        let boundaries = scanned.boundaries.take();
        // The snapshot comes from the scan, not from the resident list. The
        // list is filtered — a non-resident block's records are on disk and not
        // in it, exactly as `open_locked`'s comment says — so binding the
        // snapshot to its last entry stopped a read-only handle at the last
        // *resident* record. Under a markerless policy that ends on a
        // non-resident block, that is before every record of that block, and
        // `block_chain`, the published way to reach one, walks through the
        // snapshot.
        //
        // It is still not the file's physical length: a torn trailing record
        // must leave the snapshot at the end of the last complete record, and
        // under a marker policy the uncommitted tail a writer open would delete
        // must not be visible here either. Both facts belong to the scan.
        let logical_len = scanned.physical_end(append_start);
        // An open that resumed at an anchor holds only the records after it,
        // so it cannot keep a whole-file list; it keeps the count instead.
        let base_records = scanned.base_records;
        let base_segment = scanned.base_segment;
        let retention = if base_records > 0 {
            DirectoryRetention::None
        } else {
            retention
        };
        let index = &*scratch;
        let derived = derive_index_state(index.entries(), false)?;
        let segment_cursor =
            SegmentCursor::rebased(derived.segment_cursor, base_records, base_segment);
        let snapshot = SnapshotFile::from_file_with_len(file.try_clone()?, logical_len)?;
        let mut opened = Self {
            spec,
            path,
            file: RecordFile::new(
                file.with_device_flush(spec.device_flush)
                    .with_len_limit(spec.read_limits.file_len_limit()),
            ),
            index: match retention {
                // Not "built and then dropped": a caller that asked for no
                // directory never has one allocated on its behalf. `N` slots is
                // the largest thing an open would have taken, and the point of
                // the option is that varlit does not take it.
                // The scan counted the records; keeping that one number is what
                // spares every later read a counting walk.
                DirectoryRetention::None => ResidentIndex::none_retained_opened(
                    snapshot.clone(),
                    spec,
                    opened_record_count(spec, base_records, index.record_count())?,
                    frames_verified,
                    boundaries,
                ),
                DirectoryRetention::Keep => ResidentIndex::adopt_generation(
                    index,
                    snapshot.clone(),
                    spec,
                    frames_verified,
                    boundaries,
                )?,
            },
            snapshot,
            mode: OpenMode::ReadOnly,
            follow_scan: None,
            batch_buffer: None,
            header_extensions,
            sequence_state,
            block_tails,
            tiles: std::cell::OnceCell::new(),
            keyed: std::cell::OnceCell::new(),
            record_cache: std::cell::RefCell::new(ChunkCache::for_spec(spec)?),
            keyed_scratch: std::cell::RefCell::new(keyed_access::scratch_for_spec(spec)?),
            chain: std::cell::RefCell::new(chain_io::ChainIo::for_spec(spec)?),
            segment_cursor,
            uncommitted_since_commit: false,
            auto_commits: 0,
            commit_scope: CommitScope::FRESH,
            record_buffer: Vec::new(),
            immediate_state: Default::default(),
            appended_since_digest: false,
            last_resident_block_id: index.last_entry()?.map(|entry| entry.block_id),
            keyed_tails: KeyedTails::new_empty(),
            pending_pathname_parent_sync: false,
            pending_parent_directory: None,
            opened_after_crash: false,
            poison: PoisonFlag::healthy(),
            _lock: None,
            log: None,
        };
        opened.open_tiles_now()?;
        // Read-only opens return at once; a writer takes over the end.
        opened.open_published_end()?;
        Ok(opened)
    }
}

/// Where a linked-commit file's committed prefix ends, for a writer opening
/// it: the published end, then at most [`crate::LINKED_COMMIT_BOUND`] bytes
/// of verified links past it. `None` for every other commit policy, whose
/// writers load to the end of the file.
fn linked_committed_end(
    spec: FormatSpec,
    file: &PrimaryFile,
    append_start: u64,
    header_extensions: &[u8],
) -> Result<Option<u64>> {
    if !spec.commit_policy.linked() {
        return Ok(None);
    }
    let published = match published_end_slots_at(append_start, header_extensions)? {
        Some(slots_at) => match file.published_at(slots_at)? {
            crate::published_end::Published::Bounded(end) => end.max(append_start),
            crate::published_end::Published::Unbounded => append_start,
            crate::published_end::Published::Unreadable => {
                return Err(Error::InvalidCanonicalEncoding(
                    "the published end slots are damaged",
                ));
            }
        },
        None => append_start,
    };
    let len = file.len()?;
    if published > len {
        return Err(Error::CorruptTail { offset: len });
    }
    let snapshot = SnapshotFile::from_file_with_len(file.try_clone()?, len)?;
    crate::linked_commit::committed_end(spec, &snapshot, append_start, published).map(Some)
}
include!("lifecycle/recover.rs");
include!("lifecycle/lazy.rs");
