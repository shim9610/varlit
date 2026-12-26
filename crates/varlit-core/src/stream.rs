use std::borrow::Borrow;
use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use crate::__private::{CREATION_NONCE_BLOCK_ID, MANIFEST_BLOCK_ID, TOMBSTONE_BLOCK_ID};
use crate::collections::{MaterializationBudget, ensure_registered_block};
use crate::file::{
    NativeStreamScanner, PreparedStreamRecord, WriterLock, fresh_stream_creation_nonce,
    prepare_stream_creation_nonce_record, prepare_stream_manifest_record,
    prepare_stream_tombstone_record, prepare_stream_user_record_into, read_file_header,
    read_primary_header, write_stream_file_header,
};
use crate::primary_file::PrimaryFile;
use crate::scan_control::{ScanCancelled, ScanProgressDriver};
use crate::snapshot::WrittenThrough;
use crate::traits::KeyedBlockContract;
use crate::{
    AppendInfo, BlockEvent, BlockKind, CommitPolicy, Error, FormatSpec, LayoutPreset,
    ManifestPolicy, ResourceLimits, Result, ScanOptions, ScanProgress, ScanProgressOptions,
    SnapshotFile, VarlitBlock, VarlitKeyedBlock,
};

const STREAM_WRITER_POISON_CONTEXT: &str = "stream";

// Mechanical enforcement of the writer poison check (round 12, ) lives in
// `crate::writer_permit`, which round 12's enforcement pass promoted out of
// this file so that `file.rs` and `layout.rs` hold the same type rather than
// three independent hand-written conventions. See that module's documentation
// for what the two tokens make impossible.
pub(crate) use crate::writer_permit::MutationPermit;
use crate::writer_permit::{GuardedWriter, PoisonFlag};

/// The witness this writer's mutating entry points demand. Typed by the writer
/// it speaks for, so a permit taken from some other writer — or, as round 12's
/// re-verification showed, from a throwaway `PoisonFlag` — is not this type.
pub(crate) type StreamMutationPermit<'a> = MutationPermit<'a, VarlitStreamWriter>;

pub(crate) const INTERNAL_BLOCK_IDS: [u32; 3] = [
    MANIFEST_BLOCK_ID,
    TOMBSTONE_BLOCK_ID,
    CREATION_NONCE_BLOCK_ID,
];

#[cfg(feature = "__test-fault-injection")]
thread_local! {
    /// Armed native-append write failures whose rollback also fails (round 12,
    /// F-05).
    static INJECTED_APPEND_ROLLBACK_FAILURES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

/// Consumes one armed write-plus-rollback append failure (round 12, ).
///
/// Returns `true` when the caller must behave as though the native chunk write
/// failed *and* the truncate-or-seek rollback that follows it failed too. That
/// is the pair  names: it is the shortest route to
/// `Error::WriteRollbackFailed`, and it is not reachable from outside the
/// crate on demand, because it needs two consecutive I/O failures on the same
/// open handle. (The snapshot-rebind failure further down the same function
/// has its own identical rollback, which the existing process-abort hooks
/// already cover.) Nothing is written and nothing is truncated when this
/// fires, so the on-disk file is exactly what a real failed-then-rolled-back
/// write leaves behind; only the writer's own state is driven onto the
/// poisoned path.
///
/// Inert without the `__test-fault-injection` feature. Thread-local so
/// concurrently running tests cannot arm each other's writers.
#[inline]
fn take_injected_append_rollback_failure() -> bool {
    #[cfg(feature = "__test-fault-injection")]
    {
        let armed = INJECTED_APPEND_ROLLBACK_FAILURES.with(|count| {
            let current = count.get();
            if current != 0 {
                count.set(current - 1);
            }
            current != 0
        });
        if armed {
            return true;
        }
    }
    false
}

/// Options for opening a stream handle: the resource limits it enforces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StreamOptions {
    pub limits: ResourceLimits,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            limits: ResourceLimits::MISSING,
        }
    }
}

impl StreamOptions {
    /// Sets the resource limits the handle enforces.
    #[must_use]
    pub const fn with_limits(mut self, limits: ResourceLimits) -> Self {
        self.limits = limits;
        self
    }
}

/// Bounds on one batch write of a stream writer: the most records and the most encoded bytes it
/// carries. A zero bound is refused with [`Error::InvalidBatchOptions`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchOptions {
    pub max_records: usize,
    pub max_bytes: usize,
}

impl BatchOptions {
    /// Builds options with both bounds; [`Default`] gives the standard ones.
    pub const fn new(max_records: usize, max_bytes: usize) -> Self {
        Self {
            max_records,
            max_bytes,
        }
    }

    /// Sets the most records one batch write carries.
    #[must_use]
    pub const fn with_max_records(mut self, max_records: usize) -> Self {
        self.max_records = max_records;
        self
    }

    /// Sets the most encoded bytes one batch write carries.
    #[must_use]
    pub const fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub(crate) const fn validate(self) -> Result<Self> {
        if self.max_records == 0 {
            return Err(Error::InvalidBatchOptions {
                field: "max_records",
            });
        }
        if self.max_bytes == 0 {
            return Err(Error::InvalidBatchOptions { field: "max_bytes" });
        }
        Ok(self)
    }
}

impl Default for BatchOptions {
    fn default() -> Self {
        Self {
            max_records: 16_384,
            max_bytes: 4 * 1024 * 1024,
        }
    }
}

/// What a batch append wrote: the number of records, the first and last sequence, the file offsets
/// it spans and the number of write calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchAppendInfo {
    pub records: u64,
    pub first_sequence: Option<u64>,
    pub last_sequence: Option<u64>,
    pub start_offset: u64,
    pub end_offset: u64,
    pub write_calls: u64,
}

/// A batch append that failed part-way: the error, and what had been written before it.
#[derive(Debug)]
#[non_exhaustive]
pub struct BatchAppendError {
    pub written: BatchAppendInfo,
    pub source: Error,
}

impl std::fmt::Display for BatchAppendError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "batch append stopped after {} written records: {}",
            self.written.records, self.source
        )
    }
}

impl std::error::Error for BatchAppendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Keeps the cause, so `?` works in a function returning [`crate::Result`].
///
/// The conversion drops [`BatchAppendError::written`]: read it first when the
/// caller needs to know how much of the batch reached the file.
impl From<BatchAppendError> for Error {
    fn from(error: BatchAppendError) -> Self {
        error.source
    }
}

/// Counts of what a stream handle keeps in memory. It retains no record or key entries; only the
/// per-block tails of a `block_offset_chain` format are counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StreamResidentState {
    pub declared_block_tails: usize,
    pub retained_record_entries: usize,
    pub retained_key_entries: usize,
    pub active_payload_bytes: u64,
}

/// How far a reader trails its file's confirmed prefix: what
/// [`VarlitStreamReader::follow`] would adopt now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SnapshotStatus {
    /// The end of the prefix this reader holds.
    pub committed_len: u64,
    /// Confirmed records past it.
    pub records_behind: u64,
    /// Confirmed bytes past it.
    pub bytes_behind: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamTail {
    pub(crate) block_id: u32,
    pub(crate) record_offset: u64,
    pub(crate) sequence: u64,
}

#[cfg(test)]
mod tests;

include!("stream/reader.rs");
include!("stream/blocks.rs");
include!("stream/writer.rs");
include!("stream/roots.rs");
include!("stream/permit.rs");
