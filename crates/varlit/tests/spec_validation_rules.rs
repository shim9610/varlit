//! `FormatSpec::validate` refusals, one broken rule at a time. Each case
//! starts from a spec that validates and changes the one thing the rule
//! forbids, so the message names the rule that fired.

use varlit::{
    BlockCompressionDescriptor, BlockDescriptor, BlockIdentity, BlockKind,
    BlockResidencyDescriptor, CommitPolicy, CompressionAlgorithm, CompressionHeaderMode,
    CompressionLevel, CompressionPolicy, Endian, Error, FieldDescriptor, FieldPresence,
    FileHeaderDescriptor, FooterDescriptor, FormatSpec, HashChain, HeaderSlotIntegrity,
    HeaderSlots, IndexPolicy, IntegrityPolicy, KeyedStorage, LayoutAnchor, LayoutBytesSource,
    LayoutFieldDescriptor, LayoutFieldSource, LayoutFieldType, LayoutFinalize,
    LayoutPartDescriptor, LayoutPartKind, LayoutPreset, LayoutSpec, LeadInDescriptor,
    LivenessPolicy, LogStorage, ManifestPolicy, MatrixAuxDescriptor, MatrixBlockDescriptor,
    MatrixCommitDescriptor, MatrixCommitKind, MatrixDimensionDescriptor, MetadataDescriptor,
    RawRegionDescriptor, ReadLimits, RecoveryPolicy, SegmentDescriptor, SegmentRepeat,
    TransactionMarkerMode, VariableCompression, WireType,
};

const FIXED: u32 = 1;
const VARIABLE: u32 = 2;
const CELL: u32 = 3;

static LOG_BLOCKS: &[BlockDescriptor] = &[
    BlockDescriptor::new(FIXED, "Fixed", 1, BlockKind::Fixed, &[]),
    BlockDescriptor::new(VARIABLE, "Variable", 1, BlockKind::Variable, &[]),
];

static MATRIX_BLOCKS: &[BlockDescriptor] = &[
    BlockDescriptor::new(FIXED, "Fixed", 1, BlockKind::Fixed, &[]),
    BlockDescriptor::new(CELL, "Cell", 1, BlockKind::Matrix, &[]),
];

static DIMS: &[MatrixDimensionDescriptor] = &[
    MatrixDimensionDescriptor::new("row"),
    MatrixDimensionDescriptor::new("col"),
];
static COMMITS: &[MatrixCommitDescriptor] =
    &[MatrixCommitDescriptor::new("data", MatrixCommitKind::Cell)];
static CELLS: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
    CELL,
    ["row", "col"],
    "data",
    8,
    [0, 0],
)];

fn spec_of(blocks: &'static [BlockDescriptor]) -> FormatSpec {
    FormatSpec::new(
        b"RULE",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        blocks,
    )
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

fn log_spec() -> FormatSpec {
    spec_of(LOG_BLOCKS)
}

fn matrix_spec() -> FormatSpec {
    spec_of(MATRIX_BLOCKS).with_matrix_spec(DIMS, COMMITS, CELLS)
}

/// The message `validate` refuses `spec` with.
#[track_caller]
fn refusal(spec: FormatSpec) -> &'static str {
    match spec.validate() {
        Err(Error::InvalidFormatSpec(message)) => message,
        other => panic!("expected an InvalidFormatSpec refusal, got {other:?}"),
    }
}

#[track_caller]
fn accepted(spec: FormatSpec) {
    if let Err(error) = spec.validate() {
        panic!("the starting spec must validate, got {error:?}");
    }
}

fn an_extension_with_a_path_separator_is_refused() {
    accepted(log_spec().with_extension(Some("rule")));
    for extension in ["a/b", "a\\b", "/", "\\"] {
        assert_eq!(
            refusal(log_spec().with_extension(Some(extension))),
            "extension must not contain path separators",
            "{extension:?}"
        );
    }
}

fn index_policies_that_follow_the_block_chain_are_refused_without_it() {
    accepted(log_spec().with_index_policy(IndexPolicy::KeyedOffsetChain));
    assert_eq!(
        refusal(log_spec().with_index_policy(IndexPolicy::new(true, false, false, true))),
        "keyed_offset_chain requires block_offset_chain"
    );

    let crc = log_spec().with_integrity_policy(IntegrityPolicy::Crc32);
    accepted(crc.with_index_policy(IndexPolicy::SegmentOnFlush));
    assert_eq!(
        refusal(crc.with_index_policy(IndexPolicy::SegmentOnFlush.with_block_offset_chain(false))),
        "segment_on_flush requires block_offset_chain"
    );
}

fn a_segment_chain_is_refused_without_a_record_checksum() {
    for integrity in [IntegrityPolicy::Crc32, IntegrityPolicy::Crc32WithHeader] {
        accepted(
            log_spec()
                .with_integrity_policy(integrity)
                .with_index_policy(IndexPolicy::SegmentOnFlush),
        );
    }
    assert_eq!(
        refusal(
            log_spec()
                .with_integrity_policy(IntegrityPolicy::None)
                .with_index_policy(IndexPolicy::SegmentOnFlush)
        ),
        "segment_on_flush requires a crc32 integrity policy"
    );
}

