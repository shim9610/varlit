// `FormatSpec` construction and settings: `new`, the `with_*` setters and
// the read-limit and trust adjustments. Included by `format.rs`, whose module
// it shares.
impl FormatSpec {
    /// Version of the [`FormatSpec::computed_schema_hash`] algorithm.
    ///
    /// v2 (, pre-1.0 breaking change): hashes the field encoding
    /// ordinal in declaration order and folds in per-block endian,
    /// keyedness, and generated codec identity from
    /// [`FormatSpec::block_identities()`]. Values computed by v1 do not match
    /// v2 for any spec.
    ///
    /// v3 (, pre-1.0 breaking change): the generated block fingerprints
    /// folded in from [`FormatSpec::block_identities()`] now resolve every
    /// field's codec through [`crate::VarlitEncode::SCHEMA_ID`] instead of the
    /// field type's source spelling, so two custom nested codecs that spell
    /// their field type identically but emit different bytes no longer share
    /// a hash. Values computed by v1 or v2 do not match v3 for any spec.
    pub const SCHEMA_HASH_ALGORITHM_VERSION: u16 = 3;

    /// Builds a spec from its required parts. Everything else starts at its default (no commit
    /// policy, no compression, the varlit-native layout, no declared read limits) and is set with
    /// the `with_*` methods.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        magic: &'static [u8],
        version: u16,
        endian: Endian,
        schema_hash: u64,
        index_policy: IndexPolicy,
        integrity_policy: IntegrityPolicy,
        recovery_policy: RecoveryPolicy,
        manifest_policy: ManifestPolicy,
        blocks: &'static [BlockDescriptor],
    ) -> Self {
        Self {
            magic,
            version,
            endian,
            schema_hash,
            extension: None,
            index_policy,
            commit_policy: CommitPolicy::None,
            integrity_policy,
            liveness_policy: LivenessPolicy::None,
            header_slots: HeaderSlots::NONE,
            recovery_policy,
            manifest_policy,
            compression_policy: CompressionPolicy::None,
            block_compression: &[],
            block_residency: &[],
            blocks,
            matrix_dimensions: &[],
            matrix_commits: &[],
            matrix_blocks: &[],
            matrix_aux: &[],
            growing_matrix: None,
            ring_bytes: None,
            ring_growth_percent: Self::DEFAULT_RING_GROWTH_PERCENT,
            checkpoint_bytes: None,
            keyed_storage: None,
            ring_host: false,
            log_storage: LogStorage::Auto,
            hash_chain: None,
            block_identities: &[],
            layout: LayoutSpec::varlit_native(),
            read_limits: ReadLimits::MISSING,
            anchors: crate::AnchorPolicy::DEFAULT,
            device_flush: crate::DeviceFlush::Full,
            transaction_limit: TransactionLimit::DEFAULT,
            positional_rule: PositionalRule::Declared,
        }
    }

    /// Whether a declared block identity puts a variable block in a
    /// positional slot (see [`PositionalRule`]).
    pub(crate) const fn has_positional_undelimited_blocks(&self) -> bool {
        let mut index = 0;
        while index < self.block_identities.len() {
            if self.block_identities[index].has_positional_undelimited() {
                return true;
            }
            index += 1;
        }
        false
    }

    /// Whether a variable block in a positional slot is written and read
    /// without a length, as files of 0.13 and earlier do (see
    /// [`PositionalRule`]). The rule the file a handle opened records, or for
    /// a new file the one its format declares.
    #[inline]
    pub(crate) const fn legacy_positional(&self) -> bool {
        match self.positional_rule {
            PositionalRule::Unframed => true,
            PositionalRule::Framed => false,
            PositionalRule::Declared => !self.has_positional_undelimited_blocks(),
        }
    }

    /// This spec following the positional rule a file's container marker
    /// records.
    pub(crate) const fn with_legacy_positional(mut self, legacy: bool) -> Self {
        self.positional_rule = if legacy {
            PositionalRule::Unframed
        } else {
            PositionalRule::Framed
        };
        self
    }

    /// The spec a new file is created with: the declared positional rule
    /// resolved, so a handle does not look it up per record.
    pub(crate) const fn resolve_positional_rule_for_create(self) -> Self {
        let legacy = self.legacy_positional();
        self.with_legacy_positional(legacy)
    }

    /// The anchors files of this spec are created with: its policy, except
    /// that a matrix format has none. Matrix cells are addressed by
    /// arithmetic already, and records after the matrix region are found
    /// through the chunk directory, so anchors would buy nothing there; and
    /// without them an anchored file's anchors always count from the end of
    /// its header, which the header alone determines.
    pub const fn effective_anchors(&self) -> crate::AnchorPolicy {
        self.anchors
    }

    /// Sets the format version files of this spec record and opens require.
    /// A file written under another version does not open with the result.
    pub const fn with_version(mut self, version: u16) -> Self {
        self.version = version;
        self
    }

    /// Sets the byte order blocks are encoded in unless a block overrides
    /// it. Part of the schema hash: a file written in one order does not open
    /// with a spec declaring the other.
    pub const fn with_endian(mut self, endian: Endian) -> Self {
        self.endian = endian;
        self
    }

    /// Sets whether files this spec creates carry anchors.
    pub const fn with_anchors(mut self, anchors: crate::AnchorPolicy) -> Self {
        self.anchors = anchors;
        self
    }

    /// Sets the format's declared file extension; `None` declares none.
    pub const fn with_extension(mut self, extension: Option<&'static str>) -> Self {
        self.extension = extension;
        self
    }

    /// Reserves an editable fixed-size region in the file header.
    ///
    /// Changes the computed schema hash, because the region moves
    /// `append_log_start`; see [`HeaderSlots`] for why that is not avoidable.
    pub const fn with_header_slots(mut self, header_slots: HeaderSlots) -> Self {
        self.header_slots = header_slots;
        self
    }

    /// Pins [`FormatSpec::schema_hash()`] to `hash`; `0` disables the
    /// open-time comparison.
    pub const fn with_schema_hash(mut self, hash: u64) -> Self {
        self.schema_hash = hash;
        self
    }

    /// Pins [`FormatSpec::schema_hash()`] to the computed hash, opting this
    /// format into the open-time schema-hash equality check. Without this
    /// (or an explicit non-zero literal), `schema_hash` stays `0` and the
    /// comparison is disabled; see [`FormatSpec::schema_hash()`].
    pub fn with_computed_schema_hash(mut self) -> Self {
        self.schema_hash = self.computed_schema_hash();
        self
    }

    /// Attaches the per-block schema identities folded into
    /// [`FormatSpec::computed_schema_hash`]; see
    /// [`FormatSpec::block_identities()`]. Call before
    /// [`FormatSpec::with_computed_schema_hash`] so the pinned hash covers
    /// the identities.
    pub const fn with_block_identities(
        mut self,
        block_identities: &'static [BlockIdentity],
    ) -> Self {
        self.block_identities = block_identities;
        self
    }

    /// Sets the format's [`IndexPolicy`].
    pub const fn with_index_policy(mut self, index_policy: IndexPolicy) -> Self {
        self.index_policy = index_policy;
        self
    }

    /// Sets the format's [`CommitPolicy`]; the default is [`CommitPolicy::None`].
    pub const fn with_commit_policy(mut self, commit_policy: CommitPolicy) -> Self {
        self.commit_policy = commit_policy;
        self
    }

    /// See [`LivenessPolicy`]. Defaults to `None`, which is byte-identical
    /// to every file written before the policy existed.
    pub const fn with_liveness_policy(mut self, liveness_policy: LivenessPolicy) -> Self {
        self.liveness_policy = liveness_policy;
        self
    }

    /// Sets the format's [`IntegrityPolicy`].
    pub const fn with_integrity_policy(mut self, integrity_policy: IntegrityPolicy) -> Self {
        self.integrity_policy = integrity_policy;
        self
    }

    /// Sets the format's [`RecoveryPolicy`].
    pub const fn with_recovery_policy(mut self, recovery_policy: RecoveryPolicy) -> Self {
        self.recovery_policy = recovery_policy;
        self
    }

    /// Sets the format's [`ManifestPolicy`].
    pub const fn with_manifest_policy(mut self, manifest_policy: ManifestPolicy) -> Self {
        self.manifest_policy = manifest_policy;
        self
    }

    /// Sets the format's [`CompressionPolicy`]; the default is [`CompressionPolicy::None`].
    pub const fn with_compression_policy(mut self, compression_policy: CompressionPolicy) -> Self {
        self.compression_policy = compression_policy;
        self
    }

    /// Sets per-block compression: a block listed here uses its descriptor's settings instead of
    /// the format's [`CompressionPolicy`].
    pub const fn with_block_compression(
        mut self,
        block_compression: &'static [BlockCompressionDescriptor],
    ) -> Self {
        self.block_compression = block_compression;
        self
    }

    /// Declares which blocks are kept out of the resident index.
    pub const fn with_block_residency(
        mut self,
        block_residency: &'static [BlockResidencyDescriptor],
    ) -> Self {
        self.block_residency = block_residency;
        self
    }

    /// Whether records of `block_id` are mirrored in the resident index.
    pub fn block_is_resident(self, block_id: u32) -> bool {
        self.block_residency
            .iter()
            .find(|descriptor| descriptor.block_id == block_id)
            .is_none_or(|descriptor| descriptor.resident)
    }

    /// Declares the matrix dimension that grows past its declared extent.
    ///
    /// `rows_per_chunk` is the value `name` must be given at create. See
    /// [`GrowingMatrixDimension`].
    pub const fn with_growing_matrix_dimension(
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

    pub(crate) const fn with_optional_growing_matrix(
        mut self,
        growing: Option<GrowingMatrixDimension>,
    ) -> Self {
        self.growing_matrix = growing;
        self
    }

    /// The smallest write-ahead ring a file may declare
    /// ([`Self::with_ring_bytes`], `ring_bytes` in `varlit_format!`): its
    /// header page and room for a few frames. A smaller declared ring is
    /// rounded up to it when the file is created.
    pub const MIN_RING_BYTES: u64 = crate::matrix_tiles::wal::MIN_RING;

    /// The largest write-ahead ring a file may declare: a format constant,
    /// so a ring length read from a file is bounded without a declared
    /// limit. Each handle keeps an index of the ring's ranges sized by the
    /// ring, about a fifth of its bytes.
    pub const MAX_RING_BYTES: u64 = crate::matrix_tiles::wal::MAX_RING_BYTES;

    /// Reserves `bytes` of write-ahead ring in new files: the one ring that
    /// matrix blocks, keyed storage, or both publish through. A reader can
    /// keep a snapshot across as many publications as fit in it. A ring
    /// past [`Self::MAX_RING_BYTES`] fails the create, one past the declared
    /// record payload limit is refused by [`Self::validate`], and one under
    /// [`Self::MIN_RING_BYTES`] is rounded up.
    /// Unset, each kind keeps its default: with matrix blocks, room for two
    /// rewrites of every declared cell, from 256 KiB to 16 MiB (at least
    /// 2 MiB when keyed storage shares the ring); keyed storage alone, 2 MiB;
    /// either within the declared record payload limit.
    pub const fn with_ring_bytes(mut self, bytes: u64) -> Self {
        self.ring_bytes = Some(bytes);
        self
    }

    /// How large a write-ahead ring may grow by default: this percent of
    /// what the file holds.
    pub const DEFAULT_RING_GROWTH_PERCENT: u8 = 12;

    /// The most blocks of one format that may have a log region of their
    /// own ([`crate::BlockIdentity::with_own_log_region`]): a record offset
    /// names its region in three bits.
    pub const MAX_OWN_LOG_REGIONS: usize = 7;

    /// Lets the write-ahead ring grow to `percent` of what the file holds
    /// (0 to 100; 0 keeps it at its first record). A larger share puts
    /// publications in place in fewer, larger batches, at the cost of the
    /// disk the ring takes. [`Self::validate`] refuses a value above 100.
    pub const fn with_ring_growth_percent(mut self, percent: u8) -> Self {
        self.ring_growth_percent = percent;
        self
    }

    /// The share of the file the write-ahead ring may grow to, in percent:
    /// the declared value, or [`Self::DEFAULT_RING_GROWTH_PERCENT`].
    pub const fn ring_growth_percent(&self) -> u8 {
        self.ring_growth_percent
    }

    /// Bounds how much one automatic checkpoint puts in place: whole
    /// publications, oldest first, until they held `bytes` of the
    /// write-ahead ring. More when the next change needs more room.
    ///
    /// Unset, a checkpoint frees at least half of the ring, or all of it,
    /// so its pause grows with the ring, and the ring with the file (see
    /// [`Self::with_ring_growth_percent`]). A bound keeps the pause about
    /// the same whatever the file's size, at the cost of more checkpoints,
    /// two barriers each, and so of throughput
    /// ([benchmarks](https://github.com/shim9610/varlit/blob/main/docs/benchmarks.md#sim)).
    ///
    /// It does not bound [`VarlitFile::checkpoint`](crate::VarlitFile::checkpoint),
    /// which empties the ring, nor the checkpoint before a publication too
    /// large for the ring, which needs all of it. [`Self::validate`]
    /// refuses 0. The file does not record the setting: each writer applies
    /// its own. It has no effect in a format without a ring.
    pub const fn with_checkpoint_bytes(mut self, bytes: u64) -> Self {
        self.checkpoint_bytes = Some(bytes);
        self
    }

    /// The bound on what one automatic checkpoint puts in place
    /// ([`Self::with_checkpoint_bytes`]); `None` when unset.
    pub const fn checkpoint_bytes(&self) -> Option<u64> {
        self.checkpoint_bytes
    }

    /// The write-ahead ring size new files get, when declared; `None` for
    /// the default of the format's kind.
    pub const fn ring_bytes(&self) -> Option<u64> {
        self.ring_bytes
    }

    /// Stores keyed blocks in place (see [`KeyedStorage`]).
    pub const fn with_keyed_storage(mut self, storage: KeyedStorage) -> Self {
        self.keyed_storage = Some(storage);
        self
    }

    /// Declares where log records go (see [`LogStorage`]; the default is
    /// [`LogStorage::Auto`]). [`LogStorage::Region`] changes the computed
    /// schema hash; [`FormatSpec::validate`] refuses it with the
    /// policies a region does not hold. A format without matrix blocks or
    /// keyed storage gets a minimal write-ahead ring for the region. Set it before
    /// [`FormatSpec::with_computed_schema_hash`].
    pub const fn with_log_storage(mut self, storage: LogStorage) -> Self {
        self.log_storage = storage;
        self
    }

    /// Declares a hash chain over the format's log records (see
    /// [`crate::HashChain`]): every log block is covered unless its
    /// identity opts out ([`BlockIdentity::without_hash_chain`]), and so are
    /// tombstones, ops and metadata entries. Changes the computed schema
    /// hash; set it before [`FormatSpec::with_computed_schema_hash`].
    /// [`FormatSpec::validate`] refuses it without a pinned schema hash,
    /// without a commit point (a `transaction_marker` policy or
    /// `log_storage: region`), with header tails, and with an unknown
    /// function id.
    pub const fn with_hash_chain(mut self, chain: crate::HashChain) -> Self {
        self.hash_chain = Some(chain);
        self
    }

    /// Rows each chunk covers, or `None` when no dimension grows.
    pub fn growing_rows_per_chunk(self) -> Option<u64> {
        self.growing_matrix.map(|growing| growing.rows_per_chunk)
    }

    /// Whether any declared block opts out of residency.
    pub fn has_non_resident_blocks(self) -> bool {
        self.block_residency
            .iter()
            .any(|descriptor| !descriptor.resident)
    }

    /// Declares the format's matrix: its dimensions, its commit categories and its matrix blocks.
    pub const fn with_matrix_spec(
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

    /// Declares the matrix's auxiliary byte regions.
    pub const fn with_matrix_aux(mut self, aux: &'static [MatrixAuxDescriptor]) -> Self {
        self.matrix_aux = aux;
        self
    }

    /// Sets the physical layout; the default is [`LayoutSpec::varlit_native`].
    pub const fn with_layout(mut self, layout: LayoutSpec) -> Self {
        self.layout = layout;
        self
    }

    /// Sets whether durable syncs also flush the drive's write cache; see
    /// [`crate::DeviceFlush`]. Not part of the schema hash.
    pub const fn with_device_flush(mut self, device_flush: crate::DeviceFlush) -> Self {
        self.device_flush = device_flush;
        self
    }

    /// Sets how many bytes one transaction may hold before the writer
    /// commits it on its own; see [`TransactionLimit`]. Only formats with a
    /// transaction-marker commit policy have transactions to limit. Not part
    /// of the schema hash.
    pub const fn with_transaction_limit(mut self, limit: TransactionLimit) -> Self {
        self.transaction_limit = limit;
        self
    }

    /// Replaces the format's declared read limits with `read_limits`.
    pub const fn with_read_limits(mut self, read_limits: ReadLimits) -> Self {
        self.read_limits = read_limits.without_unbounded_opt_in();
        self
    }

    /// Sets optional format-level defaults. These are operational defaults,
    /// not wire-format or schema ceilings.
    pub const fn with_resource_defaults(self, limits: ResourceLimits) -> Self {
        self.with_read_limits(limits)
    }

    /// Resolves standard and format defaults, then overlays call-time policy.
    pub const fn with_resource_limits(mut self, limits: ResourceLimits) -> Self {
        self.read_limits = self.read_limits.resolve().overlay(limits);
        self
    }

    /// Resolves the format's limits against [`ReadLimits::STANDARD`], then tightens them with
    /// `read_limits`: for each limit set there, the smaller finite value is kept, and a finite
    /// value replaces an unbounded one. Limits unset in `read_limits` are left as they are.
    pub const fn tighten_read_limits(mut self, read_limits: ReadLimits) -> Self {
        self.read_limits = self.read_limits.resolve().tighten(read_limits);
        self
    }

    pub(crate) const fn authorize_trusted_read(mut self) -> Self {
        self.read_limits = self.read_limits.authorize_trusted_api();
        self
    }

    pub(crate) const fn ordinary_read(mut self) -> Self {
        self.read_limits = self.read_limits.resolve().without_unbounded_opt_in();
        self
    }

    pub(crate) const fn resolve_entrypoint(self) -> Self {
        if self.read_limits.is_trusted_api {
            self
        } else {
            self.ordinary_read()
        }
    }
}
