/// How a file writes and reads a variable block (a value whose bytes carry
/// no end of their own) in a positional slot: an element of a sequence,
/// array or tuple, a map key or value, an `Option`'s value, or a field of a
/// fixed block (see `codec::encode_positional`).
///
/// Files of 0.13 and earlier wrote it without a length, which reads back
/// only where nothing follows it. A file created since writes it behind a
/// `u64` length when its format has a block that puts one there, and says
/// so with its container marker (`VARVF1/2/3` in place of `VARVE1/2/3`); a
/// format without such a block keeps the `VARVE` marker, and its files are
/// byte for byte what they were, since the two rules write its blocks alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PositionalRule {
    /// What a new file of the format gets: [`Self::Framed`] when a declared
    /// block identity puts a variable block in a positional slot,
    /// [`Self::Unframed`] otherwise.
    Declared,
    /// No length in front (`VARVE` marker): files of 0.13 and earlier, and
    /// files of formats with no block that puts one there.
    Unframed,
    /// A `u64` length in front (`VARVF` marker).
    Framed,
}

/// Where a format's log records go.
///
/// [`LogStorage::Region`] is part of the schema hash. A file whose log is a
/// region keeps its log records in one region shared by every log block,
/// published through the format's write-ahead ring: the matrix's, keyed
/// storage's in a format without matrix blocks, or, in a format with
/// neither (a log-only format), a minimal ring the region brings
/// ([`FormatSpec::MIN_RING_BYTES`] unless the format declares `ring_bytes`).
/// [`FormatSpec::validate`] refuses an explicit `Region` with the policies a
/// region does not hold (`docs/design/log-as-matrix.md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LogStorage {
    /// The default. A new file gets a log region where the format can hold
    /// one ([`FormatSpec::log_region_by_default`]): log blocks, a computed
    /// schema hash and no policy a region refuses.
    /// Otherwise, and for a file written with the append log, records go to
    /// the append log. An existing file opens in the form it was written in,
    /// told by the schema hash it carries, so files written before this
    /// default keep opening. A handle's own spec ([`crate::VarlitFile::spec`])
    /// names the form it resolved to, never `Auto`.
    #[default]
    Auto,
    /// Records are appended to the log at the end of the file, in every
    /// new file of the format.
    Linear,
    /// Records go into one region of the file shared by every log block,
    /// in file order, and become visible when the write-ahead ring
    /// publishes the region's end. The format must pin its schema hash; a
    /// format without matrix blocks or keyed storage gets a minimal ring
    /// for the region.
    Region,
}

/// How a format stores its keyed blocks when it declares bounded keyed
/// storage: once per key, in a record heap inside the file, published
/// through the file's write-ahead ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct KeyedStorage {
    /// Free space allowed in the heap before the writer compacts, in
    /// thousandths of live bytes: 10 to 50 (1 to 5 %).
    pub(crate) free_space_permille: u16,
    /// Bytes one round of changes may allocate before the writer publishes
    /// it; `None` for the default (64 MiB). A `sync` that changes more is
    /// several publications, each atomic. 1 MiB to 1 TiB.
    pub(crate) change_budget: Option<u64>,
    /// Entries of the order a batch put or remove is sorted through: see
    /// [`Self::with_batch_order`]. Not stored in the file: a writer applies
    /// its own.
    pub(crate) batch_order: u32,
}

impl KeyedStorage {
    /// The default: 5 % free space and the default change budget. The ring
    /// is the format's ([`FormatSpec::with_ring_bytes`]).
    pub const IN_PLACE: Self = Self {
        free_space_permille: 50,
        change_budget: None,
        batch_order: Self::DEFAULT_BATCH_ORDER,
    };

    /// The entries of a batch's order by default: 16 384, which a writer
    /// reserves as 256 KiB when it opens.
    pub const DEFAULT_BATCH_ORDER: u32 = 16_384;

    /// The most entries a batch's order may hold: 1 048 576 (16 MiB).
    pub const MAX_BATCH_ORDER: u32 = 1 << 20;

    /// Allows `percent` (1 to 5) of free space before compaction.
    pub const fn with_free_space_percent(mut self, percent: u16) -> Self {
        self.free_space_permille = percent.saturating_mul(10);
        self
    }

    /// Lets one round of changes allocate `bytes` (1 MiB to 1 TiB).
    pub const fn with_change_budget(mut self, bytes: u64) -> Self {
        self.change_budget = Some(bytes);
        self
    }

