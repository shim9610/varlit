// The stream reader and its event iterator.

// Included by `stream.rs`, whose module it shares.

/// A reader owned by one reading thread. It is `Send`, but deliberately not
/// `Sync`: open a separate reader per thread instead of sharing this handle.
/// Reads use `&self`; following only mutates this handle's snapshot and cursor.
pub struct VarlitStreamReader {
    spec: FormatSpec,
    snapshot: SnapshotFile,
    /// Where this file's durable boundary is read again on follow.
    root: RootSource,
    /// The verified sync-marker prefix this handle has adopted.
    tail: crate::sync_marker::MarkedTail,
    // Cell is Send + !Sync. This zero-sized marker adds no runtime locking.
    _thread_owned: PhantomData<std::cell::Cell<()>>,
}

/// A generation `prepare_follow` read and checked, ready to install.
struct FollowedGeneration {
    snapshot: SnapshotFile,
    tail: crate::sync_marker::MarkedTail,
    added: u64,
}

impl VarlitStreamReader {
    /// Opens the confirmed prefix: the durable end the writer published, and
    /// every sync after it whose marker verifies. Nothing past the last
    /// verified marker is visible.
    #[deprecated(since = "0.14.0", note = "read with the native handles (`VarlitReader::follow`, `snapshot_status`, `verify_all_with_progress`); convert stream files with `VarlitFile::convert_from_stream`")]
    pub fn open(spec: FormatSpec, path: impl AsRef<Path>, options: StreamOptions) -> Result<Self> {
        refuse_matrix_stream(spec)?;
        let mut spec = stream_spec(spec, options, false)?;
        let path = std::fs::canonicalize(path.as_ref())?;
        let mut file = PrimaryFile::new(
            crate::primary_file::open_data_file(OpenOptions::new().read(true), &path)?,
            None,
        );
        let (header_len, extensions) = read_primary_header(&mut spec, &mut file)?;
        let root = RootSource {
            header_len,
            slots_at: crate::file::published_end_slots_at(header_len, &extensions)?,
        };
        let header = SnapshotFile::from_file_with_len(file, header_len)?;
        let (published, captured_len) = root.read(&header, || Ok(header.physical()?.len()))?;
        spec.read_limits.check_file_len(captured_len)?;
        let physical = header.with_len(captured_len)?;
        let start = match published {
            StreamRoot::Published(end) => end,
            StreamRoot::Scan { takeover } => {
                scan_root(spec, &physical, header_len, takeover, &mut NoPosition)?
            }
        };
        let mut tail = crate::sync_marker::MarkedTail::new(header_len, start);
        tail.advance(spec, &physical)?;
        Ok(Self {
            spec,
            snapshot: physical.with_len(tail.committed())?,
            root,
            tail,
            _thread_owned: PhantomData,
        })
    }

    /// Adopt the latest confirmed prefix on this file object. Dirty
    /// working data remains invisible. Returns the additional native record
    /// count; only the newly confirmed records are framed.
    pub fn follow(&mut self) -> Result<u64> {
        self.follow_records()
    }

    /// Follows through the verified driver: everything fallible happens in
    /// `prepare_follow`, which only reads the handle, so a failed follow
    /// leaves the reader exactly as it was.
    fn follow_records(&mut self) -> Result<u64> {
        crate::publication_protocol::follow(self, Self::prepare_follow, |reader, followed| {
            match followed {
                Some(followed) => reader.adopt_follow(followed),
                None => 0,
            }
        })
    }

