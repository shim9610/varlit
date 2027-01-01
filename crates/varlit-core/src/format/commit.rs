/// The most bytes a linked commit leaves between the durable end and a
/// published end that is not yet durable; see [`CommitPolicy::linked`]. A
/// writer open checks at most this many bytes past the published end.
pub const LINKED_COMMIT_BOUND: u64 = 4 << 20;

/// How many bytes one transaction may hold before the writer commits it on
/// its own: see [`FormatSpec::with_transaction_limit`].
///
/// A writer appends records before they are committed, so a crash leaves
/// the uncommitted ones in the file, and the next writer open cuts them
/// off. Cutting a file back costs the filesystem time in proportion to
/// what it frees, and some opens read the newest transaction again. A
/// limit bounds both. Past it the writer writes a commit marker before the
/// next record, as [`crate::VarlitFile::commit`] would, so the transaction
/// is committed in pieces; the commit that closes it reports how many
/// ([`CommitOutcome::Split`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TransactionLimit {
    /// Commit on its own once a transaction holds this many bytes.
    Bytes(u64),
    /// No limit: every transaction stays whole however large it grows, and
    /// a crash in one leaves all of it for the next open to cut.
    Unbounded,
}

impl TransactionLimit {
    /// The limit a format gets unless it declares one: as many bytes as a
    /// linked commit checks, so every link carries its CRC.
    pub const DEFAULT: Self = Self::Bytes(LINKED_COMMIT_BOUND);
    /// The smallest limit a format may declare.
    pub const MIN_BYTES: u64 = 4096;

    /// The limit in bytes, `None` when unbounded.
    pub const fn bytes(self) -> Option<u64> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            Self::Unbounded => None,
        }
    }
}

/// What a call that may commit did: [`crate::VarlitFile::commit`],
/// [`crate::VarlitFile::commit_durable`], [`crate::VarlitFile::flush`] and
/// [`crate::VarlitFile::sync`]. Failures are the call's `Err`, as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitOutcome {
    /// The transaction was committed whole by this call; `info` is its
    /// marker (or the newest one, when nothing was written since).
    Committed(crate::AppendInfo),
    /// The transaction passed the format's [`TransactionLimit`], so the
    /// writer committed `auto_commits` pieces of it on its own before this
    /// call committed the rest. A crash before this call would have kept
    /// those pieces.
    Split {
        last: crate::AppendInfo,
        auto_commits: u64,
    },
    /// Nothing was committed: the call made what was written durable or
    /// visible without a commit marker (a `sync` or `flush` under an explicit
    /// commit policy, or a policy without markers). Pieces the writer has
    /// committed on its own are reported by the next commit.
    NotCommitted,
}

impl CommitOutcome {
    /// The marker this call committed, if it committed.
    pub const fn info(&self) -> Option<crate::AppendInfo> {
        match self {
            Self::Committed(info) | Self::Split { last: info, .. } => Some(*info),
            Self::NotCommitted => None,
        }
    }

    /// Pieces the writer committed on its own before this call.
    pub const fn auto_commits(&self) -> u64 {
        match self {
            Self::Split { auto_commits, .. } => *auto_commits,
            Self::Committed(_) | Self::NotCommitted => 0,
        }
    }
}

/// When a `TransactionMarker` commit policy writes its marker: on every flush and sync (`OnFlush`) or only
/// on an explicit commit (`Explicit`). Each has a single-barrier and a linked variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransactionMarkerMode {
    OnFlush,
    Explicit,
    /// [`Self::OnFlush`] with a single-barrier durable commit; see
    /// [`CommitPolicy::single_barrier`].
    OnFlushSingleBarrier,
    /// [`Self::Explicit`] with a single-barrier durable commit; see
    /// [`CommitPolicy::single_barrier`].
    ExplicitSingleBarrier,
    /// [`Self::OnFlush`] with linked commits; see [`CommitPolicy::linked`].
    OnFlushLinked,
    /// [`Self::Explicit`] with linked commits; see [`CommitPolicy::linked`].
    ExplicitLinked,
}

/// How a format marks records as committed: not at all (`None`), by a footer after
/// each record (`RecordFooter`), or by an internal marker record that commits the
/// records before it (`TransactionMarker`), written on `flush` and `sync` or on `commit`
/// according to its [`TransactionMarkerMode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitPolicy {
    None,
    RecordFooter,
    TransactionMarker(TransactionMarkerMode),
}

impl CommitPolicy {
    /// Returns `true` when the policy needs a footer after each record: every policy except
    /// `None` and the linked transaction-marker modes.
    pub const fn requires_record_footer(self) -> bool {
        !matches!(self, Self::None) && !self.linked()
    }

