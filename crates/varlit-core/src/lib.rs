//! Runtime, codecs and storage primitives for Varlit binary formats.
//!
//! A format is described by a [`FormatSpec`]: its magic, version, byte order, blocks and
//! policies. Record types implement [`VarlitBlock`] and are encoded with [`VarlitEncode`]
//! and [`VarlitDecode`]. [`VarlitFile`] reads and writes files of a format in the native
//! container; [`LayoutReader`] and [`LayoutWriter`] handle formats that declare a custom
//! physical layout.
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(unsafe_code)]
// A narrowing `as` keeps the low bits of a value that does not fit, so a
// length written to a file would describe different bytes than follow it.
// Library code converts with a check (see `width`), or states at the cast why
// the value cannot exceed the target type. Tests are exempt.
#![cfg_attr(not(test), deny(clippy::cast_possible_truncation))]
#![cfg_attr(kani, feature(allocator_api))]

extern crate alloc;

#[cfg(test)]
#[macro_use]
mod test_pages;

mod adapter;
mod anchor;
mod chain;
mod chunks;
mod codec;
mod collections;
mod compression_buffers;
mod conformance;
mod decode_state;
mod diagnostics;
mod primary_file;

mod durability;
mod error;
mod fallible;
mod file;

/// Supertrait of the public traits only this crate implements, so new
/// methods on them are not breaking changes.
mod sealed {
    pub(crate) trait Directory {}
    pub(crate) trait Numeric {}
    pub(crate) trait LengthPrefix {}
}
mod format;
mod immediate;
mod keyed_heap;
mod linked_commit;
mod scratch_index;

#[cfg(feature = "experimental-matrix-reuse")]
pub mod experimental_matrix;
mod layout;
mod matrix;
mod matrix_tiles;
mod merge;
mod native_layout;
#[cfg(test)]
#[allow(unsafe_code, reason = "a test-only probe of platform I/O calls")]
mod pib_probe;
mod scalable_extent;
#[cfg(feature = "__test-fault-injection")]
#[doc(hidden)]
pub mod scalable_fault;

mod packed_rows;
mod publication_protocol;
mod published_end;
mod references;
mod scan_control;
mod snapshot;
mod spill_file;
mod spill_rows;

mod stream;
mod sync_marker;
mod temp_file;
mod traits;
mod width;
#[cfg(any(windows, test))]
mod win32;
mod writer_permit;

/// Test-only window onto the crate's mechanical-enforcement types.
///
/// Round 12's mandate was that the two recurring defect shapes be made
/// impossible to express rather than enumerated again, and that the enforcement
/// be *proved* to bind. A proof that the compiler rejects the mistake has to
/// live in a crate that is not this one, because a compile-fail test cannot be
/// written inside the crate under test — so the enforcement types are exposed
/// here, unchanged and by re-export rather than by copy, for the `trybuild`
/// fixtures in `crates/varlit/tests/ui/`.
///
/// This is not API. It is `#[doc(hidden)]`, gated behind the same test-only
/// feature as the fault injectors, and carries no method that can weaken an
/// invariant: the constructors that matter (`PoisonFlag::issue`, which is
/// private even to the rest of `varlit-core`,
/// `ReservedIndexSlot::reserve`, `ReplacementTarget::resolve` and
/// `RecordOverwrite::prepare`) stay crate-private, which is precisely the
/// property the fixtures assert.
#[cfg(feature = "__test-fault-injection")]
#[doc(hidden)]
pub mod enforcement_probe {
    pub use crate::file::replacement_target::{RecordOverwrite, ReplacementTarget};
    pub use crate::file::resident_index::{ReservedIndexSlot, ResidentIndex};
    pub use crate::writer_permit::{MutationInFlight, MutationPermit, PoisonFlag};

    /// Checked borrow for compile-fail instance-binding proofs, never a raw flag.
    pub fn borrow_stream_writer(
        writer: &mut crate::VarlitStreamWriter,
    ) -> crate::Result<MutationPermit<'_, crate::VarlitStreamWriter>> {
        writer.mutation_permit("instance binding probe")
    }
}

