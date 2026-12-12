// Layout entry points on FormatSpec, and file inspection.

// Included by `layout.rs`, whose module it shares.

impl FormatSpec {
    pub fn create_layout_writer<P: AsRef<Path>>(self, path: P) -> Result<LayoutWriter> {
        let spec = ordinary_layout_spec(self);
        spec.validate()?;
        LayoutWriter::create_inner(spec, path, &[])
    }

    pub fn create_layout_writer_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<LayoutWriter> {
        self.tighten_read_limits(limits).create_layout_writer(path)
    }

    pub fn create_layout_writer_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<LayoutWriter> {
        self.with_resource_limits(limits).create_layout_writer(path)
    }

    pub fn create_layout_writer_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<LayoutWriter> {
        let spec = self.authorize_trusted_read();
        spec.validate()?;
        LayoutWriter::create_inner(spec, path, &[])
    }

    pub fn create_layout_writer_with_header<P: AsRef<Path>>(
        self,
        path: P,
        fields: &[LayoutFieldValue],
    ) -> Result<LayoutWriter> {
        let spec = ordinary_layout_spec(self);
        spec.validate()?;
        LayoutWriter::create_inner(spec, path, fields)
    }

    pub fn create_layout_writer_with_header_and_limits<P: AsRef<Path>>(
        self,
        path: P,
        fields: &[LayoutFieldValue],
        limits: ReadLimits,
    ) -> Result<LayoutWriter> {
        self.tighten_read_limits(limits)
            .create_layout_writer_with_header(path, fields)
    }

    pub fn create_layout_writer_with_header_and_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        fields: &[LayoutFieldValue],
        limits: ResourceLimits,
    ) -> Result<LayoutWriter> {
        self.with_resource_limits(limits)
            .create_layout_writer_with_header(path, fields)
    }

    pub fn create_layout_writer_with_header_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
        fields: &[LayoutFieldValue],
    ) -> Result<LayoutWriter> {
        let spec = self.authorize_trusted_read();
        spec.validate()?;
        LayoutWriter::create_inner(spec, path, fields)
    }

    pub fn open_layout_writer<P: AsRef<Path>>(self, path: P) -> Result<LayoutWriter> {
        let spec = ordinary_layout_spec(self);
        spec.validate()?;
        LayoutWriter::open_inner(spec, path)
    }

    pub fn open_layout_writer_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<LayoutWriter> {
        self.tighten_read_limits(limits).open_layout_writer(path)
    }

    pub fn open_layout_writer_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<LayoutWriter> {
        self.with_resource_limits(limits).open_layout_writer(path)
    }

    pub fn open_layout_writer_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<LayoutWriter> {
        let spec = self.authorize_trusted_read();
        spec.validate()?;
        LayoutWriter::open_inner(spec, path)
    }

    pub fn open_layout_reader<P: AsRef<Path>>(self, path: P) -> Result<LayoutReader> {
        let spec = ordinary_layout_spec(self);
        spec.validate()?;
        LayoutReader::open_inner(spec, path)
    }

    pub fn open_layout_reader_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<LayoutReader> {
        self.tighten_read_limits(limits).open_layout_reader(path)
    }

    pub fn open_layout_reader_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<LayoutReader> {
        self.with_resource_limits(limits).open_layout_reader(path)
    }

    pub fn open_layout_reader_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<LayoutReader> {
        let spec = self.authorize_trusted_read();
        spec.validate()?;
        LayoutReader::open_inner(spec, path)
    }

    pub fn inspect_layout_file<P: AsRef<Path>>(self, path: P) -> Result<LayoutFileInfo> {
        let spec = ordinary_layout_spec(self);
        spec.validate()?;
        inspect_layout_file_inner(spec, path)
    }

    pub fn inspect_layout_file_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<LayoutFileInfo> {
        self.tighten_read_limits(limits).inspect_layout_file(path)
    }

    pub fn inspect_layout_file_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<LayoutFileInfo> {
        self.with_resource_limits(limits).inspect_layout_file(path)
    }

    pub fn inspect_layout_file_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<LayoutFileInfo> {
        let spec = self.authorize_trusted_read();
        spec.validate()?;
        inspect_layout_file_inner(spec, path)
    }

    pub fn inspect_layout_file_report<P: AsRef<Path>>(self, path: P) -> Result<LayoutScanReport> {
        let spec = ordinary_layout_spec(self);
        spec.validate()?;
        inspect_layout_file_report_inner(spec, path)
    }

    pub fn inspect_layout_file_report_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<LayoutScanReport> {
        self.tighten_read_limits(limits)
            .inspect_layout_file_report(path)
    }

    pub fn inspect_layout_file_report_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<LayoutScanReport> {
        self.with_resource_limits(limits)
            .inspect_layout_file_report(path)
    }

    pub fn inspect_layout_file_report_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<LayoutScanReport> {
        let spec = self.authorize_trusted_read();
        spec.validate()?;
        inspect_layout_file_report_inner(spec, path)
    }
}

fn inspect_layout_file_inner<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Result<LayoutFileInfo> {
    if spec.layout.is_varlit_native_default() {
        inspect_native_layout_file(spec, path)
    } else {
        let reader = LayoutReader::open_inner(spec, path)?;
        // This one materialises every segment on purpose — it is the whole
        // point of `inspect_layout_file` — so it is the caller who chooses to
        // pay it, not the reader.
        let mut segments = Vec::new();
        reader.segments_into(&mut segments)?;
        Ok(LayoutFileInfo {
            plan: spec.effective_layout(),
            file_header_len: reader.file_header_len,
            file_header_fields: reader.file_header_fields,
            segments,
        })
    }
}

fn inspect_layout_file_report_inner<P: AsRef<Path>>(
    spec: FormatSpec,
    path: P,
) -> Result<LayoutScanReport> {
    if spec.layout.is_varlit_native_default() {
        let info = inspect_native_layout_file(spec, path)?;
        return Ok(LayoutScanReport {
            plan: info.plan,
            file_header_len: info.file_header_len,
            file_header_fields: info.file_header_fields,
            segments: info.segments,
            tail: None,
        });
    }

    ensure_custom_layout_spec(spec)?;
    ensure_layout_open_limits(spec)?;
    let snapshot = SnapshotFile::new(crate::primary_file::PrimaryFile::new(
        crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), path.as_ref())?,
        None,
    ))?;
    let file_len = snapshot.len();
    spec.read_limits.check_file_len(file_len)?;
    let header = match read_file_header(spec, &snapshot) {
        Ok(header) => header,
        Err(error) => {
            if let Some(tail) = layout_tail_info(&error, 0, file_len) {
                let file_header_len = spec
                    .layout
                    .file_header()
                    .map(file_header_len)
                    .transpose()?
                    .unwrap_or(0);
                return Ok(LayoutScanReport {
                    plan: spec.effective_layout(),
                    file_header_len,
                    file_header_fields: Vec::new(),
                    segments: Vec::new(),
                    tail: Some(tail),
                });
            }
            return Err(error);
        }
    };
    let (segments, tail) =
        scan_layout_segments_report(spec, &snapshot, header.len, header.index_bytes)?;
    Ok(LayoutScanReport {
        plan: spec.effective_layout(),
        file_header_len: header.len,
        file_header_fields: header.fields,
        segments,
        tail,
    })
}
