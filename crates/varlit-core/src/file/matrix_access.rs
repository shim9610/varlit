// Matrix cell and aux access on a native file. Included into `file.rs` with `include!`, so it shares
// that module's scope.

impl VarlitFile {
    /// Runs a matrix mutation: refused on a read-only or poisoned handle, and
    /// an I/O failure poisons the writer.
    fn matrix_mutation<R>(
        &mut self,
        op: impl FnOnce(
            &mut crate::matrix_tiles::api::TiledMatrix,
            &mut matrix_tiles_io::FileTiles<'_>,
        ) -> Result<R>,
    ) -> Result<R> {
        self.check_write()?;
        let result = self.with_tiles(op);
        self.finish_matrix_mutation(result)
    }

    /// Encodes `value` and stores it as `key`'s cell, clearing the cell's commit bit: the cell is
    /// not readable until [`Self::commit_matrix_cell`] commits it. [`Self::put_matrix_cell`] does
    /// both.
    pub fn write_matrix_cell<T: VarlitMatrixBlock>(
        &mut self,
        key: MatrixKey,
        value: &T,
    ) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.check_write()?;
        // Encoded into the handle's record buffer and staged from it: no
        // buffer is made for the call.
        let mut encoded = std::mem::take(&mut self.record_buffer);
        let result = encode_matrix_slot(self.spec, value, &mut encoded).and_then(|()| {
            self.matrix_mutation(|tiles, store| tiles.write_cell(store, T::ID, key, &encoded))
        });
        self.record_buffer = encoded;
        result
    }

    /// Writes `key`'s cell and commits it in one step: the same result as
    /// [`Self::write_matrix_cell`] then [`Self::commit_matrix_cell`], with
    /// one tile lookup and no read-back. Updating a cell that is already
    /// committed stages only its slot. Durable at the next `sync`.
    pub fn put_matrix_cell<T: VarlitMatrixBlock>(
        &mut self,
        key: MatrixKey,
        value: &T,
    ) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.check_write()?;
        let mut encoded = std::mem::take(&mut self.record_buffer);
        let result = encode_matrix_slot(self.spec, value, &mut encoded).and_then(|()| {
            self.matrix_mutation(|tiles, store| tiles.put_cell(store, T::ID, key, &encoded))
        });
        self.record_buffer = encoded;
        result
    }

    /// Appends `value`'s `T::SLOT_STRIDE` encoded bytes to `encoded`.
    fn encode_matrix_slot_after<T: VarlitMatrixBlock>(
        &self,
        value: &T,
        encoded: &mut Vec<u8>,
    ) -> Result<()> {
        let before = encoded.len();
        let mut encoder = crate::codec::Encoder::new_limited_appending(
            T::ENDIAN.unwrap_or(self.spec.endian),
            T::SLOT_STRIDE.saturating_add(1),
            "matrix slot payload",
            std::mem::take(encoded),
        );
        let result = value.encode_varlit(&mut encoder);
        let (output, finished) = encoder.into_buffer_and_result();
        *encoded = output;
        let actual = (encoded.len() - before) as u64;
        match result.and(finished) {
            Ok(()) if actual == T::SLOT_STRIDE => Ok(()),
            Ok(()) => Err(Error::MatrixSizeMismatch {
                expected: T::SLOT_STRIDE,
                actual,
            }),
            Err(Error::LimitExceeded { actual, .. }) => Err(Error::MatrixSizeMismatch {
                expected: T::SLOT_STRIDE,
                actual,
            }),
            Err(error) => Err(error),
        }
    }

    /// Writes and commits a run of cells: `values` are consecutive cells in
    /// storage order from `start`, crossing rows. The same result as
    /// [`Self::put_matrix_cell`] on each cell, visible to readers at the
    /// next publication, at the cost [`Self::write_matrix_run_bytes`] has:
    /// a run is staged a tile row at a time and each tile's commit bitmap
    /// once, so loading many cells costs per tile, not per cell.
    ///
    /// The run's keys and every value's encoding are checked before any
    /// cell is staged, so a value that does not encode to the slot size or
    /// a run that leaves the matrix changes nothing. Values then pass
    /// through the handle's record buffer a bounded batch at a time;
    /// nothing is allocated for the run. A failure while staging (an I/O
    /// error) may leave the cells before it staged, as a sequence of
    /// [`Self::put_matrix_cell`] calls would.
    pub fn put_matrix_run<T: VarlitMatrixBlock>(
        &mut self,
        start: MatrixKey,
        values: &[T],
    ) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.check_write()?;
        if values.is_empty() {
            return Ok(());
        }
        let stride = crate::width::index(T::SLOT_STRIDE)?;
        let batch = crate::matrix_tiles::api::batch_cells(stride.max(1), values.len());
        let mut encoded = std::mem::take(&mut self.record_buffer);
        let result = (|| {
            self.matrix_mutation(|tiles, _| {
                tiles
                    .run_key(T::ID, start, values.len() as u64 - 1)
                    .map(drop)
            })?;
            for value in values {
                encode_matrix_slot(self.spec, value, &mut encoded)?;
            }
            let mut done = 0usize;
            for chunk in values.chunks(batch) {
                encoded.clear();
                for value in chunk {
                    self.encode_matrix_slot_after(value, &mut encoded)?;
                }
                self.matrix_mutation(|tiles, store| {
                    let at = tiles.run_key(T::ID, start, done as u64)?;
                    tiles.write_run(store, T::ID, at, &encoded)
                })?;
                done += chunk.len();
            }
            Ok(())
        })();
        self.record_buffer = encoded;
        result
    }

    /// Writes and commits the cells `keys`: the same result as
    /// [`Self::put_matrix_cell`] on each `(keys[i], values[i])` in turn,
    /// visible to readers at the next publication. A key may repeat: the
    /// last value given for it is the one stored.
    ///
    /// Every key and every value's encoding is checked before any cell is
    /// staged, so a bad key or value changes nothing. The cells are then
    /// put in tile order a chunk of 4096 keys at a time (chunks in the
    /// batch's order): each tile a chunk touches is found and its commit
    /// bitmap read once, the slots of adjacent cells are staged as one
    /// range, and the bitmap is staged once per tile rather than once per
    /// cell. A batch the caller sorted by tile gains the same at any size.
    /// The order is sorted in the buffer the matrix reserved at open and
    /// values pass through the handle's record buffer; nothing is allocated
    /// for the batch.
    ///
    /// A failure while staging (an I/O error) may leave some cells of the
    /// batch staged and others not, in no particular order: each cell holds
    /// its old value or its new one.
    pub fn put_matrix_cells<T: VarlitMatrixBlock>(
        &mut self,
        keys: &[MatrixKey],
        values: &[T],
    ) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.check_write()?;
        if keys.len() != values.len() {
            return Err(Error::MatrixSizeMismatch {
                expected: keys.len() as u64,
                actual: values.len() as u64,
            });
        }
        if keys.is_empty() {
            return Ok(());
        }
        let spec = self.spec;
        let mut encoded = std::mem::take(&mut self.record_buffer);
        let result = (|| {
            self.matrix_mutation(|tiles, _| {
                keys.iter()
                    .try_for_each(|key| tiles.run_key(T::ID, *key, 0).map(drop))
            })?;
            for value in values {
                encode_matrix_slot(spec, value, &mut encoded)?;
            }
            self.matrix_mutation(|tiles, store| {
                tiles.put_cells_ordered(store, T::ID, keys, &mut |index, slot| {
                    encode_matrix_slot(spec, &values[index], &mut encoded)?;
                    slot.copy_from_slice(&encoded);
                    Ok(())
                })
            })
        })();
        self.record_buffer = encoded;
        result
    }

    /// Writes and commits every cell of `region` from `values`, row-major
    /// (`values[i * width + j]` goes to row `region.row_start + i`, column
    /// `region.col_start + j`): the same result as [`Self::put_matrix_cell`]
    /// on each cell, visible to readers at the next publication. A row is
    /// `MatrixRegion::row`, a column `MatrixRegion::column`.
    ///
    /// `values.len()` must equal the region's cell count, every cell must
    /// be inside the matrix, and every value must encode to the slot size;
    /// all of this is checked before any cell is staged, so a bad region or
    /// value changes nothing. An empty region with no values does nothing.
    ///
    /// The region is then put tile by tile: each tile it touches is found
    /// and its commit bitmap read once, the region's cells in each tile row
    /// are staged as one range, and the bitmap is staged once per tile
    /// rather than once per cell. Values pass through the handle's record
    /// buffer and slots through the buffer the matrix reserved at open; a
    /// region of any size streams through them (and through the write-ahead
    /// ring, checkpointing as it fills) and nothing is allocated for it.
    ///
    /// A failure while staging (an I/O error) may leave some cells of the
    /// region staged and others not, in no particular order: each cell
    /// holds its old value or its new one.
    pub fn put_matrix_region<T: VarlitMatrixBlock>(
        &mut self,
        region: MatrixRegion,
        values: &[T],
    ) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.check_write()?;
        let cells = region.cells().ok_or(Error::MatrixSizeMismatch {
            expected: u64::MAX,
            actual: values.len() as u64,
        })?;
        if cells != values.len() as u64 {
            return Err(Error::MatrixSizeMismatch {
                expected: cells,
                actual: values.len() as u64,
            });
        }
        if cells == 0 {
            return Ok(());
        }
        let spec = self.spec;
        let mut encoded = std::mem::take(&mut self.record_buffer);
        let result = (|| {
            self.matrix_mutation(|tiles, _| {
                tiles.run_key(T::ID, region.first(), 0)?;
                tiles
                    .run_key(
                        T::ID,
                        MatrixKey::new(region.row_end - 1, region.col_end - 1),
                        0,
                    )
                    .map(drop)
            })?;
            for value in values {
                encode_matrix_slot(spec, value, &mut encoded)?;
            }
            self.matrix_mutation(|tiles, store| {
                tiles.put_region(store, T::ID, region, &mut |index, slot| {
                    encode_matrix_slot(spec, &values[index], &mut encoded)?;
                    slot.copy_from_slice(&encoded);
                    Ok(())
                })
            })
        })();
        self.record_buffer = encoded;
        result
    }

    /// As [`Self::write_matrix_cell`], from an already encoded payload of exactly `T::SLOT_STRIDE`
    /// bytes ([`Error::MatrixSizeMismatch`] otherwise).
    pub fn write_matrix_cell_payload<T: VarlitMatrixBlock>(
        &mut self,
        key: MatrixKey,
        payload: &[u8],
    ) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.matrix_mutation(|tiles, store| tiles.write_cell(store, T::ID, key, payload))
    }

    /// Copies one cell's bytes out of `source`; see the note on
    /// [`VarlitWriter::copy_matrix_cell_bytes_from`] for why the source borrow is
    /// shared.
    pub fn copy_matrix_cell_bytes_from<From, To>(
        &mut self,
        source: &VarlitFile,
        key: MatrixKey,
    ) -> Result<()>
    where
        From: VarlitMatrixBlock,
        To: VarlitMatrixBlock,
    {
        ensure_matrix_byte_copy_compatible::<From, To>()?;
        // Staged in the source handle's scratch, not a buffer made for
        // this call.
        let mut payload = ScratchLoan::new(&source.record_cache);
        source.matrix_cell_payload_into::<From>(key, &mut payload)?;
        self.write_matrix_cell_payload::<To>(key, &payload)?;
        self.commit_matrix_cell::<To>(key)
    }

    /// Writes a cell, runs the barriers, publishes and syncs its generation,
    /// then calls `hook`. Other pending matrix changes are published too.
    ///
    /// Barrier failures are pre-publication errors and poison the writer.
    /// [`Error::MatrixPublicationUncertain`] requires reopening and inspecting
    /// the confirmed generation before retrying. A published generation whose
    /// final durability request failed yields
    /// [`Error::MatrixCommittedButDurabilityUnproven`]. Both skip the hook.
    /// After successful durable publication, hook failure yields
    /// [`Error::MatrixCommittedButHookFailed`]; retry only the notification.
    pub fn write_matrix_cell_durable<T, F>(
        &mut self,
        key: MatrixKey,
        value: &T,
        hook: F,
    ) -> Result<()>
    where
        T: VarlitMatrixBlock,
        F: FnOnce(MatrixCommitEvent) -> Result<()>,
    {
        let mut barrier = FileMatrixDurabilityBarrier::with_device_flush(self.spec.device_flush);
        self.write_matrix_cell_durable_with_barrier(key, value, &mut barrier, hook)
    }

    /// [`Self::write_matrix_cell_durable`] with a caller-supplied durability
    /// barrier; the same post-commit contract applies. Both barrier callbacks
    /// precede publication and receive the primary file.
    pub fn write_matrix_cell_durable_with_barrier<T, B, F>(
        &mut self,
        key: MatrixKey,
        value: &T,
        barrier: &mut B,
        hook: F,
    ) -> Result<()>
    where
        T: VarlitMatrixBlock,
        B: MatrixDurabilityBarrier + ?Sized,
        F: FnOnce(MatrixCommitEvent) -> Result<()>,
    {
        // Allocate existing public error payloads before any mutation, so a
        // late hook/durability error needs no allocation and Error stays small.
        let mut error_slot = crate::fallible::try_box(Error::InvalidImmediatePolicy)?;
        self.write_matrix_cell(key, value)?;
        let event = {
            let (tiles, source) = self.tiles_read()?;
            let category = tiles.category_of(T::ID)?;
            let (geom, tile, slot) = tiles
                .slot_of(&source, T::ID, key)?
                .ok_or(Error::InvalidMatrixLayout)?;
            MatrixCommitEvent {
                block_id: T::ID,
                category,
                key,
                slot_offset: tile + geom.slot_at(slot),
                slot_len: geom.stride,
            }
        };
        let event = crate::fallible::try_box(event)?;
        // Pre-publication: nothing is visible yet, so a failure here is a
        // plain refusal.
        let sync_data = barrier.sync_matrix_data(self.file.barrier_file());
        if sync_data.is_err() {
            self.file.caller_barrier_failed();
        }
        self.poison_after_started_matrix_error(sync_data)?;
        self.commit_matrix_cell::<T>(key)?;
        let sync_commit = barrier.sync_matrix_commit(self.file.barrier_file());
        if sync_commit.is_err() {
            self.file.caller_barrier_failed();
        }
        self.poison_after_started_matrix_error(sync_commit)?;
        let previous_generation = self.matrix_generation();
        if let Err(source) = self.sync() {
            self.poison.poison();
            *error_slot = source;
            return Err(if self.matrix_generation() != previous_generation {
                Error::MatrixCommittedButDurabilityUnproven {
                    event,
                    source: error_slot,
                }
            } else {
                Error::MatrixPublicationUncertain {
                    event,
                    source: error_slot,
                }
            });
        }
        hook((*event).clone()).map_err(|source| {
            *error_slot = source;
            Error::MatrixCommittedButHookFailed {
                event,
                source: error_slot,
            }
        })
    }

    /// The committed payload of `key` (exactly `T::SLOT_STRIDE` bytes),
    /// charged against `MaterializedBytes`.
    /// Reads one committed cell's encoded payload, `T::SLOT_STRIDE` bytes,
    /// into `out`, which ends exactly that long whatever it held before. A
    /// buffer that already has the capacity is reused; otherwise it grows
    /// through a fallible reservation ([`Error::AllocationFailed`]). The
    /// cell is checked against the `MaterializedBytes` read limit first.
    pub fn matrix_cell_payload_into<T: VarlitMatrixBlock>(
        &self,
        key: MatrixKey,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.spec
            .read_limits
            .check(ReadLimitKey::MaterializedBytes, T::SLOT_STRIDE)?;
        let stride = crate::width::small(T::SLOT_STRIDE);
        if out.capacity() < stride {
            out.clear();
            out.try_reserve_exact(stride)
                .map_err(|_| Error::AllocationFailed {
                    resource: "matrix cell payload",
                    requested: T::SLOT_STRIDE,
                })?;
        }
        out.resize(stride, 0);
        let (tiles, source) = self.tiles_read()?;
        tiles.read_cell(&source, T::ID, key, out)
    }

    /// Decodes one committed cell into `out`, reusing what it owns. On error
    /// `out` is valid but unspecified.
    pub fn read_matrix_cell<T: VarlitMatrixBlock>(
        &self,
        key: MatrixKey,
        out: &mut T,
    ) -> Result<()> {
        // The slot is staged in the handle's scratch, not a buffer made
        // for this call.
        let mut payload = lend_scratch(&self.record_cache);
        let decoded = (|| {
            self.matrix_cell_payload_into::<T>(key, &mut payload)?;
            let materialized_limit = self
                .spec
                .read_limits
                .require(ReadLimitKey::MaterializedBytes)?
                .unwrap_or(u64::MAX);
            let decode_limit = materialized_limit.checked_sub(payload.len() as u64).ok_or(
                Error::ResourceArithmeticOverflow {
                    resource: "materialized bytes",
                },
            )?;
            crate::codec::Decoder::decode_from_slice_limited_into(
                &payload,
                T::ENDIAN.unwrap_or(self.spec.endian),
                decode_limit,
                out,
            )
        })();
        return_scratch(&self.record_cache, payload);
        decoded
    }

    /// The byte length of the aux region `name`; [`Error::MatrixAuxMissing`] when the format
    /// declares none by that name.
    pub fn matrix_aux_len(&self, name: &str) -> Result<u64> {
        self.tiles_read()?.0.aux_len(name)
    }

    /// Reads `len` bytes of the aux region `name` from `offset` into `out`,
    /// which is cleared first and ends exactly `len` bytes long. `len` is
    /// checked against the `MaterializedBytes` read limit and the region is
    /// range-checked before `out` grows; growth goes through a fallible
    /// reservation ([`Error::AllocationFailed`]), and a buffer that already
    /// has the capacity is reused.
    pub fn read_matrix_aux_into(
        &self,
        name: &str,
        offset: u64,
        len: u64,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        self.spec
            .read_limits
            .check(ReadLimitKey::MaterializedBytes, len)?;
        let (tiles, source) = self.tiles_read()?;
        // Range-checked before anything is allocated for it.
        tiles.aux_len(name)?;
        let wanted = crate::width::index(len)?;
        out.clear();
        out.try_reserve_exact(wanted)
            .map_err(|_| Error::AllocationFailed {
                resource: "matrix aux read",
                requested: len,
            })?;
        out.resize(wanted, 0);
        tiles.read_aux(&source, name, offset, out)
    }

    /// The handle's scratch buffer, lent for a scope and returned when the
    /// loan drops: for in-crate callers that need bytes staged without a
    /// buffer of their own.
    pub(crate) fn lend_record_scratch(&self) -> ScratchLoan<'_> {
        ScratchLoan::new(&self.record_cache)
    }

    /// Writes `payload` into the aux region `name` at `offset`. A range past the end of the region
    /// is [`Error::MatrixAuxOutOfBounds`].
    pub fn write_matrix_aux(&mut self, name: &str, offset: u64, payload: &[u8]) -> Result<()> {
        self.matrix_mutation(|tiles, store| tiles.write_aux(store, name, offset, payload))
    }

    /// Whether `key`'s cell of block `T` is committed. A cell in a tile that was never written is
    /// `NotCommitted`.
    pub fn matrix_cell_status<T: VarlitMatrixBlock>(
        &self,
        key: MatrixKey,
    ) -> Result<MatrixCellStatus> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        let (tiles, source) = self.tiles_read()?;
        tiles.cell_status(&source, T::ID, key)
    }

    /// Writes and commits a run of cells: `payloads` holds the encoded
    /// payloads (`T::SLOT_STRIDE` bytes each, as
    /// [`Self::read_matrix_run_bytes_into`] returns them) of consecutive
    /// cells in storage order from `start`, crossing rows. The same as
    /// [`Self::write_matrix_cell_payload`] then [`Self::commit_matrix_cell`]
    /// on each cell, visible to readers at the next publication; a run is
    /// staged a tile row at a time and each tile's commit bitmap once, so
    /// loading many cells costs per tile, not per cell.
    pub fn write_matrix_run_bytes<T: VarlitMatrixBlock>(
        &mut self,
        start: MatrixKey,
        payloads: &[u8],
    ) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.matrix_mutation(|tiles, store| tiles.write_run(store, T::ID, start, payloads))
    }

    /// Sets `key`'s commit bit, which makes the cell readable. The cell must hold a written slot
    /// whose checksum holds: [`Error::MatrixCellNotWritten`] or [`Error::MatrixChecksumMismatch`]
    /// otherwise.
    pub fn commit_matrix_cell<T: VarlitMatrixBlock>(&mut self, key: MatrixKey) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.matrix_mutation(|tiles, store| tiles.commit_cell(store, T::ID, key))
    }

    /// Clears `key`'s commit bit. The cell's bytes stay, so committing it again without a new write
    /// brings back the value it held.
    pub fn clear_matrix_cell<T: VarlitMatrixBlock>(&mut self, key: MatrixKey) -> Result<()> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.matrix_mutation(|tiles, store| tiles.clear_cell(store, T::ID, key))
    }

    /// As [`Self::clear_matrix_cell`], naming the block by its cell commit category.
    pub fn clear_matrix_cell_by_category(&mut self, category: &str, key: MatrixKey) -> Result<()> {
        self.matrix_mutation(|tiles, store| tiles.clear_cell_by_category(store, category, key))
    }

    /// Clears every commit bit of a category. Published readers keep their
    /// snapshot until they follow.
    pub fn clear_matrix_category(&mut self, category: &str) -> Result<u64> {
        self.matrix_mutation(|tiles, store| tiles.clear_category(store, category))
    }

    /// Carries out one action a [`MatrixRecoveryReport`] recommends. `ClearCell` and
    /// `ClearCategory` clear commit bits; `Resume` and `Restart` change nothing; `RebuildCommitMap`
    /// is refused, because it needs the block type: call [`Self::rebuild_matrix_commit_from_crc`].
    pub fn apply_matrix_recovery_action(&mut self, action: &MatrixRecoveryAction) -> Result<()> {
        match action {
            MatrixRecoveryAction::ClearCell { category, key } => {
                self.clear_matrix_cell_by_category(category, *key)
            }
            MatrixRecoveryAction::ClearCategory { category } => {
                self.clear_matrix_category(category).map(|_| ())
            }
            MatrixRecoveryAction::RebuildCommitMap { .. } => Err(Error::InvalidFormatSpec(
                "typed rebuild requires rebuild_matrix_commit_from_crc",
            )),
            MatrixRecoveryAction::Resume | MatrixRecoveryAction::Restart => Ok(()),
        }
    }

    /// Rebuilds a block's commit bits from its per-cell checksums: every
    /// written cell whose checksum holds is committed, every other one is
    /// not. Visits the tiles that exist. Returns the committed count.
    pub fn rebuild_matrix_commit_from_crc<T: VarlitMatrixBlock>(&mut self) -> Result<u64> {
        crate::matrix::ensure_matrix_block::<T>(self.spec)?;
        self.matrix_mutation(|tiles, store| tiles.rebuild_commit_from_crc(store, T::ID))
    }

    /// Whether the single commit flag `name` is set; [`Error::MatrixCommitMissing`] when the format
    /// declares no such flag.
    pub fn is_matrix_single_committed(&self, name: &str) -> Result<bool> {
        let (tiles, source) = self.tiles_read()?;
        tiles.is_single_committed(&source, name)
    }

    /// Sets or clears the single commit flag `name`.
    pub fn set_matrix_single_committed(&mut self, name: &str, value: bool) -> Result<()> {
        self.matrix_mutation(|tiles, store| tiles.set_single_committed(store, name, value))
    }

    /// Whether `channel`'s bit of the per-channel commit `name` is set. An undeclared name or a
    /// channel out of range is [`Error::MatrixCommitMissing`].
    pub fn is_matrix_channel_committed(&self, name: &str, channel: u64) -> Result<bool> {
        let (tiles, source) = self.tiles_read()?;
        tiles.is_channel_committed(&source, name, channel)
    }

    /// Sets or clears `channel`'s bit of the per-channel commit `name`.
    pub fn set_matrix_channel_committed(
        &mut self,
        name: &str,
        channel: u64,
        value: bool,
    ) -> Result<()> {
        self.matrix_mutation(|tiles, store| {
            tiles.set_channel_committed(store, name, channel, value)
        })
    }

    /// What a resumed writer should do with this category: `Clean` when none
    /// or all of its cells are committed, `Partial` otherwise.
    pub fn matrix_resume_signal(&self, category: &str) -> Result<MatrixResumeSignal> {
        let (tiles, source) = self.tiles_read()?;
        tiles.resume_signal(&source, category)
    }

    /// Verifies every tile's header and commit bitmap now. A damaged one is a
    /// `Recoverable` finding recommending its category be cleared.
    pub fn verify_matrix_metadata(&self) -> Result<MatrixRecoveryReport> {
        let (tiles, source) = self.tiles_read()?;
        tiles.verify(&source)
    }
}

/// Encodes `value` into exactly `T::SLOT_STRIDE` bytes of `encoded`, the
/// handle's record buffer lent for the call, in the block's byte order or,
/// when it declares none, `spec`'s.
fn encode_matrix_slot<T: VarlitMatrixBlock>(
    spec: FormatSpec,
    value: &T,
    encoded: &mut Vec<u8>,
) -> Result<()> {
    match crate::codec::encode_into_limited(
        value,
        T::ENDIAN.unwrap_or(spec.endian),
        T::SLOT_STRIDE.saturating_add(1),
        "matrix slot payload",
        encoded,
        spec.legacy_positional(),
    ) {
        Ok(()) if encoded.len() as u64 == T::SLOT_STRIDE => Ok(()),
        Ok(()) => Err(Error::MatrixSizeMismatch {
            expected: T::SLOT_STRIDE,
            actual: encoded.len() as u64,
        }),
        Err(Error::LimitExceeded { actual, .. }) => Err(Error::MatrixSizeMismatch {
            expected: T::SLOT_STRIDE,
            actual,
        }),
        Err(error) => Err(error),
    }
}