    /// Sorts a batch put or remove ([`VarlitFile::put_keyed_many`],
    /// [`VarlitFile::remove_keyed_many`]) by key `entries` keys at a time
    /// (0 to [`Self::MAX_BATCH_ORDER`]; default
    /// [`Self::DEFAULT_BATCH_ORDER`]): keys stored near each other are then
    /// stored one after another, through the same pages, rather than in the
    /// order given. The writer reserves 16 bytes per entry when it opens and
    /// allocates nothing more for a batch; 0 stores a batch in the order
    /// given and reserves nothing. Not stored in the file.
    pub const fn with_batch_order(mut self, entries: u32) -> Self {
        self.batch_order = entries;
        self
    }

    /// Entries of the order a batch is sorted through, as
    /// [`Self::with_batch_order`] set it.
    pub const fn batch_order(self) -> u32 {
        self.batch_order
    }

    /// Free space allowed in the heap before the writer compacts, in percent
    /// of live bytes (1 to 5), as [`Self::with_free_space_percent`] and
    /// `free_space = N%` in `varlit_format!` set it.
    pub const fn free_space_percent(self) -> u16 {
        self.free_space_permille / 10
    }

    /// Bytes one round of changes may allocate before the writer publishes
    /// it: the value [`Self::with_change_budget`] set, or the default
    /// (64 MiB). A `sync` that changes more is several publications, each
    /// atomic.
    pub const fn change_budget(self) -> u64 {
        match self.change_budget {
            Some(bytes) => bytes,
            None => crate::keyed_heap::DEFAULT_BUDGET,
        }
    }

    pub(crate) const fn validate(self) -> Result<()> {
        if self.free_space_permille < 10 || self.free_space_permille > 50 {
            return Err(Error::InvalidFormatSpec(
                "keyed storage free space must be 1 to 5 %",
            ));
        }
        let budget = self.change_budget();
        if budget < crate::keyed_heap::MIN_BUDGET || budget > crate::keyed_heap::MAX_BUDGET {
            return Err(Error::InvalidFormatSpec(
                "keyed storage change budget must be 1 MiB to 1 TiB",
            ));
        }
        if self.batch_order > Self::MAX_BATCH_ORDER {
            return Err(Error::InvalidFormatSpec(
                "keyed storage batch order must be at most 1 048 576 entries",
            ));
        }
        Ok(())
    }
}

/// What a file's keyed storage holds (see
/// [`VarlitFile::keyed_storage_stats`](crate::VarlitFile::keyed_storage_stats)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyedStorageStats {
    /// The published generation the handle shows (a writer: its last).
    pub generation: u64,
    pub keys: u64,
    /// Bytes of the records stored: leaf entries and the items of records
    /// kept outside the leaves, headers and padding included.
    pub live_bytes: u64,
    /// Bytes of every keyed page: leaves, index pages, item pages, the
    /// freed item log and pooled pages.
    pub heap_bytes: u64,
    /// Bytes of pooled pages waiting for reuse.
    pub free_region_bytes: u64,
    /// Leaf pages, and interior pages: the key index, one boundary per
    /// leaf.
    pub leaf_pages: u64,
    pub index_pages: u64,
    /// Pages on the path from the root to a leaf in the tallest block
    /// type's tree (1: the root is a leaf); 0 when no key was ever stored.
    pub height: u64,
    /// Tree lookups this handle ran since it opened: a reader's point
    /// lookups; a writer's lookups and the descents its puts and deletes
    /// make.
    pub lookups: u64,
    /// Whole tree pages those lookups and changes visited since the handle
    /// opened, found in memory (a reader's page cache, a writer's page
    /// buffers) and read from the file. Pages visited per lookup is
    /// `(page_hits + page_loads) / lookups`.
    pub page_hits: u64,
    pub page_loads: u64,
}

/// Cumulative work counters of a handle's matrix and keyed storage engines,
/// since the handle opened (see
/// [`VarlitFile::storage_stats`](crate::VarlitFile::storage_stats)). Writer
/// counters are zero on a reader and reader counters zero on a writer; an
/// engine the handle has not opened yet counts nothing. Meant for
/// measurement, not for decisions: what each counts may change with the
/// implementation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StorageStats {
    /// Write-ahead ring of the writer: ordering barriers (`sync_data`
    /// class calls) paid, checkpoints run, frames written, positional
    /// writes that copied ring contents to their place, and segments the
    /// ring grew by. A writer's open counts a barrier of its own, for the
    /// ring space it clears.
    pub barriers: u64,
    pub checkpoints: u64,
    pub frames: u64,
    pub in_place_writes: u64,
    pub segments: u64,
    /// Keyed storage writer: leaf splits, full leaves that moved cells to a
    /// neighbour instead, merges of underfull pages, rounds published
    /// because the change budget was spent, and checkpoints the keyed
    /// storage ran itself.
    pub keyed_splits: u64,
    pub keyed_shifts: u64,
    pub keyed_merges: u64,
    pub keyed_rounds: u64,
    pub keyed_checkpoints: u64,
    /// Matrix reader: tiles located for cell reads.
    pub tile_reads: u64,
}