fn header_slots_must_name_distinct_declared_log_blocks_of_a_native_layout() {
    let slots = |blocks: &'static [u32]| HeaderSlots::new(64, HeaderSlotIntegrity::None, blocks);
    accepted(log_spec().with_header_slots(slots(&[FIXED, VARIABLE])));

    assert_eq!(
        refusal(log_spec().with_header_slots(slots(&[]))),
        "header_slots declares no blocks; declare at least one or drop the region"
    );
    assert_eq!(
        refusal(log_spec().with_header_slots(slots(&[FIXED, 99]))),
        "header_slots names a block the format does not declare"
    );
    assert_eq!(
        refusal(log_spec().with_header_slots(slots(&[FIXED, VARIABLE, FIXED]))),
        "header_slots names the same block twice"
    );
    accepted(matrix_spec().with_header_slots(slots(&[FIXED])));
    assert_eq!(
        refusal(matrix_spec().with_header_slots(slots(&[FIXED, CELL]))),
        "header_slots cannot hold a matrix block"
    );
    assert_eq!(
        refusal(
            spec_of(&[])
                .with_layout(LayoutSpec::none_with_parts(SEGMENT_ONLY))
                .with_header_slots(slots(&[FIXED]))
        ),
        "header_slots requires the varlit_native layout"
    );
}

fn mark_tail_recovery_is_refused_where_the_tail_may_be_torn_or_linked() {
    let marked = log_spec()
        .with_integrity_policy(IntegrityPolicy::Crc32WithHeader)
        .with_index_policy(IndexPolicy::BlockOffsetChain)
        .with_liveness_policy(LivenessPolicy::FooterFlags)
        .with_recovery_policy(RecoveryPolicy::MarkTail);
    accepted(marked.with_commit_policy(CommitPolicy::TransactionMarker(
        TransactionMarkerMode::OnFlush,
    )));

    for mode in [
        TransactionMarkerMode::OnFlushSingleBarrier,
        TransactionMarkerMode::ExplicitSingleBarrier,
    ] {
        let single = marked.with_commit_policy(CommitPolicy::TransactionMarker(mode));
        accepted(single.with_recovery_policy(RecoveryPolicy::TruncateTail));
        assert_eq!(
            refusal(single),
            "a single-barrier commit cannot use mark_tail recovery"
        );
    }
    for mode in [
        TransactionMarkerMode::OnFlushLinked,
        TransactionMarkerMode::ExplicitLinked,
    ] {
        let linked = marked.with_commit_policy(CommitPolicy::TransactionMarker(mode));
        accepted(linked.with_recovery_policy(RecoveryPolicy::TruncateTail));
        assert_eq!(
            refusal(linked),
            "linked commits cannot use mark_tail recovery"
        );
    }
}

fn linked_commits_are_refused_with_storage_that_rewrites_records_in_place() {
    const REFUSAL: &str = "linked commits do not support matrix blocks or keyed storage, whose records are rewritten in place";
    let linked = CommitPolicy::TransactionMarker(TransactionMarkerMode::OnFlushLinked);
    accepted(log_spec().with_commit_policy(linked));
    assert_eq!(
        refusal(
            log_spec()
                .with_commit_policy(linked)
                .with_keyed_storage(KeyedStorage::IN_PLACE)
        ),
        REFUSAL
    );
    accepted(matrix_spec());
    assert_eq!(refusal(matrix_spec().with_commit_policy(linked)), REFUSAL);
}

fn block_and_field_descriptors_need_a_version_a_name_and_a_field_id() {
    const NO_VERSION: &[BlockDescriptor] =
        &[BlockDescriptor::new(1, "Fixed", 0, BlockKind::Fixed, &[])];
    assert_eq!(
        refusal(spec_of(NO_VERSION)),
        "block version must be non-zero"
    );

    const NO_NAME: &[BlockDescriptor] = &[BlockDescriptor::new(1, "", 1, BlockKind::Fixed, &[])];
    assert_eq!(refusal(spec_of(NO_NAME)), "block name must not be empty");

    const GOOD_FIELDS: &[BlockDescriptor] = &[BlockDescriptor::new(
        1,
        "Fixed",
        1,
        BlockKind::Fixed,
        &[
            FieldDescriptor::new(1, "x", WireType::U32, FieldPresence::Required),
            FieldDescriptor::new(2, "y", WireType::U32, FieldPresence::Required),
        ],
    )];
    accepted(spec_of(GOOD_FIELDS));

    const ZERO_FIELD_ID: &[BlockDescriptor] = &[BlockDescriptor::new(
        1,
        "Fixed",
        1,
        BlockKind::Fixed,
        &[
            FieldDescriptor::new(1, "x", WireType::U32, FieldPresence::Required),
            FieldDescriptor::new(0, "y", WireType::U32, FieldPresence::Required),
        ],
    )];
    assert_eq!(refusal(spec_of(ZERO_FIELD_ID)), "field id must be non-zero");

    const UNNAMED_FIELD: &[BlockDescriptor] = &[BlockDescriptor::new(
        1,
        "Fixed",
        1,
        BlockKind::Fixed,
        &[
            FieldDescriptor::new(1, "x", WireType::U32, FieldPresence::Required),
            FieldDescriptor::new(2, "", WireType::U32, FieldPresence::Required),
        ],
    )];
    assert_eq!(
        refusal(spec_of(UNNAMED_FIELD)),
        "field name must not be empty"
    );
}