pub use adapter::{
    AdapterCheckReport, AdapterCheckStatus, AdapterDiagnostic, AdapterDiagnosticDomain,
    AdapterInputFile, AdapterTailStatus, BinaryCursor, BinaryWriter, ChunkEntry, ChunkIndex,
    ChunkIndexBuilder, ChunkIndexEntry, ChunkLayout, DEFAULT_SIDECAR_FINGERPRINT_SCAN_LIMIT,
    LengthPrefix, SegmentReducer, SegmentReductionReport, SidecarIdentity, SidecarMode,
    SidecarPolicy, SidecarReport, TaggedValue, TaggedValueCodec, reduce_segments,
    reduce_segments_by_ref,
};
pub use chunks::ChunkedBytes;
pub use codec::{
    Decoder, Encoder, FieldHeader, VarlitDecode, VarlitEmpty, VarlitEncode, WireType,
    decode_from_slice, decode_from_slice_into, encode_to_vec, read_field_header, write_field,
};
pub use collections::{BlockCursor, BlockVec, KeyedBlockVec};
pub use conformance::{FileCheck, FileCheckReport, FileCheckStatus, check_file};
pub use diagnostics::{
    Diagnostic, DiagnosticDomain, DiagnosticSeverity, FormatDiagnostics, FormatSelfTest,
    FormatSelfTestReport, SelfTestStepReport, SelfTestStepStatus, classify_error, diagnose_file,
    diagnose_spec, error_hint,
};
pub use references::{KeyRef, MatrixRef, RecordRange, RecordRef};

pub use anchor::{Anchor, AnchorLayout, AnchorPolicy};
pub use chain::{
    CHAIN_DIGEST_LEN, CHAIN_FUNCTION_CUSTOM_FIRST, CHAIN_FUNCTION_HMAC_SHA256,
    CHAIN_FUNCTION_SHA256, ChainHash, ChainHead, ChainMismatchKind, ChainReport, HashChain,
};
#[cfg(feature = "hash-chain")]
pub use chain::{HmacSha256Chain, Sha256Chain};
pub use durability::DeviceFlush;
pub use error::{AllocationFailureContext, Error, Result};
pub use fallible::TryClone;
#[cfg(feature = "zero-copy")]
pub use file::RawView;
pub use file::{
    AppendInfo, BlockChain, BlockEvent, ConvertReport, DefragmentReport, DirectoryRead, FieldSpan,
    FileMatrixDurabilityBarrier, KeyedBatch, KeyedBatchEntry, KeyedChain, KeyedMergeEstimate,
    KeyedValuePart, LazyOpenSource, MatrixDurabilityBarrier, MatrixNumeric, OpenMode, Page,
    PageCursor, RecordCursor, RecordDirectory, RecordIndexEntry, RecordMap, RecordPage,
    RecoveryReport, ReplacePublicationFailure, ReplaceReport, ReplacementInfo,
    SchemaBlockDescriptor, SchemaFieldDescriptor, SchemaManifest, VarlitFile, VarlitReader,
    VarlitView, VarlitWriter, WriterLockBreakPolicy, WriterLockInfo,
    classify_replace_publication_error, clear_stale_writer_lock, compact_keyed_files,
    compact_keyed_files_with_key_limit, estimate_keyed_merge, merge_keyed_files,
    merge_keyed_files_with_key_limit,
};
#[cfg(feature = "mmap")]
pub use file::{MmapMatrix, MmapPayloadWindow, MmapPayloads};
pub use format::{
    BlockCompressionDescriptor, BlockDescriptor, BlockIdentity, BlockKind,
    BlockResidencyDescriptor, CommitOutcome, CommitPolicy, CompressionAlgorithm,
    CompressionHeaderMode, CompressionLevel, CompressionPolicy, Endian, FieldDescriptor,
    FieldPresence, FileHeaderDescriptor, FooterDescriptor, FormatSpec, FormatSpecBuilder,
    GrowingMatrixDimension, HeaderSlotIntegrity, HeaderSlots, IndexPolicy, IntegrityPolicy,
    IntegrityVerification, KeyedPlacement, KeyedStorage, KeyedStorageStats, LINKED_COMMIT_BOUND,
    LayoutAnchor, LayoutBytesSource, LayoutFieldDescriptor, LayoutFieldSource, LayoutFieldType,
    LayoutFinalize, LayoutPartDescriptor, LayoutPartKind, LayoutPreset, LayoutSpec,
    LeadInDescriptor, LivenessPolicy, LogStorage, MATRIX_MAX_TILE_BYTES, MATRIX_MAX_TILE_CELLS,
    ManifestPolicy, MatrixAuxDescriptor, MatrixBlockDescriptor, MatrixCommitDescriptor,
    MatrixCommitKind, MatrixDimensionDescriptor, MetadataDescriptor, RawRegionDescriptor,
    ReadLimit, ReadLimits, ReadValidation, RecoveryPolicy, ResourceLimits, SegmentDescriptor,
    SegmentRepeat, StorageStats, TransactionLimit, TransactionMarkerMode, VariableCompression,
};
/// Introspection of a format's resolved physical layout. Unstable: these
/// types follow the implementation and may change in any release.
#[doc(hidden)]
pub use format::{
    LayoutPlan, LayoutPlanField, LayoutPlanFieldGroup, LayoutPlanFieldSource, LayoutPlanFieldType,
    LayoutPlanLen, LayoutPlanPartDescriptor, LayoutPlanPartKind, LayoutPlanRegion,
    LayoutPlanRegionSource, LayoutPlanSegment,
};
pub use immediate::{ImmediateEvent, ImmediateOperation, ImmediatePolicy};

