// `FormatSpec` entry points: creating, opening, recovering and inspecting
// files of the format. Included by `format.rs`, whose module it shares.
impl FormatSpec {
    /// Starts a [`FormatSpecBuilder`].
    pub const fn builder() -> FormatSpecBuilder {
        FormatSpecBuilder::new()
    }

    /// Validates the format, then creates the file at `path`, truncating an existing one,
    /// and returns a read-write [`VarlitFile`].
    pub fn create<P: AsRef<Path>>(self, path: P) -> Result<VarlitFile> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitFile::create(self_, path)
    }

    /// As [`Self::create`], with `limits` applied through [`Self::tighten_read_limits`]: a limit
    /// can become stricter than the format declares, not looser.
    pub fn create_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<VarlitFile> {
        self.tighten_read_limits(limits).create(path)
    }

    /// As [`Self::create`], with `limits` applied through [`Self::with_resource_limits`]: each
    /// limit set in `limits` replaces the format's.
    pub fn create_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<VarlitFile> {
        self.with_resource_limits(limits).create(path)
    }

    /// As [`Self::create`], for trusted input: limit checks treat a limit the format leaves unset,
    /// or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared limits still
    /// apply.
    pub fn create_trusted_unbounded<P: AsRef<Path>>(self, path: P) -> Result<VarlitFile> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitFile::create(self_, path)
    }

    /// As [`Self::create`], returning a [`VarlitWriter`].
    pub fn create_writer<P: AsRef<Path>>(self, path: P) -> Result<VarlitWriter> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitWriter::create(self_, path)
    }

    /// As [`Self::create_writer`], with `limits` applied through [`Self::tighten_read_limits`]: a
    /// limit can become stricter than the format declares, not looser.
    pub fn create_writer_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<VarlitWriter> {
        self.tighten_read_limits(limits).create_writer(path)
    }

    /// As [`Self::create_writer`], with `limits` applied through [`Self::with_resource_limits`]:
    /// each limit set in `limits` replaces the format's.
    pub fn create_writer_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<VarlitWriter> {
        self.with_resource_limits(limits).create_writer(path)
    }

    /// As [`Self::create_writer`], for trusted input: limit checks treat a limit the format leaves
    /// unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared limits
    /// still apply.
    pub fn create_writer_trusted_unbounded<P: AsRef<Path>>(self, path: P) -> Result<VarlitWriter> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitWriter::create(self_, path)
    }

    /// As [`Self::create`], for a format with matrix blocks: `dims` gives the extent of each
    /// declared matrix dimension. A missing dimension is [`Error::MatrixDimensionMissing`]. A
    /// format without matrix blocks is created as by [`Self::create`].
    pub fn create_with_dims<P: AsRef<Path>>(
        self,
        path: P,
        dims: MatrixDimensions,
    ) -> Result<VarlitFile> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitFile::create_with_dims(self_, path, dims)
    }

    /// As [`Self::create_with_dims`], with `limits` applied through [`Self::tighten_read_limits`]:
    /// a limit can become stricter than the format declares, not looser.
    pub fn create_with_dims_and_limits<P: AsRef<Path>>(
        self,
        path: P,
        dims: MatrixDimensions,
        limits: ReadLimits,
    ) -> Result<VarlitFile> {
        self.tighten_read_limits(limits)
            .create_with_dims(path, dims)
    }

    /// As [`Self::create_with_dims`], with `limits` applied through [`Self::with_resource_limits`]:
    /// each limit set in `limits` replaces the format's.
    pub fn create_with_dims_and_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        dims: MatrixDimensions,
        limits: ResourceLimits,
    ) -> Result<VarlitFile> {
        self.with_resource_limits(limits)
            .create_with_dims(path, dims)
    }

    /// As [`Self::create_with_dims`], for trusted input: limit checks treat a limit the format
    /// leaves unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared
    /// limits still apply.
    pub fn create_with_dims_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
        dims: MatrixDimensions,
    ) -> Result<VarlitFile> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitFile::create_with_dims(self_, path, dims)
    }

    /// As [`Self::create_with_dims`], returning a [`VarlitWriter`].
    pub fn create_writer_with_dims<P: AsRef<Path>>(
        self,
        path: P,
        dims: MatrixDimensions,
    ) -> Result<VarlitWriter> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitWriter::create_with_dims(self_, path, dims)
    }

    /// As [`Self::create_writer_with_dims`], with `limits` applied through
    /// [`Self::tighten_read_limits`]: a limit can become stricter than the format declares, not
    /// looser.
    pub fn create_writer_with_dims_and_limits<P: AsRef<Path>>(
        self,
        path: P,
        dims: MatrixDimensions,
        limits: ReadLimits,
    ) -> Result<VarlitWriter> {
        self.tighten_read_limits(limits)
            .create_writer_with_dims(path, dims)
    }

    /// As [`Self::create_writer_with_dims`], with `limits` applied through
    /// [`Self::with_resource_limits`]: each limit set in `limits` replaces the format's.
    pub fn create_writer_with_dims_and_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        dims: MatrixDimensions,
        limits: ResourceLimits,
    ) -> Result<VarlitWriter> {
        self.with_resource_limits(limits)
            .create_writer_with_dims(path, dims)
    }

    /// As [`Self::create_writer_with_dims`], for trusted input: limit checks treat a limit the
    /// format leaves unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite
    /// declared limits still apply.
    pub fn create_writer_with_dims_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
        dims: MatrixDimensions,
    ) -> Result<VarlitWriter> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitWriter::create_with_dims(self_, path, dims)
    }

    /// Validates the format, then opens the existing file at `path` for reading and
    /// writing. A writer lock held for the file is refused with
    /// [`Error::WriterLockHeld`](crate::Error::WriterLockHeld).
    pub fn open<P: AsRef<Path>>(self, path: P) -> Result<VarlitFile> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitFile::open(self_, path)
    }

    /// As [`Self::open`], with `limits` applied through [`Self::tighten_read_limits`]: a limit can
    /// become stricter than the format declares, not looser.
    pub fn open_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<VarlitFile> {
        self.tighten_read_limits(limits).open(path)
    }

    /// As [`Self::open`], with `limits` applied through [`Self::with_resource_limits`]: each limit
    /// set in `limits` replaces the format's.
    pub fn open_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<VarlitFile> {
        self.with_resource_limits(limits).open(path)
    }

    /// As [`Self::open`], for trusted input: limit checks treat a limit the format leaves unset, or
    /// declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared limits still
    /// apply.
    pub fn open_trusted_unbounded<P: AsRef<Path>>(self, path: P) -> Result<VarlitFile> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitFile::open(self_, path)
    }

    /// As [`Self::open`], returning a [`VarlitWriter`].
    pub fn open_writer<P: AsRef<Path>>(self, path: P) -> Result<VarlitWriter> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitWriter::open(self_, path)
    }

    /// As [`Self::open_writer`], with `limits` applied through [`Self::tighten_read_limits`]: a
    /// limit can become stricter than the format declares, not looser.
    pub fn open_writer_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<VarlitWriter> {
        self.tighten_read_limits(limits).open_writer(path)
    }

    /// As [`Self::open_writer`], with `limits` applied through [`Self::with_resource_limits`]: each
    /// limit set in `limits` replaces the format's.
    pub fn open_writer_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<VarlitWriter> {
        self.with_resource_limits(limits).open_writer(path)
    }

    /// As [`Self::open_writer`], for trusted input: limit checks treat a limit the format leaves
    /// unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared limits
    /// still apply.
    pub fn open_writer_trusted_unbounded<P: AsRef<Path>>(self, path: P) -> Result<VarlitWriter> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitWriter::open(self_, path)
    }

    /// As [`Self::open`], except that an existing writer lock is handled as `policy` says (see
    /// [`WriterLockBreakPolicy`]) instead of always being refused.
    pub fn open_with_lock_policy<P: AsRef<Path>>(
        self,
        path: P,
        policy: WriterLockBreakPolicy,
    ) -> Result<VarlitFile> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitFile::open_with_lock_policy(self_, path, policy)
    }

    /// As [`Self::open_with_lock_policy`], returning a [`VarlitWriter`].
    pub fn open_writer_with_lock_policy<P: AsRef<Path>>(
        self,
        path: P,
        policy: WriterLockBreakPolicy,
    ) -> Result<VarlitWriter> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitWriter::open_with_lock_policy(self_, path, policy)
    }

    /// Clears a stale writer lock without opening or scanning the data file.
    pub fn clear_stale_writer_lock<P: AsRef<Path>>(
        self,
        path: P,
        policy: WriterLockBreakPolicy,
    ) -> Result<()> {
        self.validate()?;
        crate::clear_stale_writer_lock(path, policy)
    }

    /// Validates the format, then opens the file at `path` read-only as a [`VarlitFile`].
    pub fn open_readonly<P: AsRef<Path>>(self, path: P) -> Result<VarlitFile> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitFile::open_readonly(self_, path)
    }

    /// As [`Self::open_readonly`], with `limits` applied through [`Self::tighten_read_limits`]: a
    /// limit can become stricter than the format declares, not looser.
    pub fn open_readonly_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<VarlitFile> {
        self.tighten_read_limits(limits).open_readonly(path)
    }

    /// As [`Self::open_readonly`], with `limits` applied through [`Self::with_resource_limits`]:
    /// each limit set in `limits` replaces the format's.
    pub fn open_readonly_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<VarlitFile> {
        self.with_resource_limits(limits).open_readonly(path)
    }

    /// As [`Self::open_readonly`], for trusted input: limit checks treat a limit the format leaves
    /// unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared limits
    /// still apply.
    pub fn open_readonly_trusted_unbounded<P: AsRef<Path>>(self, path: P) -> Result<VarlitFile> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitFile::open_readonly(self_, path)
    }

    /// Validates the format, then opens the file at `path` read-only as a
    /// [`VarlitReader`].
    pub fn open_reader<P: AsRef<Path>>(self, path: P) -> Result<VarlitReader> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitReader::open(self_, path)
    }

    /// As [`Self::open_reader`], with `limits` applied through [`Self::tighten_read_limits`]: a
    /// limit can become stricter than the format declares, not looser.
    pub fn open_reader_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<VarlitReader> {
        self.tighten_read_limits(limits).open_reader(path)
    }

    /// As [`Self::open_reader`], with `limits` applied through [`Self::with_resource_limits`]: each
    /// limit set in `limits` replaces the format's.
    pub fn open_reader_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<VarlitReader> {
        self.with_resource_limits(limits).open_reader(path)
    }

    /// As [`Self::open_reader`], for trusted input: limit checks treat a limit the format leaves
    /// unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared limits
    /// still apply.
    pub fn open_reader_trusted_unbounded<P: AsRef<Path>>(self, path: P) -> Result<VarlitReader> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitReader::open(self_, path)
    }

    /// Validates the format, then opens the file at `path` for reading and writing
    /// through the recovery open. See [`VarlitFile::open_recover_with_report`] for the
    /// variant that also returns what recovery did.
    pub fn open_recover<P: AsRef<Path>>(self, path: P) -> Result<VarlitFile> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitFile::open_recover(self_, path)
    }

    /// As [`Self::open_recover`], with `limits` applied through [`Self::tighten_read_limits`]: a
    /// limit can become stricter than the format declares, not looser.
    pub fn open_recover_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<VarlitFile> {
        self.tighten_read_limits(limits).open_recover(path)
    }

    /// As [`Self::open_recover`], with `limits` applied through [`Self::with_resource_limits`]:
    /// each limit set in `limits` replaces the format's.
    pub fn open_recover_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<VarlitFile> {
        self.with_resource_limits(limits).open_recover(path)
    }

    /// As [`Self::open_recover`], for trusted input: limit checks treat a limit the format leaves
    /// unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared limits
    /// still apply.
    pub fn open_recover_trusted_unbounded<P: AsRef<Path>>(self, path: P) -> Result<VarlitFile> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitFile::open_recover(self_, path)
    }

    /// As [`Self::open_recover`], returning a [`VarlitWriter`].
    pub fn open_recover_writer<P: AsRef<Path>>(self, path: P) -> Result<VarlitWriter> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitWriter::open_recover(self_, path)
    }

    /// As [`Self::open_recover_writer`], with `limits` applied through
    /// [`Self::tighten_read_limits`]: a limit can become stricter than the format declares, not
    /// looser.
    pub fn open_recover_writer_with_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<VarlitWriter> {
        self.tighten_read_limits(limits).open_recover_writer(path)
    }

    /// As [`Self::open_recover_writer`], with `limits` applied through
    /// [`Self::with_resource_limits`]: each limit set in `limits` replaces the format's.
    pub fn open_recover_writer_with_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<VarlitWriter> {
        self.with_resource_limits(limits).open_recover_writer(path)
    }

    /// As [`Self::open_recover_writer`], for trusted input: limit checks treat a limit the format
    /// leaves unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite declared
    /// limits still apply.
    pub fn open_recover_writer_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<VarlitWriter> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitWriter::open_recover(self_, path)
    }

    /// As [`Self::open_recover`], also returning the [`RecoveryReport`](crate::RecoveryReport) of
    /// what recovery did.
    pub fn open_recover_with_report<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<(VarlitFile, crate::RecoveryReport)> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitFile::open_recover_with_report(self_, path)
    }

    /// As [`Self::open_recover_with_report`], with `limits` applied through
    /// [`Self::tighten_read_limits`]: a limit can become stricter than the format declares, not
    /// looser.
    pub fn open_recover_with_report_and_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<(VarlitFile, crate::RecoveryReport)> {
        self.tighten_read_limits(limits)
            .open_recover_with_report(path)
    }

    /// As [`Self::open_recover_with_report`], with `limits` applied through
    /// [`Self::with_resource_limits`]: each limit set in `limits` replaces the format's.
    pub fn open_recover_with_report_and_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<(VarlitFile, crate::RecoveryReport)> {
        self.with_resource_limits(limits)
            .open_recover_with_report(path)
    }

    /// As [`Self::open_recover_with_report`], for trusted input: limit checks treat a limit the
    /// format leaves unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite
    /// declared limits still apply.
    pub fn open_recover_with_report_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<(VarlitFile, crate::RecoveryReport)> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitFile::open_recover_with_report(self_, path)
    }

    /// As [`Self::open_recover_with_report`], returning a [`VarlitWriter`].
    pub fn open_recover_writer_with_report<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<(VarlitWriter, crate::RecoveryReport)> {
        let self_ = self.ordinary_read();
        self_.validate()?;
        VarlitWriter::open_recover_with_report(self_, path)
    }

    /// As [`Self::open_recover_writer_with_report`], with `limits` applied through
    /// [`Self::tighten_read_limits`]: a limit can become stricter than the format declares, not
    /// looser.
    pub fn open_recover_writer_with_report_and_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ReadLimits,
    ) -> Result<(VarlitWriter, crate::RecoveryReport)> {
        self.tighten_read_limits(limits)
            .open_recover_writer_with_report(path)
    }

    /// As [`Self::open_recover_writer_with_report`], with `limits` applied through
    /// [`Self::with_resource_limits`]: each limit set in `limits` replaces the format's.
    pub fn open_recover_writer_with_report_and_resource_limits<P: AsRef<Path>>(
        self,
        path: P,
        limits: ResourceLimits,
    ) -> Result<(VarlitWriter, crate::RecoveryReport)> {
        self.with_resource_limits(limits)
            .open_recover_writer_with_report(path)
    }

    /// As [`Self::open_recover_writer_with_report`], for trusted input: limit checks treat a limit
    /// the format leaves unset, or declares as [`ReadLimit::TrustedUnbounded`], as no limit. Finite
    /// declared limits still apply.
    pub fn open_recover_writer_with_report_trusted_unbounded<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<(VarlitWriter, crate::RecoveryReport)> {
        let self_ = self.authorize_trusted_read();
        self_.validate()?;
        VarlitWriter::open_recover_with_report(self_, path)
    }

    /// Validates the format, then reads the writer lock marker of the file at `path`. See
    /// [`VarlitFile::inspect_writer_lock`].
    pub fn inspect_writer_lock<P: AsRef<Path>>(self, path: P) -> Result<Option<WriterLockInfo>> {
        self.validate()?;
        VarlitFile::inspect_writer_lock(path)
    }

    /// Reports on the declaration without touching a file. See [`crate::diagnose_spec`].
    pub fn diagnostics(self) -> crate::FormatDiagnostics {
        crate::diagnose_spec(self)
    }

    /// Reports on the declaration and on the file at `path`, opened read-only. See
    /// [`crate::diagnose_file`].
    pub fn diagnose_file<P: AsRef<Path>>(self, path: P) -> crate::FormatDiagnostics {
        crate::diagnose_file(self, path)
    }

    /// Starts an end-to-end self-test that will create a new file at `path`. See
    /// [`crate::FormatSelfTest`].
    pub fn self_test<P: AsRef<Path>>(self, path: P) -> crate::FormatSelfTest {
        crate::FormatSelfTest::new(self, path)
    }

    /// The descriptor of the registered block with this id, if the format has one.
    pub fn block(self, id: u32) -> Option<BlockDescriptor> {
        self.blocks.iter().copied().find(|block| block.id == id)
    }

    /// The resolved physical layout. Unstable introspection: [`LayoutPlan`]
    /// follows the implementation and may change in any release.
    #[doc(hidden)]
    pub fn effective_layout(&self) -> LayoutPlan {
        if self.layout.is_varlit_native_default() {
            native_layout_plan(*self)
        } else {
            layout_spec_to_plan(self.layout)
        }
    }
}