fn a_block_identity_may_be_declared_once() {
    static ONCE: &[BlockIdentity] = &[
        BlockIdentity::new(FIXED, None, false, 7),
        BlockIdentity::new(VARIABLE, None, false, 8),
    ];
    accepted(log_spec().with_block_identities(ONCE));

    static TWICE: &[BlockIdentity] = &[
        BlockIdentity::new(FIXED, None, false, 7),
        BlockIdentity::new(VARIABLE, None, false, 8),
        BlockIdentity::new(FIXED, None, false, 9),
    ];
    assert_eq!(
        refusal(log_spec().with_block_identities(TWICE)),
        "duplicate block identity"
    );
}

fn a_matrix_block_needs_its_descriptor_and_the_descriptor_a_matrix_block() {
    accepted(matrix_spec());
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS)),
        "matrix block missing matrix descriptor"
    );

    static ON_FIXED: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
        FIXED,
        ["row", "col"],
        "data",
        8,
        [0, 0],
    )];
    assert_eq!(
        refusal(log_spec().with_matrix_spec(DIMS, COMMITS, ON_FIXED)),
        "matrix descriptor points at a non-matrix block"
    );

    static TWICE: &[MatrixBlockDescriptor] = &[
        MatrixBlockDescriptor::new(CELL, ["row", "col"], "data", 8, [0, 0]),
        MatrixBlockDescriptor::new(CELL, ["row", "col"], "data", 8, [0, 0]),
    ];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(DIMS, COMMITS, TWICE)),
        "duplicate matrix block descriptor"
    );

    static NO_STRIDE: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
        CELL,
        ["row", "col"],
        "data",
        0,
        [0, 0],
    )];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(DIMS, COMMITS, NO_STRIDE)),
        "matrix slot_stride must be non-zero"
    );
}

fn matrix_dimensions_and_commit_categories_are_named_once_and_resolved() {
    static UNNAMED_DIM: &[MatrixDimensionDescriptor] = &[
        MatrixDimensionDescriptor::new("row"),
        MatrixDimensionDescriptor::new(""),
    ];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(UNNAMED_DIM, COMMITS, CELLS)),
        "matrix dimension name must not be empty"
    );

    static REPEATED_DIM: &[MatrixDimensionDescriptor] = &[
        MatrixDimensionDescriptor::new("row"),
        MatrixDimensionDescriptor::new("col"),
        MatrixDimensionDescriptor::new("row"),
    ];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(REPEATED_DIM, COMMITS, CELLS)),
        "duplicate matrix dimension"
    );

    static UNNAMED_COMMIT: &[MatrixCommitDescriptor] = &[
        MatrixCommitDescriptor::new("data", MatrixCommitKind::Cell),
        MatrixCommitDescriptor::new("", MatrixCommitKind::Single),
    ];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(DIMS, UNNAMED_COMMIT, CELLS)),
        "matrix commit category name must not be empty"
    );

    static REPEATED_COMMIT: &[MatrixCommitDescriptor] = &[
        MatrixCommitDescriptor::new("data", MatrixCommitKind::Cell),
        MatrixCommitDescriptor::new("data", MatrixCommitKind::Single),
    ];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(DIMS, REPEATED_COMMIT, CELLS)),
        "duplicate matrix commit category"
    );

    static UNKNOWN_DIM: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
        CELL,
        ["row", "depth"],
        "data",
        8,
        [0, 0],
    )];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(DIMS, COMMITS, UNKNOWN_DIM)),
        "matrix block references unknown dimension"
    );

    // The category exists, but is not a cell commit category.
    static NOT_A_CELL_COMMIT: &[MatrixCommitDescriptor] = &[MatrixCommitDescriptor::new(
        "data",
        MatrixCommitKind::Single,
    )];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(DIMS, NOT_A_CELL_COMMIT, CELLS)),
        "matrix block references unknown cell commit category"
    );
    static OTHER_CATEGORY: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
        CELL,
        ["row", "col"],
        "other",
        8,
        [0, 0],
    )];
    assert_eq!(
        refusal(spec_of(MATRIX_BLOCKS).with_matrix_spec(DIMS, COMMITS, OTHER_CATEGORY)),
        "matrix block references unknown cell commit category"
    );
}

fn a_growing_dimension_needs_a_matrix_block_and_a_record_payload_limit() {
    accepted(matrix_spec().with_growing_matrix_dimension("row", 4));
    assert_eq!(
        refusal(log_spec().with_growing_matrix_dimension("row", 4)),
        "a growing matrix dimension requires at least one matrix block"
    );
    // A chunk is a record, so an undeclared record payload limit is refused.
    assert_eq!(
        refusal(
            matrix_spec()
                .with_read_limits(ReadLimits::missing())
                .with_growing_matrix_dimension("row", 4)
        ),
        "a growing matrix dimension requires a record payload limit"
    );
    accepted(
        matrix_spec()
            .with_read_limits(ReadLimits::missing().with_max_record_payload_len(1 << 20))
            .with_growing_matrix_dimension("row", 4),
    );
}

