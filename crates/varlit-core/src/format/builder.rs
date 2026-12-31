// The `FormatSpecBuilder` setters and `build`. Included by `format.rs`, whose
// module it shares.
impl FormatSpecBuilder {
    /// Creates a builder with no magic, version 1, little-endian byte order, schema hash 0, no
    /// blocks, and the default of every policy. [`Self::build`] requires a magic.
    pub const fn new() -> Self {
        Self {
            magic: None,
            version: 1,
            endian: Endian::Little,
            schema_hash: 0,
            extension: None,
            index_policy: IndexPolicy::ScanOnOpen,
            commit_policy: CommitPolicy::None,
            integrity_policy: IntegrityPolicy::None,
            liveness_policy: LivenessPolicy::None,
            header_slots: HeaderSlots::NONE,
            recovery_policy: RecoveryPolicy::Strict,
            manifest_policy: ManifestPolicy::None,
            compression_policy: CompressionPolicy::None,
            block_compression: &[],
            block_residency: &[],
            blocks: &[],
            matrix_dimensions: &[],
            matrix_commits: &[],
            matrix_blocks: &[],
            matrix_aux: &[],
            growing_matrix: None,
            ring_bytes: None,
            ring_growth_percent: FormatSpec::DEFAULT_RING_GROWTH_PERCENT,
            checkpoint_bytes: None,
            keyed_storage: None,
            block_identities: &[],
            layout: LayoutSpec::varlit_native(),
            read_limits: ReadLimits::MISSING,
            anchors: crate::AnchorPolicy::DEFAULT,
            device_flush: crate::DeviceFlush::Full,
            transaction_limit: TransactionLimit::DEFAULT,
        }
    }

    /// Sets the magic bytes of the format. Required.
    pub const fn magic(mut self, magic: &'static [u8]) -> Self {
        self.magic = Some(magic);
        self
    }

    /// Sets the format version. The default is 1.
    pub const fn version(mut self, version: u16) -> Self {
        self.version = version;
        self
    }

    /// Sets the byte order. The default is little-endian.
    pub const fn endian(mut self, endian: Endian) -> Self {
        self.endian = endian;
        self
    }

    /// Sets the declared schema hash. The default is 0.
    pub const fn schema_hash(mut self, schema_hash: u64) -> Self {
        self.schema_hash = schema_hash;
        self
    }

    /// Sets the file extension of the format, or none.
    pub const fn extension(mut self, extension: Option<&'static str>) -> Self {
        self.extension = extension;
        self
    }

    /// Sets the index policy. The default is [`IndexPolicy::ScanOnOpen`].
    pub const fn index_policy(mut self, index_policy: IndexPolicy) -> Self {
        self.index_policy = index_policy;
        self
    }

    /// Sets the commit policy. The default is [`CommitPolicy::None`].
    pub const fn commit_policy(mut self, commit_policy: CommitPolicy) -> Self {
        self.commit_policy = commit_policy;
        self
    }

    /// Reserves an editable fixed-size region in the file header.
    pub const fn header_slots(mut self, header_slots: HeaderSlots) -> Self {
        self.header_slots = header_slots;
        self
    }

    /// Sets the liveness policy. The default is [`LivenessPolicy::None`].
    pub const fn liveness_policy(mut self, liveness_policy: LivenessPolicy) -> Self {
        self.liveness_policy = liveness_policy;
        self
    }

    /// Sets the integrity policy. The default is [`IntegrityPolicy::None`].
    pub const fn integrity_policy(mut self, integrity_policy: IntegrityPolicy) -> Self {
        self.integrity_policy = integrity_policy;
        self
    }

    /// Sets the recovery policy. The default is [`RecoveryPolicy::Strict`].
    pub const fn recovery_policy(mut self, recovery_policy: RecoveryPolicy) -> Self {
        self.recovery_policy = recovery_policy;
        self
    }

    /// Sets the manifest policy. The default is [`ManifestPolicy::None`].
    pub const fn manifest_policy(mut self, manifest_policy: ManifestPolicy) -> Self {
        self.manifest_policy = manifest_policy;
        self
    }

    /// Sets the compression policy. The default is [`CompressionPolicy::None`].
    pub const fn compression_policy(mut self, compression_policy: CompressionPolicy) -> Self {
        self.compression_policy = compression_policy;
        self
    }

    /// Sets the per-block compression descriptors. The default is none.
    pub const fn block_compression(
        mut self,
        block_compression: &'static [BlockCompressionDescriptor],
    ) -> Self {
        self.block_compression = block_compression;
        self
    }

    /// Sets the per-block residency descriptors. The default is none.
    pub const fn block_residency(
        mut self,
        block_residency: &'static [BlockResidencyDescriptor],
    ) -> Self {
        self.block_residency = block_residency;
        self
    }

    /// Sets the block descriptors of the format. The default is none.
    pub const fn blocks(mut self, blocks: &'static [BlockDescriptor]) -> Self {
        self.blocks = blocks;
        self
    }

