// Opening a file from its published digest, without scanning it.

// Included by `lifecycle.rs`, whose module it shares.

impl VarlitFile {
    /// Opens read-only using only the selected summary metadata, without a full scan.
    ///
    /// Uses the header-tail table when declared, otherwise the trailing digest.
    /// Returns errors directly; never substitutes a full scan or another summary
    /// source after an error. `LazyOpenMetadataUnavailable` means the selected
    /// summary is missing, stale or structurally invalid. I/O, allocation,
    /// checksum and resource errors retain their existing variants.
    ///
    /// The handle keeps no directory. Use `block_chain`, `block_tail_offset`,
    /// `read_block_at`, entry-taking `_into` reads, or `record_map` as appropriate.
    /// Position-based operations require a caller-provided directory.
    ///
    /// After an error, callers may explicitly choose [`Self::open_readonly_scan`]
    /// or [`Self::open_readonly_lazy_or_scan`]. AtOpen full-payload verification
    /// returns `LazyOpenVerificationRequiresScan` without starting a scan.
    pub fn open_readonly_lazy<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Ok(Self::open_readonly_lazy_with_report(spec, path)?.0)
    }

    /// [`open_readonly_lazy`](Self::open_readonly_lazy), and which of the two
    /// metadata sources it used; this API never reports `FullScan`.
    pub fn open_readonly_lazy_with_report<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
    ) -> Result<(Self, LazyOpenSource)> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_open(path.as_ref());
        spec.validate()?;
        ensure_native_open_limits(spec)?;
        ensure_lazy_verification_policy(spec)?;
        let source = if spec.index_policy.header_tails {
            LazyOpenSource::HeaderTails
        } else {
            LazyOpenSource::Digest
        };
        let file = Self::open_readonly_from_digest(spec, path.as_ref(), source)
            .map_err(|error| lazy_metadata_error(error, source))?;
        Ok((file, source))
    }

    /// Opens from metadata, falling back to a full scan on failure.
    /// This explicitly preserves the former `open_readonly_lazy` behavior.
    pub fn open_readonly_lazy_or_scan<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Ok(Self::open_readonly_lazy_or_scan_with_report(spec, path)?.0)
    }

    /// Like [`Self::open_readonly_lazy_or_scan`], reporting the route taken.
    /// Metadata errors other than missing-limit/authorization errors can cause
    /// a scan; its result is returned. Use strict lazy open to retain that error.
    pub fn open_readonly_lazy_or_scan_with_report<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
    ) -> Result<(Self, LazyOpenSource)> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_open(path.as_ref());
        spec.validate()?;
        ensure_native_open_limits(spec)?;
        let path = path.as_ref().to_path_buf();
        // The header table first, because nothing appended can hide it; the
        // digest second, because a file written before the option existed has
        // only that. Each failure is a fall-through, not an error, exactly as
        // the digest already falls through to the scan.
        if spec.index_policy.header_tails
            && let Ok(file) =
                Self::open_readonly_from_digest(spec, &path, LazyOpenSource::HeaderTails)
        {
            return Ok((file, LazyOpenSource::HeaderTails));
        }
        match Self::open_readonly_from_digest(spec, &path, LazyOpenSource::Digest) {
            Ok(file) => Ok((file, LazyOpenSource::Digest)),
            // Only a *spec-level* refusal propagates, exactly as it does for
            // the segment chain: those describe the caller's configuration and
            // the scan would give the same answer.
            Err(error @ Error::MissingResourceLimit { .. })
            | Err(error @ Error::TrustedUnboundedRequiresExplicitApi { .. }) => Err(error),
            Err(_) => {
                // The scan needs somewhere to put the entries it frames. This
                // buffer is transient — the handle keeps no directory either
                // way — but it is `N` entries while it lives, which is the cost
                // of the fallback and is why the report exists.
                let mut scratch = BufferedScan::new(spec);
                let file =
                    Self::open_readonly_inner(spec, path, &mut scratch, DirectoryRetention::None)?;
                Ok((file, LazyOpenSource::FullScan))
            }
        }
    }

    /// Opens a writer using only the selected summary metadata, without a full scan.
    ///
    /// Like [`Self::open_readonly_lazy`], returns metadata/I/O/allocation errors
    /// directly. A failed metadata open does not truncate the native tail; its
    /// writer lock is released. No resident directory is built. On a file
    /// with anchors, the writer also frames from its newest usable anchor to
    /// the digest's end (about one anchor spacing) to learn the record count,
    /// so the anchors it writes carry open summaries.
    ///
    /// Checkpoint/segment-on-flush policies are refused because they serialize
    /// a directory this handle does not retain. AtOpen verification requires an
    /// explicit scan. Choose [`Self::open_scan`] to reconstruct writer state, or
    /// [`Self::open_lazy_or_scan`] to retain automatic fallback behavior.
    pub fn open_lazy<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Ok(Self::open_lazy_with_report(spec, path)?.0)
    }

    /// [`open_lazy`](Self::open_lazy), and the selected summary source.
    pub fn open_lazy_with_report<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
    ) -> Result<(Self, LazyOpenSource)> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_open(path.as_ref());
        spec.validate()?;
        ensure_native_open_limits(spec)?;
        ensure_lazy_verification_policy(spec)?;
        ensure_lazy_writer_policy(spec)?;
        let source = if spec.index_policy.header_tails {
            LazyOpenSource::HeaderTails
        } else {
            LazyOpenSource::Digest
        };
        let path = path.as_ref();
        let lock = WriterLock::acquire(path)?;
        let (file, lock) = with_writer_lock_value(lock, |lock| {
            Self::open_writer_from_digest(spec, path, lock, source)
                .map_err(|error| lazy_metadata_error(error, source))
        })?;
        let mut file = file;
        file._lock = Some(lock);
        Ok((file, source))
    }

    /// Opens a writer from metadata, falling back to a scanning open on failure.
    /// This explicitly preserves the former `open_lazy` behavior, including
    /// normal scanning-writer recovery of the uncommitted tail.
    pub fn open_lazy_or_scan<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        Ok(Self::open_lazy_or_scan_with_report(spec, path)?.0)
    }

    /// Like [`Self::open_lazy_or_scan`], reporting the route taken.
    pub fn open_lazy_or_scan_with_report<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
    ) -> Result<(Self, LazyOpenSource)> {
        let spec = spec
            .resolve_entrypoint()
            .resolve_log_storage_for_open(path.as_ref());
        spec.validate()?;
        ensure_native_open_limits(spec)?;
        if spec.index_policy.checkpoint_on_flush {
            return Err(Error::LazyWriterIndexPolicy {
                policy: "checkpoint_on_flush",
            });
        }
        if spec.index_policy.segment_on_flush {
            return Err(Error::LazyWriterIndexPolicy {
                policy: "segment_on_flush",
            });
        }
        let path = path.as_ref().to_path_buf();
        let lock = WriterLock::acquire(&path)?;
        // The claim is taken before either route runs and released by
        // `with_writer_lock_value` on every failure, the same as the scanning
        // open — a lazy attempt that falls back must not hold two claims, and a
        // refused one must not leave a stale claim behind.
        let ((mut file, source), lock) = with_writer_lock_value(lock, |lock| {
            if spec.index_policy.header_tails
                && let Ok(file) =
                    Self::open_writer_from_digest(spec, &path, lock, LazyOpenSource::HeaderTails)
            {
                return Ok((file, LazyOpenSource::HeaderTails));
            }
            match Self::open_writer_from_digest(spec, &path, lock, LazyOpenSource::Digest) {
                Ok(file) => Ok((file, LazyOpenSource::Digest)),
                // Only a spec-level refusal propagates, exactly as it does for
                // the read-only route: those describe the caller's
                // configuration and the scan would answer the same.
                Err(error @ Error::MissingResourceLimit { .. })
                | Err(error @ Error::TrustedUnboundedRequiresExplicitApi { .. }) => Err(error),
                Err(_) => {
                    let mut scratch = BufferedScan::new(spec);
                    let file = Self::open_locked_with_scratch(
                        spec,
                        path.try_clone()?,
                        lock,
                        &mut scratch,
                    )?;
                    Ok((file, LazyOpenSource::FullScan))
                }
            }
        })?;
        // Installed here rather than inside the body, the same as
        // `with_writer_lock` does it: the body runs twice on the fallback path
        // and must not claim the lock either time.
        file._lock = Some(lock);
        Ok((file, source))
    }

    /// The digest route for a writer: no scan, no directory, and the writer
    /// lock already bound by the caller.
    fn open_writer_from_digest(
        mut spec: FormatSpec,
        path: &Path,
        lock: &mut WriterLock,
        source: LazyOpenSource,
    ) -> Result<Self> {
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(OpenOptions::new().read(true).write(true), path)?,
            None,
        );
        lock.bind_native(file.raw(), path)?;
        let (header_len, header_extensions) = read_primary_header(&mut spec, &mut file)?;
        // Logical: measured once the header has installed the anchor layout.
        let captured_len = check_open_file_len(spec, &file)?;
        let append_start = header_len;
        // No `truncate_uncommitted_tail_if_needed`, and both routes earn that
        // the same way — by requiring the thing they read to account for the
        // file all the way to its last byte.
        //
        // The digest does it by position: `frame_open_digest` refuses a digest
        // whose extent does not end exactly at the file's length, so a digest
        // that was found is the last record and was written at a commit point.
        //
        // The header table cannot do it by position — it is at a fixed offset
        // and is always "last" — so it does it by walking:
        // `corroborate_header_tails` frames the commit marker the slot names
        // and steps forward through at most a segment and a digest, and refuses
        // unless that lands exactly on the file's length. A file with records
        // past its last marker overshoots and this route fails into the scan,
        // which is the open that does truncate.
        //
        // Either way a file that reaches the line below has no uncommitted tail
        // to cut. `a_file_with_an_uncommitted_tail_is_truncated_by_the_scan`
        // is what holds that for the header route.
        let digest = read_lazy_block_tails(
            spec,
            &mut file,
            append_start,
            captured_len,
            header_len,
            &header_extensions,
            source,
        )?;
        // A writer continues past whole records only. What the newest
        // marker does not name proven is read back here as on the scan
        // route, and a record that does not verify sends the open there,
        // which cuts it.
        if spec.commit_policy.is_transaction_marker()
            && !spec.commit_policy.single_barrier()
            && !spec.commit_policy.linked()
            && let Some(marker) = digest.block_tails.tail(COMMIT_BLOCK_ID)
            && scan::unproven_records_end(spec, &mut file, append_start, captured_len, marker)?
                .is_some()
        {
            return Err(Error::InvalidIndexSegment);
        }
        // The digest names every block's tail but not how many records the
        // file holds, which every anchor this writer writes records in its
        // summary. One bounded walk from the newest usable anchor supplies
        // it; without one, the count stays unknown and so do the summaries.
        let anchored_count =
            anchored_record_count(spec, &mut file, append_start, digest.physical_end)?;
        let snapshot = SnapshotFile::from_file_with_len(file.try_clone()?, digest.physical_end)?;
        let index = match anchored_count {
            Some(records) => {
                ResidentIndex::none_retained_opened(snapshot.clone(), spec, records, false, None)
            }
            None => ResidentIndex::none_retained(snapshot.clone(), spec),
        };
        let opened = Self {
            spec,
            path: path.to_path_buf(),
            file: RecordFile::new(
                file.with_device_flush(spec.device_flush)
                    .with_len_limit(spec.read_limits.file_len_limit()),
            ),
            index,
            snapshot,
            mode: OpenMode::ReadWrite,
            follow_scan: None,
            batch_buffer: None,
            header_extensions,
            sequence_state: match digest.sequence_high_water {
                None => SequenceState::Available(0),
                Some(u64::MAX) => SequenceState::Exhausted,
                Some(sequence) => SequenceState::Available(sequence + 1),
            },
            // Both are refused above rather than approximated: see
            // `open_lazy`'s doc. Empty is what "never used" looks like.
            segment_cursor: SegmentCursor::new_empty(),
            block_tails: digest.block_tails.for_writer(spec)?,
            tiles: std::cell::OnceCell::new(),
            keyed: std::cell::OnceCell::new(),
            record_cache: std::cell::RefCell::new(ChunkCache::for_spec(spec)?),
            keyed_scratch: std::cell::RefCell::new(keyed_access::scratch_for_spec(spec)?),
            chain: std::cell::RefCell::new(chain_io::ChainIo::for_spec(spec)?),
            uncommitted_since_commit: false,
            auto_commits: 0,
            commit_scope: CommitScope::FRESH,
            record_buffer: writer_record_buffer(spec)?,
            immediate_state: Default::default(),
            // The file ends with a digest describing everything before it, so
            // there is nothing to describe until something is appended. Both
            // terms of `needs_open_digest` are false here, which is right.
            appended_since_digest: false,
            last_resident_block_id: None,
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
        // The same bracket every writer open takes (issue #193): read the
        // previous writer's verdict, then mark the file held by this one.
        // Without it this writer appends with `DIRTY` clear, and a crash
        // after its `sync` reads as a clean release to the next open, which
        // then truncates a tail `MarkTail` was meant to keep. There is no
        // tail to mark here — the route only accepts a file that ends at a
        // commit point, see above — so only the verdict is taken.
        writer.mark_writer_open()?;
        writer.open_tiles_now()?;
        // Read-only opens return at once; a writer takes over the end.
        writer.open_published_end()?;
            Ok(())
        })?;
        Ok(opened)
    }

    fn open_readonly_from_digest(
        mut spec: FormatSpec,
        path: &Path,
        source: LazyOpenSource,
    ) -> Result<Self> {
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(OpenOptions::new().read(true), path)?,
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
        let captured_len = check_open_file_len(spec, &file)?;
        let append_start = header_len;
        let digest = read_lazy_block_tails(
            spec,
            &mut file,
            append_start,
            captured_len,
            header_len,
            &header_extensions,
            source,
        )?;
        let snapshot = SnapshotFile::from_file_with_len(file.try_clone()?, digest.physical_end)?;
        let mut opened = Self {
            spec,
            path: path.to_path_buf(),
            file: RecordFile::new(
                file.with_device_flush(spec.device_flush)
                    .with_len_limit(spec.read_limits.file_len_limit()),
            ),
            index: ResidentIndex::none_retained(snapshot.clone(), spec),
            snapshot,
            mode: OpenMode::ReadOnly,
            follow_scan: None,
            batch_buffer: None,
            header_extensions,
            sequence_state: match digest.sequence_high_water {
                None => SequenceState::Available(0),
                Some(u64::MAX) => SequenceState::Exhausted,
                Some(sequence) => SequenceState::Available(sequence + 1),
            },
            // Both are writer state — when the next checkpoint is due, which
            // records the next segment covers — and this handle is read-only.
            // Recovering them is what would have required the walk.
            segment_cursor: SegmentCursor::new_empty(),
            block_tails: digest.block_tails,
            tiles: std::cell::OnceCell::new(),
            keyed: std::cell::OnceCell::new(),
            record_cache: std::cell::RefCell::new(ChunkCache::for_spec(spec)?),
            keyed_scratch: std::cell::RefCell::new(keyed_access::scratch_for_spec(spec)?),
            chain: std::cell::RefCell::new(chain_io::ChainIo::for_spec(spec)?),
            uncommitted_since_commit: false,
            auto_commits: 0,
            commit_scope: CommitScope::FRESH,
            record_buffer: Vec::new(),
            immediate_state: Default::default(),
            appended_since_digest: false,
            // No record was framed, so there is nothing to seed this from — and
            // nothing to seed it for: it is append-path state and this handle is
            // read-only.
            last_resident_block_id: None,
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