fn matrix_aux_regions_need_a_matrix_block_a_name_a_length_and_distinct_names() {
    static AUX: &[MatrixAuxDescriptor] = &[
        MatrixAuxDescriptor::new("scratch", 16),
        MatrixAuxDescriptor::new("notes", 8),
    ];
    accepted(matrix_spec().with_matrix_aux(AUX));
    assert_eq!(
        refusal(log_spec().with_matrix_aux(AUX)),
        "matrix aux requires at least one matrix block"
    );

    static UNNAMED: &[MatrixAuxDescriptor] = &[
        MatrixAuxDescriptor::new("scratch", 16),
        MatrixAuxDescriptor::new("", 8),
    ];
    assert_eq!(
        refusal(matrix_spec().with_matrix_aux(UNNAMED)),
        "matrix aux name must not be empty"
    );

    static EMPTY: &[MatrixAuxDescriptor] = &[
        MatrixAuxDescriptor::new("scratch", 16),
        MatrixAuxDescriptor::new("notes", 0),
    ];
    assert_eq!(
        refusal(matrix_spec().with_matrix_aux(EMPTY)),
        "matrix aux byte_len must be non-zero"
    );

    static REPEATED: &[MatrixAuxDescriptor] = &[
        MatrixAuxDescriptor::new("scratch", 16),
        MatrixAuxDescriptor::new("notes", 8),
        MatrixAuxDescriptor::new("scratch", 4),
    ];
    assert_eq!(
        refusal(matrix_spec().with_matrix_aux(REPEATED)),
        "duplicate matrix aux"
    );
}

fn a_matrix_block_cannot_have_a_log_region_of_its_own() {
    static OWN_FIXED: &[BlockIdentity] =
        &[BlockIdentity::new(FIXED, None, false, 7).with_own_log_region(true)];
    let region = matrix_spec()
        .with_computed_schema_hash()
        .with_log_storage(LogStorage::Region);
    accepted(region.with_block_identities(OWN_FIXED));

    static OWN_CELL: &[BlockIdentity] =
        &[BlockIdentity::new(CELL, None, false, 7).with_own_log_region(true)];
    assert_eq!(
        refusal(region.with_block_identities(OWN_CELL)),
        "a matrix block has no log records to give a log region of their own"
    );
}

fn a_region_format_accepts_a_residency_declaration_that_keeps_every_block_resident() {
    static RESIDENT: &[BlockResidencyDescriptor] = &[
        BlockResidencyDescriptor::new(FIXED, true),
        BlockResidencyDescriptor::new(VARIABLE, true),
    ];
    let region = log_spec()
        .with_computed_schema_hash()
        .with_log_storage(LogStorage::Region);
    accepted(region.with_block_residency(RESIDENT));

    // A non-resident block needs the block chain, and a region refuses the
    // chain: whichever is declared, the format is refused.
    static NON_RESIDENT: &[BlockResidencyDescriptor] = &[
        BlockResidencyDescriptor::new(FIXED, true),
        BlockResidencyDescriptor::new(VARIABLE, false),
    ];
    assert_eq!(
        refusal(region.with_block_residency(NON_RESIDENT)),
        "a non-resident block requires block_offset_chain to stay reachable"
    );
    assert_eq!(
        refusal(
            region
                .with_index_policy(IndexPolicy::BlockOffsetChain)
                .with_block_residency(NON_RESIDENT)
        ),
        "block offset chains are not supported with log_storage: region"
    );
}

fn a_hash_chain_is_refused_with_header_tails() {
    let marked = log_spec()
        .with_schema_hash(0x5eed)
        .with_log_storage(LogStorage::Linear)
        .with_integrity_policy(IntegrityPolicy::Crc32)
        .with_commit_policy(CommitPolicy::TransactionMarker(
            TransactionMarkerMode::OnFlush,
        ));
    let tails = marked.with_index_policy(IndexPolicy::ScanOnOpen.with_header_tails(true));
    // Each is accepted alone.
    accepted(tails);
    accepted(
        marked
            .with_index_policy(IndexPolicy::BlockOffsetChain)
            .with_hash_chain(HashChain::SHA256),
    );
    assert_eq!(
        refusal(tails.with_hash_chain(HashChain::SHA256)),
        "header tails are not supported with a hash chain"
    );
}

