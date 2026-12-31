// Read access to every `FormatSpec` setting. The fields are crate-private so
// their layout can change without a breaking change; code outside the crate
// reads through these getters and sets through the `with_*` methods.
// Included by `format.rs`, whose module it shares.
//
// Three settings are read through methods defined with their setters:
// `ring_bytes()` (the declared ring), `ring_growth_percent()` (the share
// of the file the ring may grow to) and `checkpoint_bytes()` (the bound on
// one automatic checkpoint). Anchors are read through
// `effective_anchors()`.
impl FormatSpec {
    /// The magic bytes every file of this format starts with.
    pub const fn magic(&self) -> &'static [u8] {
        self.magic
    }

    /// The format version files of this format record.
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// The byte order blocks are encoded in unless a block overrides it.
    pub const fn endian(&self) -> Endian {
        self.endian
    }

    /// Declared schema hash compared against the value stored in a file's
    /// native header when the file is opened.
    ///
    /// Schema-hash comparison is opt-in: leaving this at `0` (the default)
    /// records the computed hash when files are created but **disables** the
    /// open-time equality check, so any schema-hash-bearing file of this
    /// format opens without a [`Error::SchemaHashMismatch`]. Pin a non-zero
    /// value (typically [`FormatSpec::computed_schema_hash`], via
    /// `schema_hash: computed;` in `varlit_format!` or
    /// [`FormatSpec::with_computed_schema_hash`]) to make mismatched schemas
    /// fail closed at open.
    pub const fn schema_hash(&self) -> u64 {
        self.schema_hash
    }

    /// The file extension this format declares, if any.
    pub const fn extension(&self) -> Option<&'static str> {
        self.extension
    }

    /// How opens find records and what a commit point appends; see [`IndexPolicy`].
    pub const fn index_policy(&self) -> IndexPolicy {
        self.index_policy
    }

    /// What marks a commit point in the file; see [`CommitPolicy`].
    pub const fn commit_policy(&self) -> CommitPolicy {
        self.commit_policy
    }

    /// Which checksums records and headers carry; see [`IntegrityPolicy`].
    pub const fn integrity_policy(&self) -> IntegrityPolicy {
        self.integrity_policy
    }

    /// Whether a record can be marked dead after it was written.
    pub const fn liveness_policy(&self) -> LivenessPolicy {
        self.liveness_policy
    }

    /// A fixed-size region of the file header that user blocks can be written
    /// into after the file exists. See [`HeaderSlots`].
    pub const fn header_slots(&self) -> HeaderSlots {
        self.header_slots
    }

    /// What an open does with a damaged tail; see [`RecoveryPolicy`].
    pub const fn recovery_policy(&self) -> RecoveryPolicy {
        self.recovery_policy
    }

    /// Whether the file carries a manifest; see [`ManifestPolicy`].
    pub const fn manifest_policy(&self) -> ManifestPolicy {
        self.manifest_policy
    }

    /// The format-wide compression policy; see [`CompressionPolicy`].
    pub const fn compression_policy(&self) -> CompressionPolicy {
        self.compression_policy
    }

    /// Per-block compression overrides, by block id.
    pub const fn block_compression(&self) -> &'static [BlockCompressionDescriptor] {
        self.block_compression
    }

    /// Blocks whose records stay out of the resident index; see
    /// [`BlockResidencyDescriptor`].
    pub const fn block_residency(&self) -> &'static [BlockResidencyDescriptor] {
        self.block_residency
    }

    /// The declared blocks.
    pub const fn blocks(&self) -> &'static [BlockDescriptor] {
        self.blocks
    }

    /// The declared matrix dimensions; empty for a format without matrix blocks.
    pub const fn matrix_dimensions(&self) -> &'static [MatrixDimensionDescriptor] {
        self.matrix_dimensions
    }

    /// The declared matrix commit categories.
    pub const fn matrix_commits(&self) -> &'static [MatrixCommitDescriptor] {
        self.matrix_commits
    }

    /// The declared matrix blocks.
    pub const fn matrix_blocks(&self) -> &'static [MatrixBlockDescriptor] {
        self.matrix_blocks
    }

    /// The declared matrix auxiliary regions.
    pub const fn matrix_aux(&self) -> &'static [MatrixAuxDescriptor] {
        self.matrix_aux
    }

    /// The dimension that grows past its declared extent, if any.
    pub const fn growing_matrix(&self) -> Option<GrowingMatrixDimension> {
        self.growing_matrix
    }

    /// Bounded keyed storage: keyed blocks are stored once per key in a
    /// record heap inside the file and updated in place, so the file follows
    /// its live data (see `docs/design/bounded-keyed-storage.md`). `None`:
    /// keyed records are appended to the log, as before.
    /// Keyed storage that only hosts the ring of a log-only format's log
    /// region is not reported.
    pub const fn keyed_storage(&self) -> Option<KeyedStorage> {
        if self.ring_host {
            return None;
        }
        self.keyed_storage
    }

    /// Where log records go: as declared, [`LogStorage::Auto`] unless the
    /// format says otherwise. The spec of an open handle names the form its
    /// file has: [`LogStorage::Linear`] or [`LogStorage::Region`].
    pub const fn log_storage(&self) -> LogStorage {
        self.log_storage
    }

    /// The declared hash chain, if any.
    pub const fn hash_chain(&self) -> Option<crate::HashChain> {
        self.hash_chain
    }

    /// Whether the hash chain covers records of `block_id`: a declared log
    /// block whose identity did not opt out, a tombstone, an op or a
    /// metadata entry. `false` when no chain is declared.
    pub fn block_in_hash_chain(&self, block_id: u32) -> bool {
        if self.hash_chain.is_none() {
            return false;
        }
        match block_id {
            crate::file::TOMBSTONE_BLOCK_ID
            | crate::file::OP_BLOCK_ID
            | crate::file::METADATA_BLOCK_ID => true,
            id if id >= 0xFFFF_FF00 => false,
            id => self
                .block_identities
                .iter()
                .find(|identity| identity.id() == id)
                .is_none_or(|identity| identity.in_hash_chain()),
        }
    }

    /// The log region `block_id`'s records go into in a file whose log is a
    /// region: 0 for the region every log block shares, `i` for the `i`-th
    /// block (in declaration order) that has one of its own
    /// ([`BlockIdentity::has_own_log_region`]). Tombstones, ops, metadata
    /// entries and every undeclared block id go to the shared region.
    pub fn log_region_of(&self, block_id: u32) -> u8 {
        if block_id >= crate::file::RESERVED_BLOCK_ID_START {
            return 0;
        }
        let mut index = 0u8;
        for identity in self.block_identities {
            if identity.has_own_log_region() {
                index = index.saturating_add(1);
                if identity.id() == block_id {
                    return index;
                }
            }
        }
        0
    }

    /// How many blocks declare a log region of their own.
    pub fn own_log_regions(&self) -> usize {
        self.block_identities
            .iter()
            .filter(|identity| identity.has_own_log_region())
            .count()
    }

    /// Whether keyed block `id` is stored in keyed storage: the format
    /// declares it ([`Self::keyed_storage`]) and the block's identity does
    /// not place the block in the append log ([`KeyedPlacement::Log`]).
    /// `false` for every block of a format without keyed storage. Keyedness
    /// is not checked: ask it of keyed blocks.
    pub const fn keyed_block_in_place(&self, id: u32) -> bool {
        // A ring host's keyed storage holds no blocks: a keyed block of a
        // log-only format stays a log block.
        if self.keyed_storage.is_none() || self.ring_host {
            return false;
        }
        let mut index = 0;
        while index < self.block_identities.len() {
            let identity = &self.block_identities[index];
            if identity.id() == id {
                return !matches!(identity.keyed_placement(), KeyedPlacement::Log);
            }
            index += 1;
        }
        true
    }

    /// Per-block schema identity of the implementations backing
    /// [`FormatSpec::blocks()`], as `(block_id, declared endian override,
    /// keyedness, generated schema fingerprint)` tuples.
    ///
    /// `varlit_format!` fills this from the registered block types so
    /// [`FormatSpec::computed_schema_hash`] covers the per-block encoding
    /// inputs that [`BlockDescriptor`] alone does not carry (endian override,
    /// keyedness, and the generated codec identity). Manual schemas use a
    /// static slice such as `&[MyBlock::IDENTITY]`. Every block used through
    /// typed APIs must have an entry; absent identities are rejected before
    /// encoding or decoding. Raw record access needs no Rust type contract.
    /// The fingerprint values themselves stay process-local: they are never
    /// compared against on-disk descriptors, only folded into the computed
    /// hash and checked by the in-process registration gate.
    ///
    /// Where an entry exists for a block id it is **authoritative** for that
    /// id's registration contract, including the endian override :
    /// typed registration rejects any [`crate::VarlitBlock`] implementation
    /// whose `ENDIAN`, resolved through [`FormatSpec::endian()`], disagrees with
    /// the entry's — a manual type can no longer request a block written
    /// big-endian through a little-endian implementation and read
    /// byte-swapped values. `None` in the endian position means "no override;
    /// inherit [`FormatSpec::endian()`]", which is how it is both hashed
    /// (as an explicit absence marker) and compared (after resolution).
    ///
    pub const fn block_identities(&self) -> &'static [BlockIdentity] {
        self.block_identities
    }

    /// The declared layout; [`Self::effective_layout`] resolves it into a plan.
    pub const fn layout(&self) -> LayoutSpec {
        self.layout
    }

    /// The read limits this spec carries: declared format defaults, or the
    /// limits a `*_with_limits` entry point resolved into it.
    pub const fn read_limits(&self) -> ReadLimits {
        self.read_limits
    }

    /// Whether a durable sync also flushes the drive's write cache. Runtime
    /// policy, not part of the schema; it matters only on Apple platforms.
    /// See [`crate::DeviceFlush`].
    pub const fn device_flush(&self) -> crate::DeviceFlush {
        self.device_flush
    }

    /// How many bytes one transaction may hold before the writer commits it
    /// on its own. See [`crate::TransactionLimit`].
    pub const fn transaction_limit(&self) -> crate::TransactionLimit {
        self.transaction_limit
    }
}