    fn prepare_follow(&self) -> Result<Option<FollowedGeneration>> {
        let (published, len) = self
            .root
            .read(&self.snapshot, || Ok(self.snapshot.physical()?.len()))?;
        // As an open of the file as it is now: a length past the limit is
        // not adopted, and the reader stays where it was.
        self.spec.read_limits.check_file_len(len)?;
        let physical = self.snapshot.with_len(len)?;
        let mut tail = self.tail;
        // A newer published end lets the walk start there; otherwise the
        // walk continues from the last verified marker.
        if let StreamRoot::Published(end) = published
            && end > tail.committed()
        {
            tail = crate::sync_marker::MarkedTail::new(self.root.header_len, end);
        }
        tail.advance(self.spec, &physical)?;
        let from = self.snapshot.len();
        let to = tail.committed();
        if to <= from {
            return Ok(None);
        }
        let mut added = CountPosition(0);
        frame_until(
            self.spec,
            &physical,
            self.root.header_len,
            from,
            to,
            &mut added,
        )?;
        Ok(Some(FollowedGeneration {
            snapshot: physical.with_len(to)?,
            tail,
            added: added.0,
        }))
    }

    /// Installs a prepared generation; infallible by construction.
    fn adopt_follow(&mut self, followed: FollowedGeneration) -> u64 {
        self.snapshot = followed.snapshot;
        self.tail = followed.tail;
        followed.added
    }

    /// Refresh and extend this handle's event cursor without rescanning its prefix.
    pub fn follow_events(&mut self, events: &mut StreamEvents) -> Result<u64> {
        events.validate_follow(&self.snapshot)?;
        let added = self.follow()?;
        events.extend_snapshot(self.snapshot.clone());
        Ok(added)
    }

    /// Refresh and resume a typed cursor at its existing position. EOF is
    /// resumable; a cursor that returned an error cannot be resumed.
    pub fn follow_blocks<T: VarlitBlock>(
        &mut self,
        blocks: &mut StreamingBlocks<T>,
    ) -> Result<u64> {
        blocks.validate_follow(&self.snapshot)?;
        let added = self.follow()?;
        blocks.extend_snapshot(self.snapshot.clone());
        Ok(added)
    }

    /// How far this handle trails the file's confirmed prefix: what
    /// [`Self::follow`] would adopt now. Reads the published end and frames
    /// only the records past this handle's end.
    pub fn snapshot_status(&self) -> Result<crate::SnapshotStatus> {
        let behind = self.prepare_follow()?;
        Ok(crate::SnapshotStatus {
            committed_len: self.snapshot.len(),
            records_behind: behind.as_ref().map_or(0, |followed| followed.added),
            bytes_behind: behind.map_or(0, |followed| {
                followed.snapshot.len().saturating_sub(self.snapshot.len())
            }),
        })
    }

    /// The spec this handle was opened with, after the stream's resource
    /// limits were applied.
    pub fn spec(&self) -> FormatSpec {
        self.spec
    }

    /// The EOF of this handle's confirmed generation.
    pub fn committed_len(&self) -> u64 {
        self.snapshot.len()
    }

    /// Verifies every record of the snapshot this reader holds and returns the number of
    /// records; see [`Self::verify_all_with_progress`].
    pub fn verify_all(&self) -> Result<u64> {
        self.verify_all_with_progress(silent_scan_options(), |_| {})
    }

