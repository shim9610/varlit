// The layout reader.

// Included by `layout.rs`, whose module it shares.

impl LayoutReader {
    /// Opens the custom-layout file at `path` for reading: reads the file header and locates
    /// the segments.
    ///
    /// Fails when `spec` is not valid or does not declare a custom layout, when the file
    /// exceeds the format's resource limits, when the header does not match the declaration,
    /// and with the I/O error when the file cannot be opened or read.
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

    /// [`Self::open`] that accepts limits declared [`crate::ReadLimit::TrustedUnbounded`]. For
    /// files from a trusted source only.
    pub fn open_trusted_unbounded<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        let spec = spec.authorize_trusted_read();
        spec.validate()?;
        Self::open_inner(spec, path)
    }

    fn open_inner<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<Self> {
        ensure_custom_layout_spec(spec)?;
        ensure_layout_open_limits(spec)?;
        let path = path.as_ref().to_path_buf();
        let snapshot = SnapshotFile::new(crate::primary_file::PrimaryFile::new(
            crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), &path)?,
            None,
        ))?;
        spec.read_limits.check_file_len(snapshot.len())?;
        let header = read_file_header(spec, &snapshot)?;
        let slots = scan_layout_segment_slots(spec, &snapshot, header.len, header.index_bytes)?;
        Ok(Self {
            spec,
            path,
            snapshot,
            file_header_len: header.len,
            file_header_fields: header.fields,
            slots,
        })
    }

    /// Returns the format this reader was opened with, with its resolved limits.
    pub fn spec(&self) -> FormatSpec {
        self.spec.ordinary_read()
    }

    /// Returns the path the reader was opened with.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the length of the file header in bytes.
    pub fn file_header_len(&self) -> u64 {
        self.file_header_len
    }

    /// Returns the fields read from the file header.
    pub fn file_header_fields(&self) -> &[LayoutFieldValue] {
        &self.file_header_fields
    }

    /// Returns the value of the file header field `name`, or `None` when there is none.
    pub fn file_header_field(&self, name: &str) -> Option<&LayoutValue> {
        self.file_header_fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| &field.value)
    }

    /// How many segments the file holds.
    pub fn segment_count(&self) -> usize {
        self.slots.len()
    }

    /// The segment at `index`, by value.
    ///
    /// Owned and fallible, not a borrow out of a retained array. A borrow is
    /// the shape that keeps every segment resident: it promises the caller that
    /// all of them exist, contiguously, for as long as the borrow lives — which
    /// is the one thing a reader that rebuilds a segment from the file cannot
    /// offer. This is the same change the record index went through, for the
    /// same reason, and `LayoutSegmentInfo` carries two `Vec<LayoutFieldValue>`
    /// so the array it replaces is several allocations per segment.
    pub fn segment(&self, index: usize) -> Result<Option<LayoutSegmentInfo>> {
        let Some(slot) = self.slots.get(index)?.map(SegmentSlot::decode) else {
            return Ok(None);
        };
        let dispatch = segment_dispatch_table(self.spec)?;
        let mut cursor = self.snapshot.cursor_at(slot.segment_start)?;
        self.rebuild_segment(&mut cursor, &dispatch, slot).map(Some)
    }

    /// Rebuilds one segment from its own bytes.
    ///
    /// The cursor is the caller's so a walk can reuse one: it wraps a
    /// `BufReader` over a duplicated descriptor, and minting one per segment
    /// would be a `dup` syscall per segment.
    fn rebuild_segment(
        &self,
        cursor: &mut SnapshotCursor,
        dispatch: &[SegmentDispatch],
        slot: SegmentSlot,
    ) -> Result<LayoutSegmentInfo> {
        let descriptor = dispatch
            .get(slot.dispatch_index as usize)
            .ok_or(Error::LayoutInvalidSegmentBounds {
                offset: slot.segment_start,
            })?
            .descriptor;
        read_layout_segment_at(
            self.spec,
            cursor,
            descriptor,
            slot.segment_start,
            self.snapshot.len(),
        )
        .map_err(|failure| failure.error)
    }

    /// Every segment in file order, each one fallible.
    /// One dispatch table and one cursor for the whole walk, not one per
    /// segment. Both are built on the first `next()` so that `segments()`
    /// itself stays infallible.
    pub fn segments(&self) -> impl Iterator<Item = Result<LayoutSegmentInfo>> + '_ {
        let mut state: Option<(Vec<SegmentDispatch>, SnapshotCursor)> = None;
        (0..self.slots.len()).map(move |index| {
            let slot = SegmentSlot::decode(self.slots.get(index)?.expect("index in directory"));
            if state.is_none() {
                state = Some((
                    segment_dispatch_table(self.spec)?,
                    self.snapshot.cursor_at(self.file_header_len)?,
                ));
            }
            let (dispatch, cursor) = state.as_mut().expect("built immediately above");
            self.rebuild_segment(cursor, dispatch, slot)
        })
    }

    /// Fills the caller's buffer with every segment.
    ///
    /// `out` is cleared and then extended, so a caller that reuses one buffer
    /// allocates once and never again.
    pub fn segments_into(&self, out: &mut Vec<LayoutSegmentInfo>) -> Result<()> {
        out.clear();
        let dispatch = segment_dispatch_table(self.spec)?;
        let mut charge =
            layout_fields_resident_bytes(self.spec.layout.file_header().map_or(&[], |h| h.fields))?;
        for (index, segment) in self.segments().enumerate() {
            let slot = SegmentSlot::decode(self.slots.get(index)?.expect("index in directory"));
            charge = charge_layout_segment(
                self.spec,
                index,
                dispatch[slot.dispatch_index as usize].descriptor,
                charge,
            )?;
            out.try_reserve(1).map_err(|_| Error::AllocationFailed {
                resource: "layout segments",
                requested: charge,
            })?;
            out.push(segment?);
        }
        Ok(())
    }

    /// Reads segment `index`'s metadata into `out`, which is cleared first
    /// and ends exactly the metadata's length. The length is checked against
    /// the `MaterializedBytes` and `RecordPayloadLen` read limits before `out`
    /// grows; growth goes through a fallible reservation
    /// ([`Error::AllocationFailed`]), and a buffer that already has the
    /// capacity is reused.
    pub fn read_metadata_into(&self, index: usize, out: &mut Vec<u8>) -> Result<()> {
        let segment = self
            .segment(index)?
            .ok_or(Error::LayoutInvalidSegmentBounds { offset: 0 })?;
        self.read_snapshot_range_into(segment.metadata_offset, segment.metadata_len, out)
    }

    /// Reads `len` bytes of segment `index`'s metadata from `offset` into
    /// `out`, as [`Self::read_metadata_into`] does; a range outside the
    /// metadata is refused before anything is read.
    pub fn read_metadata_range_into(
        &self,
        index: usize,
        offset: u64,
        len: u64,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let segment = self
            .segment(index)?
            .ok_or(Error::LayoutInvalidSegmentBounds { offset: 0 })?;
        let absolute = checked_subrange(
            segment.metadata_offset,
            segment.metadata_len,
            offset,
            len,
            segment.segment_start,
        )?;
        self.read_snapshot_range_into(absolute, len, out)
    }

    /// Reads segment `index`'s raw bytes into `out`, under the same limits
    /// and buffer rules as [`Self::read_metadata_into`].
    pub fn read_raw_into(&self, index: usize, out: &mut Vec<u8>) -> Result<()> {
        let segment = self
            .segment(index)?
            .ok_or(Error::LayoutInvalidSegmentBounds { offset: 0 })?;
        self.read_snapshot_range_into(segment.raw_offset, segment.raw_len, out)
    }

    /// Reads `len` bytes of segment `index`'s raw bytes from `offset` into
    /// `out`, as [`Self::read_raw_into`] does; a range outside the raw bytes
    /// is refused before anything is read.
    pub fn read_raw_range_into(
        &self,
        index: usize,
        offset: u64,
        len: u64,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let segment = self
            .segment(index)?
            .ok_or(Error::LayoutInvalidSegmentBounds { offset: 0 })?;
        let absolute = checked_subrange(
            segment.raw_offset,
            segment.raw_len,
            offset,
            len,
            segment.segment_start,
        )?;
        self.read_snapshot_range_into(absolute, len, out)
    }

    fn read_snapshot_range_into(&self, offset: u64, len: u64, out: &mut Vec<u8>) -> Result<()> {
        self.spec
            .read_limits
            .check(ReadLimitKey::MaterializedBytes, len)?;
        let limit = self
            .spec
            .read_limits
            .require(ReadLimitKey::RecordPayloadLen)?
            .unwrap_or(u64::MAX);
        self.snapshot
            .read_into_at(offset, len, limit, "record payload length", out)
    }
}