fn compression_lengths_and_header_modes_are_checked() {
    let compression = |mode, min, max| {
        CompressionPolicy::VariableBlocks(VariableCompression::new(
            CompressionAlgorithm::Zstd,
            CompressionLevel::Default,
            mode,
            min,
            true,
            max,
        ))
    };
    let explicit = CompressionHeaderMode::RecordExplicit;
    accepted(log_spec().with_compression_policy(compression(explicit, 16, 16)));
    assert_eq!(
        refusal(log_spec().with_compression_policy(compression(explicit, 0, 0))),
        "compression max_uncompressed_len must be non-zero"
    );
    assert_eq!(
        refusal(log_spec().with_compression_policy(compression(explicit, 17, 16))),
        "compression min_uncompressed_len exceeds max_uncompressed_len"
    );

    // Only a record's own header carries a length wider than `u32`.
    let wide = u64::from(u32::MAX) + 1;
    accepted(log_spec().with_compression_policy(compression(explicit, 0, wide)));
    accepted(log_spec().with_compression_policy(compression(
        CompressionHeaderMode::FileExplicit,
        0,
        wide - 1,
    )));
    for mode in [
        CompressionHeaderMode::FileExplicit,
        CompressionHeaderMode::FormatContract,
    ] {
        assert_eq!(
            refusal(log_spec().with_compression_policy(compression(mode, 0, wide))),
            "file/contract compression max_uncompressed_len must fit u32",
            "{mode:?}"
        );
    }

    let contract = compression(CompressionHeaderMode::FormatContract, 0, 1 << 20);
    accepted(
        log_spec()
            .with_compression_policy(contract)
            .with_computed_schema_hash(),
    );
    assert_eq!(
        refusal(log_spec().with_compression_policy(contract)),
        "format contract compression requires a non-zero schema_hash"
    );
}

fn a_block_compression_entry_is_declared_once_per_block() {
    let zstd = VariableCompression::zstd(CompressionHeaderMode::RecordExplicit);
    static ONCE: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
        VARIABLE,
        VariableCompression::zstd(CompressionHeaderMode::RecordExplicit),
    )];
    assert_eq!(ONCE[0].compression, zstd);
    accepted(log_spec().with_block_compression(ONCE));

    static TWICE: &[BlockCompressionDescriptor] = &[
        BlockCompressionDescriptor::new(
            VARIABLE,
            VariableCompression::zstd(CompressionHeaderMode::RecordExplicit),
        ),
        BlockCompressionDescriptor::new(
            VARIABLE,
            VariableCompression::zstd(CompressionHeaderMode::RecordExplicit),
        ),
    ];
    assert_eq!(
        refusal(log_spec().with_block_compression(TWICE)),
        "duplicate block compression"
    );
}

// Custom layouts.

const fn finalize(target: LayoutAnchor, relative_to: LayoutAnchor) -> LayoutFieldSource {
    LayoutFieldSource::Finalize(LayoutFinalize::new(target, relative_to))
}

const fn field(
    name: &'static str,
    ty: LayoutFieldType,
    source: LayoutFieldSource,
) -> LayoutFieldDescriptor {
    LayoutFieldDescriptor::new(name, ty, source, None)
}

const TAG: LayoutFieldDescriptor = field(
    "tag",
    LayoutFieldType::Bytes { len: 4 },
    LayoutFieldSource::LiteralBytes(b"SEGM"),
);
const END: LayoutFieldDescriptor = field(
    "end",
    LayoutFieldType::U64,
    finalize(LayoutAnchor::SegmentEnd, LayoutAnchor::AfterLeadIn),
);
const RAW: LayoutFieldDescriptor = field(
    "raw",
    LayoutFieldType::U64,
    finalize(LayoutAnchor::RawRegionStart, LayoutAnchor::AfterLeadIn),
);

static LEAD_IN: &[LayoutFieldDescriptor] = &[TAG, END, RAW];

const fn segment_named(
    names: [&'static str; 4],
    lead_in: &'static [LayoutFieldDescriptor],
    footer: Option<FooterDescriptor>,
) -> SegmentDescriptor {
    SegmentDescriptor::new(
        names[0],
        SegmentRepeat::UntilEof,
        LeadInDescriptor::new(names[1], lead_in),
        MetadataDescriptor::new(names[2], LayoutBytesSource::Caller),
        RawRegionDescriptor::new(names[3], LayoutBytesSource::Caller),
        footer,
    )
}

const fn segment(
    lead_in: &'static [LayoutFieldDescriptor],
    footer: Option<FooterDescriptor>,
) -> SegmentDescriptor {
    segment_named(["Seg", "Lead", "Meta", "Raw"], lead_in, footer)
}

const fn segment_part(segment: SegmentDescriptor) -> LayoutPartDescriptor {
    LayoutPartDescriptor::new("Seg", LayoutPartKind::Segment(segment))
}

const SEGMENT: LayoutPartDescriptor = segment_part(segment(LEAD_IN, None));

static SEGMENT_ONLY: &[LayoutPartDescriptor] = &[SEGMENT];

fn custom(parts: &'static [LayoutPartDescriptor]) -> FormatSpec {
    spec_of(&[]).with_layout(LayoutSpec::none_with_parts(parts))
}

fn a_native_layout_declares_no_parts_and_a_custom_layout_at_least_one() {
    accepted(custom(SEGMENT_ONLY));
    accepted(spec_of(&[]).with_layout(LayoutSpec::custom(SEGMENT_ONLY)));
    assert_eq!(
        refusal(
            spec_of(&[]).with_layout(LayoutSpec::new(LayoutPreset::VarlitNative, SEGMENT_ONLY))
        ),
        "varlit_native layout must not declare custom parts"
    );
    for empty in [LayoutSpec::none(), LayoutSpec::custom(&[])] {
        assert_eq!(
            refusal(spec_of(&[]).with_layout(empty)),
            "custom layout requires at least one layout part"
        );
    }
}

fn a_custom_layout_refuses_native_matrix_commit_index_manifest_and_compression() {
    let layout = LayoutSpec::none_with_parts(SEGMENT_ONLY);
    assert_eq!(
        refusal(matrix_spec().with_layout(layout)),
        "custom layout does not support matrix blocks in this release"
    );
    assert_eq!(
        refusal(custom(SEGMENT_ONLY).with_commit_policy(CommitPolicy::RecordFooter)),
        "custom layout does not support native commit policy in this release"
    );
    for index in [
        IndexPolicy::CheckpointOnFlush,
        IndexPolicy::BlockOffsetChain,
        IndexPolicy::KeyedOffsetChain,
    ] {
        assert_eq!(
            refusal(custom(SEGMENT_ONLY).with_index_policy(index)),
            "custom layout does not support native index records in this release",
            "{index:?}"
        );
    }
    assert_eq!(
        refusal(custom(SEGMENT_ONLY).with_manifest_policy(ManifestPolicy::Embedded)),
        "custom layout does not support embedded native manifests in this release"
    );

    const REFUSAL: &str =
        "custom layout does not support native record compression in this release";
    let zstd = VariableCompression::zstd(CompressionHeaderMode::RecordExplicit);
    assert_eq!(
        refusal(
            custom(SEGMENT_ONLY).with_compression_policy(CompressionPolicy::VariableBlocks(zstd))
        ),
        REFUSAL
    );
    static PER_BLOCK: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
        VARIABLE,
        VariableCompression::zstd(CompressionHeaderMode::RecordExplicit),
    )];
    assert_eq!(
        refusal(
            log_spec()
                .with_layout(layout)
                .with_block_compression(PER_BLOCK)
        ),
        REFUSAL
    );
}

