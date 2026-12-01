// Streaming typed blocks, and the writer's staging buffers.

// Included by `stream.rs`, whose module it shares.

/// A typed cursor owned by its creating thread (`!Send + !Sync`).
#[derive(Debug)]
pub struct StreamingBlocks<T> {
    scanner: NativeStreamScanner,
    /// The reader's format contract, also preserved by the frame-only scanner.
    /// Typed decode verifies each consumed record's checksum against this spec.
    spec: FormatSpec,
    finished: bool,
    failed: bool,
    /// Reused across steps, so a walk of `N` records allocates one payload
    /// rather than `N`. This is the scalable family's per-record read, so it is
    /// the one place on it where that difference is unbounded.
    payload: Vec<u8>,
    /// The checked chunk a long record's fields are read through.
    record_cache: std::cell::RefCell<crate::file::ChunkCache>,
    _marker: PhantomData<(T, std::rc::Rc<()>)>,
}

impl<T> StreamingBlocks<T> {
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

impl<T: VarlitBlock> StreamingBlocks<T> {
    /// Decodes the next record of `T` into `out`, reusing what it owns.
    ///
    /// Returns `false` at the end of the snapshot, leaving `out` untouched. A
    /// returned error ends the walk (the cursor is then unusable for
    /// following); `out` is valid but unspecified.
    pub fn next_into(&mut self, out: &mut T) -> Result<bool> {
        let mut budget = MaterializationBudget::new(self.spec);
        let Some(entry) = self.advance()? else {
            return Ok(false);
        };
        // The single payload read: checked as it is decoded, large fields
        // straight into `out`.
        let decoded = crate::file::decode_record_into(
            self.spec,
            self.scanner.snapshot(),
            &entry,
            &mut self.payload,
            &mut budget,
            &self.record_cache,
            out,
        );
        self.settle(decoded).map(|()| true)
    }

    /// The next record as a fresh value; crate tests only.
    #[cfg(test)]
    pub(crate) fn next_value(&mut self) -> Option<Result<T>> {
        let mut budget = MaterializationBudget::new(self.spec);
        match self.advance() {
            Ok(None) => None,
            Err(error) => Some(Err(error)),
            Ok(Some(entry)) => {
                let decoded = entry
                    .logical_payload_len_snapshot(self.spec, self.scanner.snapshot())
                    .and_then(|logical_len| budget.consume(logical_len))
                    .and_then(|()| {
                        entry.read_logical_payload_snapshot_into(
                            self.spec,
                            self.scanner.snapshot(),
                            &mut self.payload,
                        )
                    })
                    .and_then(|()| {
                        budget.decode(&self.payload, T::ENDIAN.unwrap_or(self.spec.endian))
                    });
                Some(self.settle(decoded))
            }
        }
    }

    /// A decode error ends the walk like any other error.
    fn settle<R>(&mut self, result: Result<R>) -> Result<R> {
        if result.is_err() {
            self.finished = true;
            self.failed = true;
        }
        result
    }

    /// Finds the next record of `T`, charges its logical length to `budget`
    /// and reads it once (checksummed) into `self.payload`. `false` at the end.
    /// The next record of `T`, framed but not yet read.
    fn advance(&mut self) -> Result<Option<crate::RecordIndexEntry>> {
        if self.finished {
            return Ok(None);
        }
        // The scanner must not checksum payloads: the typed decode owns the
        // single, checksum-verified payload read.
        debug_assert!(
            !self.scanner.verifies_checksums(),
            "streaming typed scan requires a frame-only scanner",
        );
        loop {
            let entry = match self.scanner.next_entry() {
                Ok(Some(entry)) => entry,
                Ok(None) => {
                    self.finished = true;
                    return Ok(None);
                }
                Err(error) => {
                    self.finished = true;
                    self.failed = true;
                    return Err(error);
                }
            };
            if entry.block_id != T::ID {
                continue;
            }
            if entry.block_version != T::VERSION {
                self.finished = true;
                self.failed = true;
                return Err(Error::BlockVersionMismatch {
                    block_id: T::ID,
                    expected: T::VERSION,
                    actual: entry.block_version,
                });
            }
            return Ok(Some(entry));
        }
    }
}

/// Crate tests walk a cursor as an iterator of fresh values.
#[cfg(test)]
impl<T: VarlitBlock> Iterator for StreamingBlocks<T> {
    type Item = Result<T>;
    fn next(&mut self) -> Option<Result<T>> {
        self.next_value()
    }
}

/// The most encoded bytes one staged chunk carries: the default
/// [`BatchOptions::max_bytes`]. A larger bound splits the batch instead.
pub(crate) const STAGING_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// The most records one staged chunk carries: the default
/// [`BatchOptions::max_records`].
pub(crate) const STAGING_RECORDS: usize = 16_384;
/// What a writer's staging buffer holds: a full chunk, plus headroom for the
/// record that closes it, which is encoded before the chunk is cut. A record
/// longer than the headroom still encodes, by growing the buffer; that is the
/// one growth left, bounded by the declared record limits.
pub(crate) const STAGING_CAPACITY: usize = STAGING_CHUNK_BYTES + 1024 * 1024;

/// The writer's byte staging buffer, allocated once at create or open.
fn staging_bytes() -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(STAGING_CAPACITY)
        .map_err(|_| Error::AllocationFailed {
            resource: "stream staging buffer",
            requested: STAGING_CAPACITY as u64,
        })?;
    Ok(buffer)
}

/// The writer's staged-record descriptors, allocated once at create or open.
fn staging_records() -> Result<Vec<(u32, AppendInfo)>> {
    let mut records = Vec::new();
    records
        .try_reserve_exact(STAGING_RECORDS)
        .map_err(|_| Error::AllocationFailed {
            resource: "stream staged records",
            requested: (STAGING_RECORDS * std::mem::size_of::<(u32, AppendInfo)>()) as u64,
        })?;
    Ok(records)
}
