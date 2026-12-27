// The layout writer

// Included by `layout.rs`, whose module it shares.

/// The witness this writer's segment write demands, and the token that proves
/// its in-flight window is open. Both are typed by the writer they speak for,
/// so neither can be produced by some other writer's flag. See
/// `crate::writer_permit`.
pub(crate) type LayoutMutationPermit<'a> = MutationPermit<'a, LayoutWriter>;

impl GuardedWriter for LayoutWriter {
    fn poison_flag(&self) -> &PoisonFlag {
        &self.poison
    }
    fn poison_flag_mut(&mut self) -> &mut PoisonFlag {
        &mut self.poison
    }
}

impl LayoutWriter {
    /// Creates the custom-layout file at `path`, truncating an existing one, with no
    /// caller-supplied header fields, and takes its writer lock.
    ///
    /// Fails when `spec` is not valid or does not declare a custom layout, when the header
    /// needs a field value that was not given, when another writer holds the lock, and with the
    /// I/O error when the file cannot be created or written.
    pub fn create<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        let spec = spec.resolve_entrypoint();
        spec.validate()?;
        Self::create_inner(spec, path, &[])
    }

    /// [`Self::create`] with the format's limits tightened by `limits`; see
    /// [`FormatSpec::tighten_read_limits`].
    pub fn create_with_limits<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        limits: ReadLimits,
    ) -> Result<Self> {
        Self::create(spec.tighten_read_limits(limits), path)
    }

    /// [`Self::create`] with `limits` overlaid on the format's; see
    /// [`FormatSpec::with_resource_limits`].
    pub fn create_with_resource_limits<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        limits: ResourceLimits,
    ) -> Result<Self> {
        Self::create(spec.with_resource_limits(limits), path)
    }

    /// [`Self::create`] that accepts limits declared [`crate::ReadLimit::TrustedUnbounded`].
    pub fn create_trusted_unbounded<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        let spec = spec.authorize_trusted_read();
        spec.validate()?;
        Self::create_inner(spec, path, &[])
    }

    /// [`Self::create`] with `fields` as the caller-supplied values of the file header.
    ///
    /// The values are checked before the file is touched, so a refused header leaves an
    /// existing file as it was. Fails with [`Error::LayoutFieldUnexpected`] when a field is
    /// given that the header does not declare.
    pub fn create_with_header<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        fields: &[LayoutFieldValue],
    ) -> Result<Self> {
        let spec = spec.resolve_entrypoint();
        spec.validate()?;
        Self::create_inner(spec, path, fields)
    }

    /// [`Self::create_with_header`] with the format's limits tightened by `limits`; see
    /// [`FormatSpec::tighten_read_limits`].
    pub fn create_with_header_and_limits<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        fields: &[LayoutFieldValue],
        limits: ReadLimits,
    ) -> Result<Self> {
        Self::create_with_header(spec.tighten_read_limits(limits), path, fields)
    }

    /// [`Self::create_with_header`] with `limits` overlaid on the format's; see
    /// [`FormatSpec::with_resource_limits`].
    pub fn create_with_header_and_resource_limits<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        fields: &[LayoutFieldValue],
        limits: ResourceLimits,
    ) -> Result<Self> {
        Self::create_with_header(spec.with_resource_limits(limits), path, fields)
    }

    /// [`Self::create_with_header`] that accepts limits declared
    /// [`crate::ReadLimit::TrustedUnbounded`].
    pub fn create_with_header_trusted_unbounded<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        fields: &[LayoutFieldValue],
    ) -> Result<Self> {
        let spec = spec.authorize_trusted_read();
        spec.validate()?;
        Self::create_inner(spec, path, fields)
    }

    fn create_inner<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        fields: &[LayoutFieldValue],
    ) -> Result<Self> {
        ensure_custom_layout_spec(spec)?;
        ensure_layout_writer_create_limits(spec)?;
        let (header_len, index_bytes) = match spec.layout.file_header() {
            Some(header) => {
                ensure_no_unexpected_fields_for(header.fields, fields)?;
                (
                    file_header_len(header)?,
                    layout_fields_resident_bytes(header.fields)?,
                )
            }
            None if fields.is_empty() => (0, 0),
            None => return Err(Error::LayoutFieldUnexpected(fields[0].name.to_string())),
        };
        // A new file is at least its header.
        spec.read_limits.check_file_len(header_len)?;
        spec.read_limits
            .check(ReadLimitKey::ScanBytes, header_len)?;
        spec.read_limits
            .check(ReadLimitKey::IndexBytes, index_bytes)?;
        // Every value is checked before the file is touched: creating
        // truncates, and a refused header must leave an existing file as it
        // was.
        if let Some(header) = spec.layout.file_header() {
            write_static_layout_fields(&mut std::io::sink(), header.fields, fields, spec.endian)?;
        }
        let path = path.as_ref().to_path_buf();
        let lock = crate::file::WriterLock::acquire(&path)?;
        // `_lock` here is not an `Option`, so this cannot use the wrapper that
        // installs the claim into a `VarlitFile`. `with_writer_lock_value` gives
        // the same lifecycle for a different shape: the body borrows the lock
        // and returns the parts, a failure releases with a report, and the
        // claim is installed below only once there is a writer to own it.
        let ((file, segment_counts), lock) = crate::file::with_writer_lock_value(lock, |lock| {
            let mut file = crate::primary_file::open_data_file(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false),
                &path,
            )?;
            // bind the single-writer object lock before any
            // destructive initialization. Opening with `.truncate(true)`
            // would clear the new object inside the pre-bind window where a
            // losing concurrent creator could still hold an unbound handle
            // to it; truncate through the bound handle instead. Mirrors
            // VarlitFile::create_impl.
            lock.bind_native(&file, &path)?;
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            if let Some(header) = spec.layout.file_header() {
                write_static_layout_fields(&mut file, header.fields, fields, spec.endian)?;
            }
            Ok((file, initial_segment_counts(spec)?))
        })?;
        Ok(Self {
            spec,
            path,
            file,
            segment_counts,
            index_bytes,
            unsynced: crate::durability::Unsynced::everything(),
            poison: PoisonFlag::healthy(),
            _lock: lock,
        })
    }

    /// Opens the existing custom-layout file at `path` to append segments, and takes its writer
    /// lock. The file's header and segments are scanned first.
    ///
    /// Fails when `spec` is not valid or does not declare a custom layout, when the file does
    /// not match the declaration or exceeds the format's resource limits, when another writer
    /// holds the lock, and with the I/O error when the file cannot be opened or read.
    pub fn open<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        let spec = spec.resolve_entrypoint();
        spec.validate()?;
        Self::open_inner(spec, path)
    }

    /// [`Self::open`] with the format's limits tightened by `limits`; see
    /// [`FormatSpec::tighten_read_limits`].
    pub fn open_with_limits<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        limits: ReadLimits,
    ) -> Result<Self> {
        Self::open(spec.tighten_read_limits(limits), path)
    }

    /// [`Self::open`] with `limits` overlaid on the format's; see
    /// [`FormatSpec::with_resource_limits`].
    pub fn open_with_resource_limits<P: AsRef<Path>>(
        spec: FormatSpec,
        path: P,
        limits: ResourceLimits,
    ) -> Result<Self> {
        Self::open(spec.with_resource_limits(limits), path)
    }

    /// [`Self::open`] that accepts limits declared [`crate::ReadLimit::TrustedUnbounded`].
    pub fn open_trusted_unbounded<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        let spec = spec.authorize_trusted_read();
        spec.validate()?;
        Self::open_inner(spec, path)
    }

    fn open_inner<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        ensure_custom_layout_spec(spec)?;
        ensure_layout_writer_open_limits(spec)?;
        let path = path.as_ref().to_path_buf();
        let lock = crate::file::WriterLock::acquire(&path)?;
        // Every refusal below - the file-length limit, a rejected header, a
        // segment scan that does not add up - happens with the claim already
        // taken; see `create_inner` for why this shape uses this wrapper.
        let ((file, segment_counts, index_bytes), lock) =
            crate::file::with_writer_lock_value(lock, |lock| {
                let mut file = crate::primary_file::open_data_file(
                    OpenOptions::new().read(true).write(true),
                    &path,
                )?;
                lock.bind_native(&file, &path)?;
                let snapshot = SnapshotFile::new(crate::primary_file::PrimaryFile::new(
                    file.try_clone()?,
                    None,
                ))?;
                spec.read_limits.check_file_len(snapshot.len())?;
                let header = read_file_header(spec, &snapshot)?;
                // Counting, not retaining: the writer's only use for the scan is
                // the per-name tally the walk already maintains, so nothing here
                // grows with the number of segments in the file.
                let (segment_counts, index_bytes) =
                    scan_layout_segment_counts(spec, &snapshot, header.len, header.index_bytes)?;
                file.seek(SeekFrom::Start(snapshot.len()))?;
                Ok((file, segment_counts, index_bytes))
            })?;
        Ok(Self {
            spec,
            path,
            file,
            segment_counts,
            index_bytes,
            unsynced: crate::durability::Unsynced::everything(),
            poison: PoisonFlag::healthy(),
            _lock: lock,
        })
    }

    /// Returns the path of the file being written.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the format this writer was opened with, with its resolved limits.
    pub fn spec(&self) -> FormatSpec {
        self.spec.ordinary_read()
    }

    /// Appends one segment whose metadata and raw bytes are given as slices, and returns where
    /// its parts were written. See [`Self::write_segment_streamed`].
    pub fn write_segment(&mut self, segment: SegmentWrite<'_>) -> Result<LayoutSegmentInfo> {
        self.write_segment_streamed(SegmentWriteStream {
            name: segment.name,
            fields: segment.fields,
            footer_fields: segment.footer_fields,
            write_metadata: |writer: &mut dyn Write| {
                writer.write_all(segment.metadata)?;
                Ok(())
            },
            write_raw: |writer: &mut dyn Write| {
                writer.write_all(segment.raw)?;
                Ok(())
            },
        })
    }

    /// Appends one segment at the end of the file, with the metadata and the raw bytes written
    /// by the callbacks of `segment`, and returns where its parts were written.
    ///
    /// Fails when the format declares no segment of that name, when a field value is missing,
    /// unexpected or of the wrong type, when a resource limit would be exceeded, when a
    /// callback or the I/O fails, and when the writer is refusing after an earlier failure.
    pub fn write_segment_streamed<M, R>(
        &mut self,
        segment: SegmentWriteStream<'_, M, R>,
    ) -> Result<LayoutSegmentInfo>
    where
        M: FnOnce(&mut dyn Write) -> Result<()>,
        R: FnOnce(&mut dyn Write) -> Result<()>,
    {
        self.check_mutation(LAYOUT_WRITER_POISON_CONTEXT)?;
        let descriptor = segment_descriptor(self.spec, segment.name)?;
        self.ensure_segment_can_write(descriptor)?;
        let footer_fields = descriptor.footer.map(|footer| footer.fields).unwrap_or(&[]);
        prevalidate_patchable_layout_fields(
            descriptor.lead_in.fields,
            segment.fields,
            self.spec.endian,
        )?;
        prevalidate_patchable_layout_fields(
            footer_fields,
            segment.footer_fields,
            self.spec.endian,
        )?;
        let lead_in_len = descriptor_lead_in_len(descriptor)?;
        let footer_len = descriptor_footer_len(descriptor)?;
        let original_eof = self.file.metadata()?.len();
        self.spec.read_limits.check_file_len(original_eof)?;
        self.spec
            .read_limits
            .check(ReadLimitKey::ScanBytes, original_eof)?;
        let original_cursor = self.file.stream_position()?;
        let after_lead_in =
            original_eof
                .checked_add(lead_in_len)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "layout file growth",
                })?;
        let minimum_segment_end =
            after_lead_in
                .checked_add(footer_len)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "layout file growth",
                })?;
        // Before the first byte of the segment: its lead-in and footer alone
        // must fit a declared `max_file_len`. The payload is held to it when
        // its length is known, below, and the segment is rolled back.
        self.spec.read_limits.check_file_len(minimum_segment_end)?;
        self.spec
            .read_limits
            .check(ReadLimitKey::ScanBytes, minimum_segment_end)?;
        // Appending retains only schema-sized counters, not a segment index.
        let next_index_bytes = self.index_bytes;
        let max_payload_len = self
            .spec
            .read_limits
            .require(ReadLimitKey::RecordPayloadLen)?;
        let max_scan_len = self.spec.read_limits.require(ReadLimitKey::ScanBytes)?;
        let in_flight_file_len_limit = self.spec.read_limits.file_len_limit();
        let (segment_count_index, original_segment_count, next_segment_count) =
            self.segment_count_checkpoint(descriptor.name)?;

        // Shape B, mechanical enforcement. This writer's flag is not
        // a one-way poison: it marks the segment write *in flight*, so a
        // `LayoutWriter` observed part-way through a body refuses every
        // operation, and only a failed rollback leaves it refusing for good.
        // `begin_mutation` consumes the permit, so the window cannot be opened
        // on a writer that is already refusing, and the body below cannot be
        // entered without the witness that the window is open.
        let endian = self.spec.endian;
        let mut in_flight = self.ensure_not_poisoned()?.begin_mutation()?;
        let result = (|| {
            in_flight.file.seek(SeekFrom::Start(original_eof))?;
            let segment_start = original_eof;
            let mut patches = Vec::new();
            write_patchable_layout_fields(
                &mut in_flight.file,
                descriptor.lead_in.fields,
                segment.fields,
                endian,
                &mut patches,
            )?;
            let metadata_offset = after_lead_in;
            let mut metadata_writer = CountingWriter::new(
                &mut in_flight.file,
                metadata_offset,
                max_payload_len,
                max_scan_len,
                in_flight_file_len_limit,
            );
            let metadata_result = (segment.write_metadata)(&mut metadata_writer);
            if let Some(error) = metadata_writer.take_failure() {
                return Err(error);
            }
            metadata_result?;
            let metadata_len = metadata_writer.bytes_written();
            let raw_offset = metadata_offset.checked_add(metadata_len).ok_or(
                Error::ResourceArithmeticOverflow {
                    resource: "layout file growth",
                },
            )?;
            let mut raw_writer = CountingWriter::new(
                &mut in_flight.file,
                raw_offset,
                max_payload_len,
                max_scan_len,
                in_flight_file_len_limit,
            );
            let raw_result = (segment.write_raw)(&mut raw_writer);
            if let Some(error) = raw_writer.take_failure() {
                return Err(error);
            }
            raw_result?;
            let raw_len = raw_writer.bytes_written();
            let footer_offset =
                raw_offset
                    .checked_add(raw_len)
                    .ok_or(Error::ResourceArithmeticOverflow {
                        resource: "layout file growth",
                    })?;
            let footer_end =
                footer_offset
                    .checked_add(footer_len)
                    .ok_or(Error::ResourceArithmeticOverflow {
                        resource: "layout file growth",
                    })?;
            in_flight.spec.read_limits.check_file_len(footer_end)?;
            in_flight
                .spec
                .read_limits
                .check(ReadLimitKey::ScanBytes, footer_end)?;
            if let Some(footer) = descriptor.footer {
                write_patchable_layout_fields(
                    &mut in_flight.file,
                    footer.fields,
                    segment.footer_fields,
                    endian,
                    &mut patches,
                )?;
            }
            let segment_end = footer_end;
            let anchors = Anchors {
                segment_start,
                after_lead_in,
                metadata_start: metadata_offset,
                raw_region_start: raw_offset,
                segment_end,
                footer_start: footer_offset,
                footer_end,
            };
            let fields =
                collect_written_layout_values(descriptor.lead_in.fields, segment.fields, anchors)?;
            let footer_fields = descriptor
                .footer
                .map(|footer| {
                    collect_written_layout_values(footer.fields, segment.footer_fields, anchors)
                })
                .unwrap_or_else(|| Ok(Vec::new()))?;

            for patch in patches {
                let value = finalized_value(patch.field, anchors)?;
                in_flight.file.seek(SeekFrom::Start(patch.offset))?;
                write_layout_value(&mut in_flight.file, patch.field, &value, endian)?;
            }
            in_flight.file.seek(SeekFrom::Start(segment_end))?;
            in_flight.unsynced.note(segment_start, segment_end);

            Ok(LayoutSegmentInfo {
                name: descriptor.name,
                fields,
                footer_fields,
                segment_start,
                lead_in_len,
                metadata_offset,
                metadata_len,
                raw_offset,
                raw_len,
                footer_offset,
                footer_len,
                segment_end,
            })
        })();

        match result {
            Ok(info) => {
                in_flight.segment_counts[segment_count_index].count = next_segment_count;
                in_flight.index_bytes = next_index_bytes;
                in_flight.end_mutation();
                Ok(info)
            }
            Err(error) => {
                if let Err(source) = in_flight.rollback_segment_write(
                    original_eof,
                    original_cursor,
                    segment_count_index,
                    original_segment_count,
                ) {
                    return Err(Error::WriteRollbackFailed {
                        operation: "layout segment write",
                        source,
                    });
                }
                in_flight.end_mutation();
                Err(error)
            }
        }
    }

    /// Flushes the file handle's buffered writes. Does not sync to the storage device; see
    /// [`Self::sync`].
    pub fn flush(&mut self) -> Result<()> {
        let _permit = self.ensure_not_poisoned()?;
        self.file.flush()?;
        Ok(())
    }

    /// Syncs the file to the storage device, as the format's device flush setting says.
    ///
    /// After a failure, calling it again writes what it could not store once
    /// more. The format's segments carry no checksum of their own: on a file
    /// system that drops pages it could not write, check what the file reads.
    pub fn sync(&mut self) -> Result<()> {
        let _permit = self.ensure_not_poisoned()?;
        self.unsynced.sync(&self.file, |file| {
            crate::durability::sync_all(file, self.spec.device_flush)
        })?;
        Ok(())
    }

    /// The one poison check for this writer, and the only source of the
    /// witness its guarded operations demand.
    ///
    /// Shape B, mechanical enforcement. `PoisonFlag` owns the state
    /// and lives in `crate::writer_permit`, so nothing in this file can read or
    /// assign it; the only way to reach [`Self::write_segment_body`] — which
    /// holds every byte this writer puts on disk after creation — is to hold
    /// the [`MutationPermit`] this returns.
    fn ensure_not_poisoned(&mut self) -> Result<LayoutMutationPermit<'_>> {
        self.writer_permit(LAYOUT_WRITER_POISON_CONTEXT)
    }

    fn ensure_segment_can_write(&self, descriptor: SegmentDescriptor) -> Result<()> {
        if descriptor.repeat == SegmentRepeat::Once
            && self
                .segment_counts
                .iter()
                .any(|count| count.name == descriptor.name && count.count > 0)
        {
            return Err(Error::LayoutRepeatedOnceSegment {
                segment: descriptor.name.to_string(),
                offset: self.file.metadata()?.len(),
            });
        }
        let segment_count = self.segment_counts.iter().try_fold(0u64, |total, count| {
            total
                .checked_add(count.count)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "layout segment count",
                })
        })?;
        let prospective_count =
            segment_count
                .checked_add(1)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "layout segment count",
                })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::Segments, prospective_count)?;
        Ok(())
    }

    fn segment_count_checkpoint(&self, name: &'static str) -> Result<(usize, u64, u64)> {
        let (index, count) = self
            .segment_counts
            .iter()
            .enumerate()
            .find(|(_, count)| count.name == name)
            .map(|(index, count)| (index, count.count))
            .ok_or(Error::InvalidFormatSpec("layout segment count is missing"))?;
        let next = count
            .checked_add(1)
            .ok_or(Error::InvalidFormatSpec("layout segment count overflow"))?;
        Ok((index, count, next))
    }

    fn rollback_segment_write(
        &mut self,
        original_eof: u64,
        original_cursor: u64,
        segment_count_index: usize,
        original_segment_count: u64,
    ) -> io::Result<()> {
        self.segment_counts[segment_count_index].count = original_segment_count;
        let truncate_error = self.file.set_len(original_eof).err();
        let seek_error = self
            .file
            .seek(SeekFrom::Start(original_cursor))
            .map(|_| ())
            .err();
        match truncate_error.or(seek_error) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}