fn layout_parts_are_named_and_named_once() {
    static UNNAMED: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "",
            LayoutPartKind::Metadata(MetadataDescriptor::new("Extra", LayoutBytesSource::Caller)),
        ),
    ];
    assert_eq!(
        refusal(custom(UNNAMED)),
        "layout part name must not be empty"
    );

    static REPEATED: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "Seg",
            LayoutPartKind::Metadata(MetadataDescriptor::new("Extra", LayoutBytesSource::Caller)),
        ),
    ];
    assert_eq!(refusal(custom(REPEATED)), "duplicate layout part name");
}

fn free_standing_layout_parts_are_validated_like_the_parts_of_a_segment() {
    static STANDING: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "L",
            LayoutPartKind::LeadIn(LeadInDescriptor::new("L", &[TAG])),
        ),
        LayoutPartDescriptor::new(
            "M",
            LayoutPartKind::Metadata(MetadataDescriptor::new("M", LayoutBytesSource::Caller)),
        ),
        LayoutPartDescriptor::new(
            "R",
            LayoutPartKind::RawRegion(RawRegionDescriptor::new("R", LayoutBytesSource::Caller)),
        ),
        LayoutPartDescriptor::new(
            "F",
            LayoutPartKind::Footer(FooterDescriptor::new("F", &[TAG])),
        ),
    ];
    accepted(custom(STANDING));

    static EMPTY_LEAD_IN: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new("L", LayoutPartKind::LeadIn(LeadInDescriptor::new("L", &[]))),
    ];
    assert_eq!(
        refusal(custom(EMPTY_LEAD_IN)),
        "layout fields must not be empty"
    );

    static UNNAMED_METADATA: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "M",
            LayoutPartKind::Metadata(MetadataDescriptor::new("", LayoutBytesSource::Caller)),
        ),
    ];
    assert_eq!(
        refusal(custom(UNNAMED_METADATA)),
        "layout metadata name must not be empty"
    );

    static UNNAMED_RAW: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "R",
            LayoutPartKind::RawRegion(RawRegionDescriptor::new("", LayoutBytesSource::Caller)),
        ),
    ];
    assert_eq!(
        refusal(custom(UNNAMED_RAW)),
        "layout raw region name must not be empty"
    );

    static REPEATED_FOOTER_FIELD: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "F",
            LayoutPartKind::Footer(FooterDescriptor::new("F", &[TAG, TAG])),
        ),
    ];
    assert_eq!(
        refusal(custom(REPEATED_FOOTER_FIELD)),
        "duplicate layout field name"
    );
}

fn a_layout_file_header_refuses_finalized_fields() {
    static HEADER: &[LayoutPartDescriptor] = &[
        LayoutPartDescriptor::new(
            "Header",
            LayoutPartKind::FileHeader(FileHeaderDescriptor::new("Header", &[TAG])),
        ),
        SEGMENT,
    ];
    accepted(custom(HEADER));

    static FINALIZED: &[LayoutPartDescriptor] = &[
        LayoutPartDescriptor::new(
            "Header",
            LayoutPartKind::FileHeader(FileHeaderDescriptor::new("Header", &[TAG, END])),
        ),
        SEGMENT,
    ];
    assert_eq!(
        refusal(custom(FINALIZED)),
        "layout file_header does not support finalized fields in this release"
    );
}

