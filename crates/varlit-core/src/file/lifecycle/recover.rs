// Opening a file for recovery.

// Included by `lifecycle.rs`, whose module it shares.

impl VarlitFile {
    /// Opens the file for reading and writing through a recovery scan. See
    /// [`Self::open_recover_with_report`], which also returns what recovery did.
    pub fn open_recover<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Ok(Self::open_recover_with_report(spec, path)?.0)
    }

    /// Opens the file for reading and writing through a recovery scan, which verifies the checksums
    /// the format stores, and returns the handle with a [`RecoveryReport`]. A damaged or incomplete
    /// tail is cut off under [`RecoveryPolicy::TruncateTail`](crate::RecoveryPolicy::TruncateTail).
    /// With a transaction-marker commit policy, records after the last commit marker are cut off,
    /// or kept and marked under [`RecoveryPolicy::MarkTail`](crate::RecoveryPolicy::MarkTail) when
    /// the previous writer did not close the file.
    pub fn open_recover_with_report<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
    ) -> Result<(Self, RecoveryReport)> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_open(path.as_ref());
        spec.validate()?;
        ensure_native_open_limits(spec)?;
        let path = path.as_ref().to_path_buf();
        let lock = WriterLock::acquire(&path)?;
        // This shape is a pair, not a bare `VarlitFile`, so it uses
        // `with_writer_lock_value` and installs the claim itself.
        let ((mut file, report), lock) =
            with_writer_lock_value(lock, |lock| Self::open_recover_locked(spec, path, lock))?;
        file._lock = Some(lock);
        Ok((file, report))
    }

    fn open_recover_locked(
        spec: FormatSpec,
        path: PathBuf,
        lock: &mut WriterLock,
    ) -> Result<(Self, RecoveryReport)> {
        let mut scratch = BufferedScan::new(spec);
        Self::open_recover_locked_with_scratch(spec, path, lock, &mut scratch)
    }

    fn open_recover_locked_with_scratch<B: ScanBuffer>(
        spec: FormatSpec,
        path: PathBuf,
        lock: &mut WriterLock,
        scratch: &mut B,
    ) -> Result<(Self, RecoveryReport)> {
        let mut spec = spec.with_strict_read_validation();
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(OpenOptions::new().read(true).write(true), &path)?,
            None,
        );
        lock.bind_native(file.raw(), &path)?;
        let original_len = check_open_file_len(spec, &file)?;
        let (header_len, header_extensions) = read_primary_header(&mut spec, &mut file)?;
        let append_start = header_len;
        let until = linked_committed_end(spec, &file, append_start, &header_extensions)?;
        let mut index = load_generation_index_until(
            spec,
            &mut file,
            append_start,
            ScanIntent::Recover,
            scratch,
            until,
        )?;
        let sequence_state = index.sequence_state();
        let block_tails = index.block_tails()?.for_writer(spec)?;
        let frames_verified = index.frames_verified;
        let boundaries = index.boundaries.take();
        let base_records = index.base_records;
        let base_segment = index.base_segment;
        let index = &*scratch;
        // Read before the truncation for the same reason as in
        // `open_locked_with_scratch`: the truncation would destroy the
        // evidence it decides about. A recovery open is a writer open like
        // any other, so a crashed predecessor's tail is marked under
        // `MarkTail` here too rather than cut (issue #193).
        let previous_writer_crashed = decode_liveness_flags(header_len, &header_extensions)?
            .is_some_and(|flags| flags & LIVENESS_FLAG_DIRTY != 0);
        let pending_mark = truncate_uncommitted_tail_if_needed(
            spec,
            &mut file,
            append_start,
            index,
            previous_writer_crashed,
        )?;
        let recovered_len = file.len()?;
        let derived = derive_index_state(index.entries(), false)?;
        let segment_cursor =
            SegmentCursor::rebased(derived.segment_cursor, base_records, base_segment);
        let records_preserved = index.record_count();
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
        opened.finish_writer_open(|writer| {
        writer.check_keyed_storage_created()?;
        writer.mark_writer_open()?;
        // A marked tail is kept, so its records count as preserved and the
        // recovered length is the file's length once marking committed it.
        let report = match pending_mark {
            Some(from) => {
                let marked = writer.recover_marked_tail(from)?;
                RecoveryReport {
                    original_len,
                    recovered_len: writer.file.len()?,
                    records_preserved: records_preserved.saturating_add(marked),
                }
            }
            None => RecoveryReport {
                original_len,
                recovered_len,
                records_preserved,
            },
        };
        writer.open_tiles_now()?;
        writer.open_published_end()?;
        writer.clear_ring_free_space()?;
            Ok(report)
        })
    }
}