    /// Returns `true` when a flush or a sync writes the transaction marker, that is, for the `OnFlush*`
    /// marker modes.
    pub const fn marker_on_flush(self) -> bool {
        matches!(
            self,
            Self::TransactionMarker(
                TransactionMarkerMode::OnFlush
                    | TransactionMarkerMode::OnFlushSingleBarrier
                    | TransactionMarkerMode::OnFlushLinked
            )
        )
    }

    /// Whether `commit_durable` makes a transaction durable with one storage
    /// barrier instead of two.
    ///
    /// The ordered commit syncs the transaction's records, then writes the
    /// marker and syncs again, so a durable marker always follows durable
    /// records. A single-barrier commit writes records and marker and syncs
    /// once; storage may then persist the marker without some of the records
    /// before it. The marker therefore names the records it commits (where
    /// they start, how many, and a chain of their checksums), every open
    /// verifies the newest transaction against it before treating that marker
    /// as a commit point, and a transaction that fails is not committed. The
    /// mode requires `IntegrityPolicy::Crc32WithHeader`, so every byte of
    /// every record is under a checksum that open can check.
    pub const fn single_barrier(self) -> bool {
        matches!(
            self,
            Self::TransactionMarker(
                TransactionMarkerMode::OnFlushSingleBarrier
                    | TransactionMarkerMode::ExplicitSingleBarrier
            )
        )
    }

    /// Whether commits are linked: each marker carries the CRC of every byte
    /// since the previous marker, as a stream sync marker does, so records
    /// need no footer and an open checks a bounded window instead of the
    /// newest transaction.
    ///
    /// A durable commit takes one storage barrier, then publishes its end. A
    /// durable commit that leaves more than [`LINKED_COMMIT_BOUND`] bytes past
    /// the previous durable end takes a second barrier so that its published
    /// end is durable before it returns. A non-durable commit (`commit`,
    /// `flush`) writes its marker and publishes nothing: readers see it after
    /// the next durable commit. A writer open therefore checks at most
    /// [`LINKED_COMMIT_BOUND`] bytes past the published end, and a reader open
    /// checks nothing, whatever the size of the file or of any transaction.
    ///
    /// The mode requires anchors and refuses the options that would walk
    /// history or rewrite hashed bytes: segments, open digests, header tails,
    /// `mark_tail` recovery, matrix blocks, keyed storage and in-place
    /// replacement. See `docs/design/linked-commits.md`.
    pub const fn linked(self) -> bool {
        matches!(
            self,
            Self::TransactionMarker(
                TransactionMarkerMode::OnFlushLinked | TransactionMarkerMode::ExplicitLinked
            )
        )
    }

    /// Returns `true` for any `TransactionMarker` policy.
    pub const fn is_transaction_marker(self) -> bool {
        matches!(self, Self::TransactionMarker(_))
    }
}

/// What an open does with the records a crashed writer left past the last commit
/// point. `Strict` and `TruncateTail` remove them at the next read-write open; on a
/// half-written record a recovery open truncates under `TruncateTail` and returns
/// [`Error::CorruptTail`](crate::Error::CorruptTail) under `Strict`. `MarkTail`
/// keeps the records, marked dead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecoveryPolicy {
    Strict,
    TruncateTail,
    /// Keep a crashed writer's uncommitted tail, marked dead.
    ///
    /// `TruncateTail` answers a crash by deleting every record past the last
    /// commit marker. That is correct and it is cheap, and it is also the only
    /// operation in varlit that destroys data the caller might have wanted: the
    /// records framed, they are structurally complete, and the writer simply
    /// never got to say so.
    ///
    /// This keeps them. On a read-write open of a file whose liveness block
    /// says the previous writer never released, the tail is walked, every
    /// record in it is marked dead (`RECORD_MUTABLE_FLAG_DEAD`), and a commit marker
    /// is appended so the file ends at a commit point again.
    ///
    /// **The appended marker is not optional.** Without it the file ends past
    /// its last marker, and the *next* marker to be written would make
    /// `committed_prefix_len` treat the whole tail as committed — records the
    /// original writer never committed would become visible, retroactively.
    /// Committing them here, flagged dead, is the honest statement: they
    /// arrived, they were never committed, they are kept, and a defragmenting
    /// rewrite is free to drop them.
    ///
    /// Requires `liveness: footer_flags`, because the mark has nowhere to live
    /// without it.
    ///
    /// The cost is that the file keeps bytes `TruncateTail` would have
    /// reclaimed, until something defragments it.
    MarkTail,
}

/// Whether files of the format carry an embedded schema manifest record (`Embedded`)
/// or none (`None`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ManifestPolicy {
    None,
    Embedded,
}