pub use layout::{
    LayoutFieldValue, LayoutFileInfo, LayoutReader, LayoutScanReport, LayoutSegmentInfo,
    LayoutTailInfo, LayoutTailKind, LayoutValue, LayoutWriter, SegmentWrite, SegmentWriteStream,
};
pub use matrix::{
    MatrixCellStatus, MatrixCommitEvent, MatrixCorruptionKind, MatrixCorruptionSeverity,
    MatrixCursor, MatrixDimensionValue, MatrixDimensions, MatrixKey, MatrixPage,
    MatrixRecoveryAction, MatrixRecoveryFinding, MatrixRecoveryReport, MatrixRegion,
    MatrixResumeSignal, PackedBitmap,
};
pub use merge::{
    MergeAction, SequencedMergeAction, VarlitMerge, compact_keyed_file,
    compact_keyed_file_with_key_limit,
};

pub use scan_control::{
    ScanCancellationToken, ScanOptions, ScanProgress, ScanProgressOptions, ScanProgressPhase,
};
pub(crate) use snapshot::SnapshotFile;

pub use stream::{
    BatchAppendError, BatchAppendInfo, BatchOptions, SnapshotStatus, StreamEvents, StreamOptions,
    StreamResidentState, StreamingBlocks, VarlitStreamReader, VarlitStreamWriter,
};
pub use traits::{
    VarlitBlock, VarlitKey, VarlitKeyedBlock, VarlitMatrixBlock, VarlitMigration,
    VarlitReplaceBlock,
};
#[cfg(feature = "zero-copy")]
pub use traits::{VarlitRawFixedBlock, VarlitRawMatrixBlock};
#[cfg(feature = "zero-copy")]
pub use zerocopy;

#[inline(always)]
pub(crate) fn scalable_fault_point(point: &'static str) {
    #[cfg(feature = "__test-fault-injection")]
    scalable_fault::fault_point(point);
    #[cfg(not(feature = "__test-fault-injection"))]
    let _ = point;
}

/// Items that generated code, this repository's tests and tools reach, kept
/// out of the public API. Nothing here is covered by semantic versioning: it
/// changes whenever the implementation does. Do not use it directly.
#[doc(hidden)]
pub mod __private {
    pub use crate::codec::{
        BuiltinCodec, BulkCodec, BulkField, decode_positional, decode_positional_into,
        encode_field_in_place, encode_positional,
    };
    pub use crate::conformance::RecordValidator;
    pub use crate::fallible::{try_box, try_box_uninit, try_box_with};
    pub use crate::file::{
        CHAIN_LINK_BLOCK_ID, COMMIT_BLOCK_ID, CREATION_NONCE_BLOCK_ID, FIELD_INLINE, FieldsCodec,
        INDEX_BLOCK_ID, MANIFEST_BLOCK_ID, MATRIX_CHUNK_BLOCK_ID, MATRIX_TILE_BLOCK_ID,
        METADATA_BLOCK_ID, OP_BLOCK_ID, OPEN_DIGEST_BLOCK_ID, RECORD_MUTABLE_FLAG_DEAD,
        RecordField, RecordFields, SEGMENT_BLOCK_ID, TOMBSTONE_BLOCK_ID, view_set,
        view_wire_mismatch,
    };
    // Generated `VarlitView` impls name the walk type; generated matrix blocks
    // compute their default tile.
    pub use crate::file::FieldWalk;
    pub use crate::format::{MATRIX_DEFAULT_TILE_BYTES, matrix_default_tile};
    pub use crate::sync_marker::SYNC_BLOCK_ID;
}
