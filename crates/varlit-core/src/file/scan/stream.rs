// The stream scanner: framing a log of records without a directory.

// Included by `scan.rs`, whose module it shares.

#[derive(Debug)]
pub(crate) struct NativeStreamScanner {
    pub(super) spec: FormatSpec,
    verify_checksums: bool,
    pub(super) file: crate::snapshot::SnapshotReader,
    pub(super) snapshot: SnapshotFile,
    pub(super) offset: u64,
    pub(super) accounting: ScanAccounting,
    pub(super) records: u64,
    pub(super) previous_sequence: Option<u64>,
}

#[cfg(test)]
thread_local! {
    static STREAM_SCANNER_CONSTRUCTIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static STREAM_SCANNER_ENTRIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static STREAM_POINT_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_stream_io_counters() {
    STREAM_SCANNER_CONSTRUCTIONS.set(0);
    STREAM_SCANNER_ENTRIES.set(0);
    STREAM_POINT_READS.set(0);
}

#[cfg(test)]
pub(crate) fn stream_io_counters() -> (u64, u64, u64) {
    (
        STREAM_SCANNER_CONSTRUCTIONS.get(),
        STREAM_SCANNER_ENTRIES.get(),
        STREAM_POINT_READS.get(),
    )
}

impl NativeStreamScanner {
    pub(crate) fn from_snapshot(mut spec: FormatSpec, snapshot: SnapshotFile) -> Result<Self> {
        let mut file = snapshot.reader();
        let header_len = read_file_header_ruled(&mut spec, &mut file)?;
        let mut accounting = ScanAccounting::default();
        accounting.advance(&spec, header_len)?;
        #[cfg(test)]
        STREAM_SCANNER_CONSTRUCTIONS.set(STREAM_SCANNER_CONSTRUCTIONS.get() + 1);
        Ok(Self {
            spec,
            verify_checksums: spec.read_limits.read_validation.is_none_or(|p| p.data_crc),
            file,
            snapshot,
            offset: header_len,
            accounting,
            records: 0,
            previous_sequence: None,
        })
    }

    /// Keep the format contract intact while deferring payload verification to
    /// the typed read or index extraction that consumes each selected record.
    pub(crate) fn from_snapshot_framing_only(
        spec: FormatSpec,
        snapshot: SnapshotFile,
    ) -> Result<Self> {
        let mut scanner = Self::from_snapshot(spec, snapshot)?;
        scanner.verify_checksums = false;
        Ok(scanner)
    }

    /// A frame-only scanner positioned at `offset`, which the caller vouches
    /// is a record boundary at or after the file header. Only the bytes it
    /// walks from there are charged to the scan budget.
    pub(crate) fn from_offset_framing_only(
        spec: FormatSpec,
        snapshot: SnapshotFile,
        offset: u64,
    ) -> Result<Self> {
        let mut scanner = Self::from_snapshot_framing_only(spec, snapshot)?;
        if offset < scanner.offset || offset > scanner.snapshot.len() {
            return Err(Error::InvalidFollowCursor(
                "stream scan offset is outside the append log",
            ));
        }
        scanner.offset = offset;
        Ok(scanner)
    }

    /// [`Self::from_offset_framing_only`] for a handle that read the file
    /// header when it opened and knows its length: the header is not read
    /// again, so a follow frames its new records without an allocator call.
    pub(crate) fn at_offset_framing_only(
        spec: FormatSpec,
        snapshot: SnapshotFile,
        header_len: u64,
        offset: u64,
    ) -> Result<Self> {
        if offset < header_len || offset > snapshot.len() {
            return Err(Error::InvalidFollowCursor(
                "stream scan offset is outside the append log",
            ));
        }
        let mut accounting = ScanAccounting::default();
        accounting.advance(&spec, header_len)?;
        #[cfg(test)]
        STREAM_SCANNER_CONSTRUCTIONS.set(STREAM_SCANNER_CONSTRUCTIONS.get() + 1);
        Ok(Self {
            spec,
            verify_checksums: false,
            file: snapshot.reader(),
            snapshot,
            offset,
            accounting,
            records: 0,
            previous_sequence: None,
        })
    }

    pub(crate) fn extend_snapshot(&mut self, snapshot: SnapshotFile) {
        debug_assert!(self.snapshot.same_file_object(&snapshot));
        debug_assert!(self.snapshot.len() <= snapshot.len());
        self.file.extend_snapshot(snapshot.clone());
        self.snapshot = snapshot;
    }

    pub(crate) fn next_entry(&mut self) -> Result<Option<RecordIndexEntry>> {
        self.next_entry_admitting(false)
    }

    /// [`Self::next_entry`] that frames every record, internal ones (commit
    /// markers, merge operations) included, for the linked commit check at a
    /// writer open (`linked_commit::committed_end`), which only frames.
    pub(crate) fn next_entry_framing_all(&mut self) -> Result<Option<RecordIndexEntry>> {
        self.next_entry_admitting(true)
    }

    fn next_entry_admitting(&mut self, all: bool) -> Result<Option<RecordIndexEntry>> {
        if self.offset == self.snapshot.len() {
            return Ok(None);
        }
        #[cfg(test)]
        STREAM_SCANNER_ENTRIES.set(STREAM_SCANNER_ENTRIES.get() + 1);
        let partial_boundary = self.spec.spec_needs_record_footer().then_some(self.offset);
        let entry = match read_record_entry_at(
            &self.spec,
            &mut self.file,
            self.snapshot.len(),
            self.offset,
            // Explicit scans verify payloads unless their caller owns the
            // checksum-verified read used for typed decode/index extraction.
            ScanChecks {
                partial_boundary,
                checksum_boundary: None,
                verify_checksums: self.verify_checksums,
                follows_writer: false,
            },
            &mut self.accounting,
        )? {
            RecordRead::Entry(entry) => entry,
            RecordRead::RecoverableTail(tail) => {
                // This cursor is bounded to an already selected snapshot.
                // An incomplete record inside that extent is corruption, not
                // an unconfirmed append beyond its end.
                return Err(Error::CorruptTail {
                    offset: tail.offset,
                });
            }
        };
        if !all
            && matches!(
                entry.block_id,
                OP_BLOCK_ID | INDEX_BLOCK_ID | COMMIT_BLOCK_ID | SEGMENT_BLOCK_ID
            )
        {
            return Err(Error::StreamingUnsupported);
        }
        if self
            .previous_sequence
            .is_some_and(|previous| entry.sequence <= previous)
        {
            return Err(Error::StreamingUnsupported);
        }
        self.records = self
            .records
            .checked_add(1)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "record count",
            })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::Records, self.records)?;
        self.previous_sequence = Some(entry.sequence);
        self.offset = entry.checked_physical_end()?;
        Ok(Some(entry))
    }

    pub(crate) const fn logical_eof(&self) -> u64 {
        self.offset
    }

    pub(crate) fn snapshot(&self) -> &SnapshotFile {
        &self.snapshot
    }

    pub(crate) const fn verifies_checksums(&self) -> bool {
        self.verify_checksums
    }
}