fn every_part_of_a_layout_segment_is_named() {
    const REFUSAL: &str = "layout segment names must not be empty";
    static NO_SEGMENT_NAME: &[LayoutPartDescriptor] = &[segment_part(segment_named(
        ["", "Lead", "Meta", "Raw"],
        LEAD_IN,
        None,
    ))];
    static NO_LEAD_IN_NAME: &[LayoutPartDescriptor] = &[segment_part(segment_named(
        ["Seg", "", "Meta", "Raw"],
        LEAD_IN,
        None,
    ))];
    static NO_METADATA_NAME: &[LayoutPartDescriptor] = &[segment_part(segment_named(
        ["Seg", "Lead", "", "Raw"],
        LEAD_IN,
        None,
    ))];
    static NO_RAW_NAME: &[LayoutPartDescriptor] = &[segment_part(segment_named(
        ["Seg", "Lead", "Meta", ""],
        LEAD_IN,
        None,
    ))];
    for parts in [
        NO_SEGMENT_NAME,
        NO_LEAD_IN_NAME,
        NO_METADATA_NAME,
        NO_RAW_NAME,
    ] {
        assert_eq!(refusal(custom(parts)), REFUSAL);
    }

    static FOOTER: &[LayoutPartDescriptor] = &[segment_part(segment(
        LEAD_IN,
        Some(FooterDescriptor::new("Foot", &[TAG])),
    ))];
    accepted(custom(FOOTER));
    static NO_FOOTER_NAME: &[LayoutPartDescriptor] = &[segment_part(segment(
        LEAD_IN,
        Some(FooterDescriptor::new("", &[TAG])),
    ))];
    assert_eq!(
        refusal(custom(NO_FOOTER_NAME)),
        "layout footer name must not be empty"
    );
}

fn a_layout_segment_needs_finalized_fields_a_scan_can_resolve() {
    const REFUSAL: &str =
        "layout segment requires scan-resolvable finalized segment_end and raw_region_start fields";
    static NO_END: &[LayoutPartDescriptor] = &[segment_part(segment(&[TAG, RAW], None))];
    static NO_RAW: &[LayoutPartDescriptor] = &[segment_part(segment(&[TAG, END], None))];
    // The end is measured from an anchor a scan does not know before it has
    // the end.
    static END_FROM_FOOTER: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            TAG,
            field(
                "end",
                LayoutFieldType::U64,
                finalize(LayoutAnchor::SegmentEnd, LayoutAnchor::FooterStart),
            ),
            RAW,
        ],
        None,
    ))];
    // The raw region start cannot be measured from itself.
    static RAW_FROM_RAW: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            TAG,
            END,
            field(
                "raw",
                LayoutFieldType::U64,
                finalize(LayoutAnchor::RawRegionStart, LayoutAnchor::RawRegionStart),
            ),
        ],
        None,
    ))];
    for parts in [NO_END, NO_RAW, END_FROM_FOOTER, RAW_FROM_RAW] {
        assert_eq!(refusal(custom(parts)), REFUSAL);
    }

    // The same two fields in the footer do not help a scan, which reads the
    // lead-in first.
    static ONLY_IN_FOOTER: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[TAG],
        Some(FooterDescriptor::new("Foot", &[END, RAW])),
    ))];
    assert_eq!(refusal(custom(ONLY_IN_FOOTER)), REFUSAL);
}

fn layout_fields_need_a_name_a_length_and_a_source_of_their_type() {
    static NO_FIELDS: &[LayoutPartDescriptor] = &[segment_part(segment(&[], None))];
    assert_eq!(
        refusal(custom(NO_FIELDS)),
        "layout fields must not be empty"
    );

    static UNNAMED: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            TAG,
            END,
            RAW,
            field("", LayoutFieldType::U32, LayoutFieldSource::Caller),
        ],
        None,
    ))];
    assert_eq!(
        refusal(custom(UNNAMED)),
        "layout field name must not be empty"
    );

    static EMPTY_BYTES: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            TAG,
            END,
            RAW,
            field(
                "pad",
                LayoutFieldType::Bytes { len: 0 },
                LayoutFieldSource::Caller,
            ),
        ],
        None,
    ))];
    assert_eq!(
        refusal(custom(EMPTY_BYTES)),
        "layout field length must be non-zero"
    );

    const LITERAL_LENGTH: &str = "literal bytes length must match layout field length";
    static SHORT_LITERAL: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            field(
                "tag",
                LayoutFieldType::Bytes { len: 4 },
                LayoutFieldSource::LiteralBytes(b"SEG"),
            ),
            END,
            RAW,
        ],
        None,
    ))];
    assert_eq!(refusal(custom(SHORT_LITERAL)), LITERAL_LENGTH);
    // Literal bytes in a numeric field of the same width are refused by the
    // same rule.
    static LITERAL_IN_NUMBER: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            field(
                "tag",
                LayoutFieldType::U32,
                LayoutFieldSource::LiteralBytes(b"SEGM"),
            ),
            END,
            RAW,
        ],
        None,
    ))];
    assert_eq!(refusal(custom(LITERAL_IN_NUMBER)), LITERAL_LENGTH);

    static SIGNED_LITERAL: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            TAG,
            field(
                "bias",
                LayoutFieldType::I64,
                LayoutFieldSource::LiteralI64(-3),
            ),
            END,
            RAW,
        ],
        None,
    ))];
    accepted(custom(SIGNED_LITERAL));
    static SIGNED_IN_UNSIGNED: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            TAG,
            field(
                "bias",
                LayoutFieldType::U64,
                LayoutFieldSource::LiteralI64(3),
            ),
            END,
            RAW,
        ],
        None,
    ))];
    assert_eq!(
        refusal(custom(SIGNED_IN_UNSIGNED)),
        "literal i64 requires an i64 layout field"
    );

    static FINALIZED_BYTES: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            TAG,
            END,
            RAW,
            field(
                "len",
                LayoutFieldType::Bytes { len: 8 },
                finalize(LayoutAnchor::SegmentEnd, LayoutAnchor::SegmentStart),
            ),
        ],
        None,
    ))];
    assert_eq!(
        refusal(custom(FINALIZED_BYTES)),
        "finalized layout fields must be numeric"
    );

    static REPEATED: &[LayoutPartDescriptor] = &[segment_part(segment(
        &[
            TAG,
            END,
            RAW,
            field("end", LayoutFieldType::U32, LayoutFieldSource::Caller),
        ],
        None,
    ))];
    assert_eq!(refusal(custom(REPEATED)), "duplicate layout field name");
}

