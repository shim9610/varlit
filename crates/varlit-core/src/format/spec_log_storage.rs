// `LogStorage::Auto`: which form of the log a file of the format has. A
// new file gets a region where the format can hold one; an existing file
// opens in the form its schema hash names. Included by `format.rs`, whose
// module it shares.
impl FormatSpec {
    /// Whether a new file of this format gets a log region by default
    /// ([`LogStorage::Auto`]): the format declares no other form, has at
    /// least one block whose records go to the log, pins its schema hash to the
    /// computed one (`schema_hash: computed`), and declares no policy a
    /// region refuses (see [`FormatSpec::validate`]). A format with neither
    /// matrix blocks nor keyed storage (a log-only format) qualifies too:
    /// its file gets a minimal write-ahead ring for the region. Every other
    /// format keeps the append log, as an explicit [`LogStorage::Linear`]
    /// does.
    pub fn log_region_by_default(&self) -> bool {
        self.log_region_declarable()
            // A log-only format's minimal ring is one record: a record
            // payload limit below it keeps the append log.
            && self
                .with_log_storage(LogStorage::Region)
                .with_ring_host()
                .validate_ring_fits()
                .is_ok()
    }

    /// The part of [`Self::log_region_by_default`] that depends on the
    /// declared format alone, not on its limits: what an open resolves a
    /// file's form by, since the file's ring is already there to read.
    fn log_region_declarable(&self) -> bool {
        matches!(self.log_storage, LogStorage::Auto)
            && self.has_log_blocks()
            && self.hashed_recovery_policy().is_some()
            && self
                .with_log_storage(LogStorage::Region)
                .validate_log_storage()
                .is_ok()
    }

    /// Whether some declared block's records go to the log: a block that is
    /// neither a matrix block nor a keyed block kept in keyed storage.
    fn has_log_blocks(&self) -> bool {
        self.blocks.iter().any(|block| {
            let matrix = self
                .matrix_blocks
                .iter()
                .any(|matrix| matrix.block_id == block.id);
            let keyed = self
                .block_identities
                .iter()
                .find(|identity| identity.id() == block.id)
                .is_some_and(|identity| identity.is_keyed());
            !matrix && !(keyed && self.keyed_block_in_place(block.id))
        })
    }

    /// Whether the write-ahead ring of a file with an append log says how much
    /// of that log is acknowledged. The format has a ring and no block whose
    /// records go to the log, and appends no record of its own beside
    /// storage: only an application's metadata, tombstones and operations
    /// can, and a sync that covers one records the file's length in the ring
    /// first (`VarlitFile::cover_log_records`).
    pub(crate) fn ring_bounds_the_log(&self) -> bool {
        (self.keyed_storage.is_some() || self.has_matrix_blocks())
            && !matches!(self.log_storage, LogStorage::Region)
            && !self.has_log_blocks()
            && self
                .with_log_storage(LogStorage::Region)
                .validate_log_storage()
                .is_ok()
    }

    /// The recovery policy the pinned schema hash was computed with: the
    /// declared one, which [`FormatSpec::with_recovery_policy`] replaces for
    /// one handle without changing the hash that names the format. `None`
    /// when no policy gives the pinned hash.
    fn hashed_recovery_policy(&self) -> Option<RecoveryPolicy> {
        if self.schema_hash == 0 {
            return None;
        }
        [
            self.recovery_policy,
            RecoveryPolicy::Strict,
            RecoveryPolicy::TruncateTail,
            RecoveryPolicy::MarkTail,
        ]
        .into_iter()
        .find(|&policy| {
            self.with_recovery_policy(policy).computed_schema_hash() == self.schema_hash
        })
    }

    /// What [`FormatSpec::computed_schema_hash`] gives for the declared
    /// format, whatever recovery policy this handle opens with: the pinned
    /// hash when one policy gives it, else the hash of the spec as it is.
    pub(crate) fn declared_schema_hash(&self) -> u64 {
        match self.hashed_recovery_policy() {
            Some(_) => self.schema_hash,
            None => self.computed_schema_hash(),
        }
    }

    /// This format with a log region, and the schema hash that names it: the
    /// declared format's, whatever recovery policy this handle opens with.
    fn with_default_log_region(self) -> Self {
        let policy = self.recovery_policy;
        self.with_recovery_policy(self.hashed_recovery_policy().unwrap_or(policy))
            .with_log_storage(LogStorage::Region)
            .with_computed_schema_hash()
            .with_recovery_policy(policy)
            .with_ring_host()
    }

    /// A log-only format with a log region, as a file of it is created and
    /// opened: keyed storage that holds no keyed block hosts the ring that
    /// publishes the region, with the smallest ring unless the format
    /// declares one ([`FormatSpec::MIN_RING_BYTES`]). The schema hash does
    /// not change, and [`FormatSpec::keyed_storage`] still answers `None`.
    /// Any other spec is returned as it is.
    pub(crate) fn with_ring_host(mut self) -> Self {
        if !matches!(self.log_storage, LogStorage::Region)
            || self.keyed_storage.is_some()
            || self.has_matrix_blocks()
        {
            return self;
        }
        self.keyed_storage = Some(KeyedStorage::IN_PLACE);
        self.ring_host = true;
        if self.ring_bytes.is_none() {
            self.ring_bytes = Some(Self::MIN_RING_BYTES);
        }
        self
    }

    /// The spec a new file is created with: [`LogStorage::Auto`] resolved
    /// to a region or to the append log. Any other declaration is kept.
    pub(crate) fn resolve_log_storage_for_create(self) -> Self {
        match self.log_storage {
            LogStorage::Auto if self.log_region_by_default() => self.with_default_log_region(),
            LogStorage::Auto => self.with_log_storage(LogStorage::Linear),
            _ => self.with_ring_host(),
        }
    }

    /// The spec an existing file at `path` is opened with:
    /// [`LogStorage::Auto`] resolved to the form the file was written in.
    /// The schema hash in the file's header names it, since a region folds
    /// a marker into the hash. A file whose header cannot be read, or that
    /// carries neither hash, resolves to the append log, and the open that
    /// follows refuses it as it always did. Any other declaration is kept.
    pub(crate) fn resolve_log_storage_for_open(self, path: &std::path::Path) -> Self {
        if !matches!(self.log_storage, LogStorage::Auto) {
            return self.with_ring_host();
        }
        let linear = self.with_log_storage(LogStorage::Linear);
        if !self.log_region_declarable() {
            return linear;
        }
        let region = self.with_default_log_region();
        let carried = std::fs::File::open(path)
            .map_err(Error::from)
            .and_then(|mut file| crate::native_layout::read_native_file_header(&mut file, linear))
            .map(|header| header.schema_hash);
        match carried {
            Ok(hash) if hash == region.schema_hash => region,
            _ => linear,
        }
    }

    /// `expected`, a format as declared, resolved the way `opened`, the spec
    /// of a handle opened with it, was: a declared [`LogStorage::Auto`]
    /// takes the opened form and the hash that goes with it. Generated
    /// typed handles compare the two through this.
    #[doc(hidden)]
    pub fn __resolved_like(self, opened: &FormatSpec) -> Self {
        match (self.log_storage, opened.log_storage) {
            (LogStorage::Auto, LogStorage::Region) => self.with_default_log_region(),
            (LogStorage::Auto, LogStorage::Linear) => self.with_log_storage(LogStorage::Linear),
            _ => self,
        }
    }
}