    /// Verifies every record of the snapshot with strict read validation, reporting progress to
    /// `observer`, and returns the number of records.
    ///
    /// Fails with the first record error, with [`Error::CorruptTail`] when the records end
    /// before the snapshot does, and when the scan is cancelled through `scan`.
    pub fn verify_all_with_progress<F>(&self, scan: ScanOptions<'_>, mut observer: F) -> Result<u64>
    where
        F: FnMut(ScanProgress),
    {
        let mut header_file = self.snapshot.reader();
        let header_eof = read_file_header(self.spec, &mut header_file)?;
        let mut progress = ScanProgressDriver::new(scan, header_eof, self.snapshot.len());
        progress.start(&mut observer).map_err(scan_cancelled)?;
        let mut scanner = NativeStreamScanner::from_snapshot(
            self.spec.with_strict_read_validation(),
            self.snapshot.clone(),
        )?;
        let mut records = 0u64;
        while scanner.next_entry()?.is_some() {
            records = records
                .checked_add(1)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "verified record count",
                })?;
            progress
                .record_completed(scanner.logical_eof(), &mut observer)
                .map_err(scan_cancelled)?;
        }
        if scanner.logical_eof() != self.snapshot.len() {
            return Err(Error::CorruptTail {
                offset: scanner.logical_eof(),
            });
        }
        progress.complete(&mut observer).map_err(scan_cancelled)?;
        Ok(records)
    }

    /// Returns a cursor over the records of the snapshot, from the first.
    pub fn events(&self) -> Result<StreamEvents> {
        Ok(StreamEvents {
            scanner: NativeStreamScanner::from_snapshot(self.spec, self.snapshot.clone())?,
            finished: false,
            failed: false,
            _thread_owned: PhantomData,
        })
    }

    /// Returns a cursor that decodes the records of block `T` and skips the others.
    ///
    /// Fails when `T` is not a block of the format, and with [`Error::StreamingUnsupported`]
    /// for a matrix block.
    pub fn blocks<T: VarlitBlock>(&self) -> Result<StreamingBlocks<T>> {
        ensure_registered_block::<T>(self.spec)?;
        if T::KIND == BlockKind::Matrix {
            return Err(Error::StreamingUnsupported);
        }
        // Under CRC policies the sequential scanner would stream every
        // record's payload through the checksum, and the typed decode below
        // would then read the payload a second time. Scan frames without that
        // pre-pass: `read_logical_payload_snapshot` verifies the full record
        // checksum over the one payload read whose buffer feeds the typed
        // decode, and skipped foreign-block payloads are not read at all.
        // `verify_all` remains the whole-file integrity scan.
        Ok(StreamingBlocks {
            payload: Vec::new(),
            record_cache: std::cell::RefCell::new(crate::file::ChunkCache::for_spec(self.spec)?),
            scanner: NativeStreamScanner::from_snapshot_framing_only(
                self.spec,
                self.snapshot.clone(),
            )?,
            spec: self.spec,
            finished: false,
            failed: false,
            _marker: PhantomData,
        })
    }

    /// Returns the counts of what this handle keeps in memory.
    pub fn resident_state(&self) -> StreamResidentState {
        resident_state(self.spec)
    }

    /// The confirmed prefix this reader holds, for crate-internal walks.
    pub(crate) fn confirmed_snapshot(&self) -> &SnapshotFile {
        &self.snapshot
    }
}

/// A cursor owned by its creating thread (`!Send + !Sync`).
#[derive(Debug)]
pub struct StreamEvents {
    scanner: NativeStreamScanner,
    finished: bool,
    failed: bool,
    _thread_owned: PhantomData<std::rc::Rc<()>>,
}

impl StreamEvents {
    pub(crate) fn validate_follow(&self, snapshot: &SnapshotFile) -> Result<()> {
        if self.failed {
            return Err(Error::InvalidFollowCursor(
                "cursor has already returned an error",
            ));
        }
        if !self.scanner.snapshot().same_file_object(snapshot)
            || self.scanner.snapshot().len() > snapshot.len()
        {
            return Err(Error::InvalidFollowCursor(
                "cursor does not belong to this reader",
            ));
        }
        Ok(())
    }

    pub(crate) fn extend_snapshot(&mut self, snapshot: SnapshotFile) {
        self.scanner.extend_snapshot(snapshot);
        self.finished = false;
    }
}

impl Iterator for StreamEvents {
    type Item = Result<BlockEvent>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        match self.scanner.next_entry() {
            Ok(Some(entry)) => Some(Ok(BlockEvent::from(&entry))),
            Ok(None) => {
                self.finished = true;
                None
            }
            Err(error) => {
                self.finished = true;
                self.failed = true;
                Some(Err(error))
            }
        }
    }
}