fn a_numeric_literal_must_fit_the_type_of_its_layout_field() {
    static FITS: &[LayoutPartDescriptor] = &[segment_part(segment(
        LEAD_IN,
        Some(FooterDescriptor::new(
            "Foot",
            &[field(
                "kind",
                LayoutFieldType::U8,
                LayoutFieldSource::LiteralU64(255),
            )],
        )),
    ))];
    accepted(custom(FITS));

    static ON_BYTES: &[LayoutPartDescriptor] = &[segment_part(segment(
        LEAD_IN,
        Some(FooterDescriptor::new(
            "Foot",
            &[field(
                "kind",
                LayoutFieldType::Bytes { len: 4 },
                LayoutFieldSource::LiteralU64(1),
            )],
        )),
    ))];
    static OUT_OF_RANGE: &[LayoutPartDescriptor] = &[segment_part(segment(
        LEAD_IN,
        Some(FooterDescriptor::new(
            "Foot",
            &[field(
                "kind",
                LayoutFieldType::U8,
                LayoutFieldSource::LiteralU64(256),
            )],
        )),
    ))];
    for parts in [ON_BYTES, OUT_OF_RANGE] {
        let result = custom(parts).validate();
        assert!(
            matches!(result, Err(Error::InvalidFormatSpec(_))),
            "{result:?}"
        );
    }
}

/// Runs each named rule. The name is printed before the rule runs, so the
/// output of a failing test ends with the rule that failed.
macro_rules! check_rules {
    ($($rule:ident),* $(,)?) => {
        $(
            println!("rule: {}", stringify!($rule));
            $rule();
        )*
    };
}

/// Rules of a format that keeps its records in the append log.
#[test]
fn log_format_rules() {
    check_rules!(
        an_extension_with_a_path_separator_is_refused,
        index_policies_that_follow_the_block_chain_are_refused_without_it,
        a_segment_chain_is_refused_without_a_record_checksum,
        header_slots_must_name_distinct_declared_log_blocks_of_a_native_layout,
        mark_tail_recovery_is_refused_where_the_tail_may_be_torn_or_linked,
        linked_commits_are_refused_with_storage_that_rewrites_records_in_place,
        a_hash_chain_is_refused_with_header_tails,
    );
}

/// Rules of block, field and identity descriptors.
#[test]
fn descriptor_rules() {
    check_rules!(
        block_and_field_descriptors_need_a_version_a_name_and_a_field_id,
        a_block_identity_may_be_declared_once,
    );
}

/// Rules of matrix blocks, their dimensions, commits, regions and residency.
#[test]
fn matrix_rules() {
    check_rules!(
        a_matrix_block_needs_its_descriptor_and_the_descriptor_a_matrix_block,
        matrix_dimensions_and_commit_categories_are_named_once_and_resolved,
        a_growing_dimension_needs_a_matrix_block_and_a_record_payload_limit,
        matrix_aux_regions_need_a_matrix_block_a_name_a_length_and_distinct_names,
        a_matrix_block_cannot_have_a_log_region_of_its_own,
        a_region_format_accepts_a_residency_declaration_that_keeps_every_block_resident,
    );
}

/// Rules of compression policies and per-block compression.
#[test]
fn compression_rules() {
    check_rules!(
        compression_lengths_and_header_modes_are_checked,
        a_block_compression_entry_is_declared_once_per_block,
    );
}

/// Rules of custom layouts: their parts, segments and fields.
#[test]
fn custom_layout_rules() {
    check_rules!(
        a_native_layout_declares_no_parts_and_a_custom_layout_at_least_one,
        a_custom_layout_refuses_native_matrix_commit_index_manifest_and_compression,
        layout_parts_are_named_and_named_once,
        free_standing_layout_parts_are_validated_like_the_parts_of_a_segment,
        a_layout_file_header_refuses_finalized_fields,
        every_part_of_a_layout_segment_is_named,
        a_layout_segment_needs_finalized_fields_a_scan_can_resolve,
        layout_fields_need_a_name_a_length_and_a_source_of_their_type,
        a_numeric_literal_must_fit_the_type_of_its_layout_field,
    );
}