    /// Sets the matrix dimensions, commit descriptors and matrix blocks. The default is none of
    /// each.
    pub const fn matrix_spec(
        mut self,
        dimensions: &'static [MatrixDimensionDescriptor],
        commits: &'static [MatrixCommitDescriptor],
        blocks: &'static [MatrixBlockDescriptor],
    ) -> Self {
        self.matrix_dimensions = dimensions;
        self.matrix_commits = commits;
        self.matrix_blocks = blocks;
        self
    }

    /// Sets the matrix auxiliary region descriptors. The default is none.
    pub const fn matrix_aux(mut self, aux: &'static [MatrixAuxDescriptor]) -> Self {
        self.matrix_aux = aux;
        self
    }

    /// See [`FormatSpec::block_identities()`].
    pub const fn block_identities(mut self, block_identities: &'static [BlockIdentity]) -> Self {
        self.block_identities = block_identities;
        self
    }

    /// Declares the matrix dimension `name` as growing, in chunks of `rows_per_chunk` rows.
    pub const fn growing_matrix_dimension(
        mut self,
        name: &'static str,
        rows_per_chunk: u64,
    ) -> Self {
        self.growing_matrix = Some(GrowingMatrixDimension {
            name,
            rows_per_chunk,
        });
        self
    }

    /// See [`FormatSpec::with_ring_bytes`].
    pub const fn ring_bytes(mut self, bytes: u64) -> Self {
        self.ring_bytes = Some(bytes);
        self
    }

    /// See [`FormatSpec::with_ring_growth_percent`].
    pub const fn ring_growth_percent(mut self, percent: u8) -> Self {
        self.ring_growth_percent = percent;
        self
    }

    /// See [`FormatSpec::with_checkpoint_bytes`].
    pub const fn checkpoint_bytes(mut self, bytes: u64) -> Self {
        self.checkpoint_bytes = Some(bytes);
        self
    }

    /// See [`FormatSpec::with_keyed_storage`].
    pub const fn keyed_storage(mut self, storage: KeyedStorage) -> Self {
        self.keyed_storage = Some(storage);
        self
    }

    /// See [`FormatSpec::with_anchors`].
    pub const fn anchors(mut self, anchors: crate::AnchorPolicy) -> Self {
        self.anchors = anchors;
        self
    }

    /// See [`FormatSpec::with_device_flush`].
    pub const fn device_flush(mut self, device_flush: crate::DeviceFlush) -> Self {
        self.device_flush = device_flush;
        self
    }

    /// See [`FormatSpec::with_transaction_limit`].
    pub const fn transaction_limit(mut self, limit: TransactionLimit) -> Self {
        self.transaction_limit = limit;
        self
    }

    /// Sets the physical layout. The default is [`LayoutSpec::varlit_native`].
    pub const fn layout(mut self, layout: LayoutSpec) -> Self {
        self.layout = layout;
        self
    }

    /// Sets the resource limits. The default is [`ReadLimits::MISSING`].
    pub const fn read_limits(mut self, read_limits: ReadLimits) -> Self {
        self.read_limits = read_limits;
        self
    }

    /// Builds the format and validates it.
    ///
    /// Fails with [`Error::InvalidFormatSpec`] when no magic was set, and with the error of
    /// [`FormatSpec::validate`] when the settings are not a valid format.
    pub fn build(self) -> Result<FormatSpec> {
        let magic = self
            .magic
            .ok_or(Error::InvalidFormatSpec("missing magic"))?;
        let spec = FormatSpec::new(
            magic,
            self.version,
            self.endian,
            self.schema_hash,
            self.index_policy,
            self.integrity_policy,
            self.recovery_policy,
            self.manifest_policy,
            self.blocks,
        )
        .with_extension(self.extension)
        .with_commit_policy(self.commit_policy)
        // Both of these were settable on the builder and dropped here, so a
        // caller who reached for `FormatSpec::builder().liveness_policy(..)`
        // silently got `None`. Found while wiring `header_slots`, which the
        // same omission would have made inert the same way.
        .with_liveness_policy(self.liveness_policy)
        .with_header_slots(self.header_slots)
        .with_compression_policy(self.compression_policy)
        .with_block_compression(self.block_compression)
        .with_block_residency(self.block_residency)
        .with_matrix_spec(
            self.matrix_dimensions,
            self.matrix_commits,
            self.matrix_blocks,
        )
        .with_matrix_aux(self.matrix_aux)
        .with_optional_growing_matrix(self.growing_matrix)
        .with_block_identities(self.block_identities)
        .with_layout(self.layout)
        .with_read_limits(self.read_limits)
        .with_ring_growth_percent(self.ring_growth_percent)
        .with_anchors(self.anchors)
        .with_device_flush(self.device_flush)
        .with_transaction_limit(self.transaction_limit);
        let spec = match self.ring_bytes {
            Some(bytes) => spec.with_ring_bytes(bytes),
            None => spec,
        };
        let spec = match self.checkpoint_bytes {
            Some(bytes) => spec.with_checkpoint_bytes(bytes),
            None => spec,
        };
        let spec = match self.keyed_storage {
            Some(storage) => spec.with_keyed_storage(storage),
            None => spec,
        };
        spec.validate()?;
        Ok(spec)
    }
}