#[cfg(test)]
pub(crate) fn read_stream_entry_at(
    spec: FormatSpec,
    snapshot: &SnapshotFile,
    offset: u64,
    physical_len: u64,
) -> Result<RecordIndexEntry> {
    let validated = snapshot.validate(
        crate::scalable_extent::UntrustedRecordPointer::new(offset, physical_len),
        spec.spec_needs_record_footer(),
    )?;
    let span = validated.span();
    #[cfg(test)]
    STREAM_POINT_READS.set(STREAM_POINT_READS.get() + 1);
    let mut file = snapshot.reader();
    let entry = read_stream_entry_at_file(spec, &mut file, snapshot, offset)?;
    if entry.record_offset != span.record_offset().get()
        || entry.payload_offset != span.payload_offset().get()
        || entry.payload_len != span.payload_len().get()
        || entry.checked_physical_end()? != span.end().get()
    {
        return Err(Error::InvalidIndexCheckpoint);
    }
    Ok(entry)
}

#[cfg(test)]
pub(crate) fn read_stream_entry_at_file(
    spec: FormatSpec,
    file: &mut (impl Read + Seek),
    snapshot: &SnapshotFile,
    offset: u64,
) -> Result<RecordIndexEntry> {
    let mut accounting = ScanAccounting::default();
    let partial_boundary = spec.spec_needs_record_footer().then_some(offset);
    match read_record_entry_at(
        &spec,
        file,
        snapshot.len(),
        offset,
        // A single record read by offset: the caller named this record, so the
        // check belongs here and costs one payload, not a file.
        ScanChecks {
            partial_boundary,
            checksum_boundary: None,
            verify_checksums: true,
            follows_writer: false,
        },
        &mut accounting,
    )? {
        RecordRead::Entry(entry) => Ok(entry),
        RecordRead::RecoverableTail(_) => Err(Error::CorruptTail { offset }),
    }
}
