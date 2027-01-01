// Resolving typed references (`docs/design/typed-references.md`).
// Included into `file.rs` with `include!`, so it shares that module's scope.

impl VarlitFile {
    /// Reads the record `reference` names into `out`.
    ///
    /// The record at the reference's offset must be one of `T`'s, written
    /// with the reference's sequence, and inside this handle's snapshot:
    ///
    /// - another block's record there gives [`Error::ReferenceTypeMismatch`];
    /// - no record there, one past the snapshot's end, one with another
    ///   sequence, or a null reference gives [`Error::DanglingReference`].
    ///
    /// `scratch` and `out` are used as [`Self::read_block_at`] uses them.
    pub fn read_record_ref<T: VarlitBlock>(
        &self,
        reference: &crate::RecordRef<T>,
        scratch: &mut Vec<u8>,
        out: &mut T,
    ) -> Result<()> {
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        let entry = self.referenced_entry(reference)?;
        let mut budget = MaterializationBudget::new(self.spec);
        decode_record_into(
            self.spec,
            &self.snapshot,
            &entry,
            scratch,
            &mut budget,
            &self.record_cache,
            out,
        )
    }

    /// The page of the records `range` names that starts at `from`, or at
    /// the range's first record when `from` is `None`.
    ///
    /// Both ends are checked as [`Self::read_record_ref`] checks a record,
    /// on every call. The page holds the records of `T` from there on, in
    /// log order, up to the range's last record; its `next` is `None` once
    /// that record is in a page. A `from` that is not a cursor this range's
    /// pages handed out is refused with [`Error::InvalidFollowCursor`].
    ///
    /// `payload` and `out` are used as [`Self::blocks_from`] uses them.
    pub fn read_record_range<T: VarlitBlock>(
        &self,
        range: &crate::RecordRange<T>,
        from: Option<PageCursor>,
        payload: &mut Vec<u8>,
        out: &mut [T],
    ) -> Result<Page> {
        use crate::matrix_tiles::log_region::{region_of, region_offset};
        crate::collections::ensure_registered_block::<T>(self.spec)?;
        crate::collections::ensure_resident_block::<T>(self.spec)?;
        if out.is_empty() {
            return Err(Error::BufferTooSmall {
                resource: "page",
                required: 1,
                provided: 0,
            });
        }
        let (first, last) = (range.first(), range.last());
        crate::references::check_range(&first, &last)?;
        let first_entry = self.referenced_entry(&first)?;
        let last_entry = self.referenced_entry(&last)?;
        let region = region_of(first.offset());
        let start = match from {
            None => first_entry.record_offset,
            Some(cursor) => {
                let position = match region {
                    0 => cursor.offset,
                    own => cursor
                        .own
                        .get(usize::from(own) - 1)
                        .map_or(u64::MAX, |position| region_offset(own, *position)),
                };
                if position < first_entry.record_offset || position > last_entry.record_offset {
                    return Err(Error::InvalidFollowCursor(
                        "page cursor is outside this record range",
                    ));
                }
                position
            }
        };
        let mut unused = Vec::new();
        let window = lend_window(&self.record_cache)?;
        let mut walk = RecordMap::new_range(self, &mut unused, region, start, window)?;
        let mut filled = 0;
        let mut complete = false;
        let mut stored = Ok(());
        while filled < out.len() {
            let entry = match walk.frame() {
                Ok(Some(entry)) => entry,
                // The last record was framed above, so the walk reaches it
                // before the end of what this handle shows.
                Ok(None) => {
                    stored = Err(Error::DanglingReference { block_id: T::ID });
                    break;
                }
                Err(error) => {
                    stored = Err(error);
                    break;
                }
            };
            if entry.record_offset > last_entry.record_offset {
                stored = Err(Error::DanglingReference { block_id: T::ID });
                break;
            }
            if entry.block_id == T::ID {
                if entry.block_version != T::VERSION {
                    stored = Err(Error::BlockVersionMismatch {
                        block_id: T::ID,
                        expected: T::VERSION,
                        actual: entry.block_version,
                    });
                    break;
                }
                if let Err(error) = self.decode_page_entry(
                    &entry,
                    walk.buffered_record(&entry),
                    payload,
                    &mut out[filled],
                ) {
                    stored = Err(error);
                    break;
                }
                filled += 1;
            }
            if entry.record_offset == last_entry.record_offset {
                complete = true;
                break;
            }
        }
        let next = if complete { None } else { walk.page_cursor() };
        let resume = walk.resume_cursor();
        return_window(&self.record_cache, walk.into_window());
        stored?;
        Ok(Page {
            filled,
            next,
            resume,
        })
    }

    /// Reads the record keyed storage holds for `reference`'s key into
    /// `out`, as [`Self::get_keyed`] does; an absent key gives
    /// [`Error::DanglingReference`].
    pub fn read_key_ref<T: VarlitKeyedBlock>(
        &self,
        reference: &crate::KeyRef<T>,
        out: &mut T,
    ) -> Result<()> {
        if self.get_keyed::<T>(reference.key(), out)? {
            Ok(())
        } else {
            Err(Error::DanglingReference { block_id: T::ID })
        }
    }

    /// The page of the cells `reference` names that starts at `from`, or
    /// at the region's first cell when `from` is `None`: what
    /// [`Self::read_matrix_region_into`] and [`Self::read_matrix_region_from`]
    /// read, with their checks.
    pub fn read_matrix_ref<T: VarlitMatrixBlock>(
        &self,
        reference: &crate::MatrixRef<T>,
        from: Option<MatrixCursor>,
        out: &mut [T],
    ) -> Result<MatrixPage> {
        match from {
            None => self.read_matrix_region_into::<T>(reference.region(), out),
            Some(cursor) => {
                if cursor.region() != reference.region() {
                    return Err(Error::InvalidFollowCursor(
                        "matrix cursor is outside this matrix reference",
                    ));
                }
                self.read_matrix_region_from::<T>(cursor, out)
            }
        }
    }

    /// Frames the record `reference` names and checks that it is the one
    /// the reference was made for.
    fn referenced_entry<T: VarlitBlock>(
        &self,
        reference: &crate::RecordRef<T>,
    ) -> Result<RecordIndexEntry> {
        let dangling = Error::DanglingReference { block_id: T::ID };
        if reference.is_null() {
            return Err(dangling);
        }
        let entry =
            match read_record_entry_positional(self.spec, &self.snapshot, reference.offset()) {
                Ok(entry) => entry,
                // A read that failed, or memory that ran out, says nothing about
                // the reference; anything else means no record of this file's
                // snapshot starts there.
                Err(error @ (Error::Io(_) | Error::AllocationFailed { .. })) => return Err(error),
                Err(_) => return Err(dangling),
            };
        if entry.block_id != T::ID {
            return Err(Error::ReferenceTypeMismatch {
                expected: T::ID,
                found: entry.block_id,
            });
        }
        if entry.block_version != T::VERSION {
            return Err(Error::BlockVersionMismatch {
                block_id: T::ID,
                expected: T::VERSION,
                actual: entry.block_version,
            });
        }
        if entry.sequence != reference.sequence() {
            return Err(dangling);
        }
        Ok(entry)
    }
}
