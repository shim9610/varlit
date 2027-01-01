//! The computed schema hash over the spec inputs a `varlit_format!`
//! declaration does not produce: layout parts that stand outside a segment,
//! signed literal fields and per-block compression. Each changes the hash,
//! and the pinned values are what existing files of such specs store.

use varlit::{
    BlockCompressionDescriptor, BlockDescriptor, BlockKind, CompressionAlgorithm,
    CompressionHeaderMode, CompressionLevel, Endian, FooterDescriptor, FormatSpec, IndexPolicy,
    IntegrityPolicy, LayoutAnchor, LayoutBytesSource, LayoutFieldDescriptor, LayoutFieldSource,
    LayoutFieldType, LayoutFinalize, LayoutPartDescriptor, LayoutPartKind, LayoutPlanFieldSource,
    LayoutPlanPartKind, LayoutSpec, LeadInDescriptor, ManifestPolicy, MetadataDescriptor,
    RawRegionDescriptor, ReadLimits, RecoveryPolicy, SegmentDescriptor, SegmentRepeat,
    VariableCompression,
};

fn spec_of(blocks: &'static [BlockDescriptor]) -> FormatSpec {
    FormatSpec::new(
        b"HASH",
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

const SEGMENT: LayoutPartDescriptor = LayoutPartDescriptor::new(
    "Seg",
    LayoutPartKind::Segment(SegmentDescriptor::new(
        "Seg",
        SegmentRepeat::UntilEof,
        LeadInDescriptor::new("Lead", &[TAG, END, RAW]),
        MetadataDescriptor::new("Meta", LayoutBytesSource::Caller),
        RawRegionDescriptor::new("Raw", LayoutBytesSource::Caller),
        None,
    )),
);

fn custom(parts: &'static [LayoutPartDescriptor]) -> FormatSpec {
    let spec = spec_of(&[]).with_layout(LayoutSpec::none_with_parts(parts));
    spec.validate().expect("the spec is one a file can have");
    spec
}

/// Every hash differs from every other.
#[track_caller]
fn assert_distinct(hashes: &[(&str, u64)]) {
    for (index, (name, hash)) in hashes.iter().enumerate() {
        for (other_name, other) in &hashes[index + 1..] {
            assert_ne!(hash, other, "{name} and {other_name} hash alike");
        }
    }
}

#[test]
fn each_free_standing_layout_part_changes_the_computed_hash() {
    static BASE: &[LayoutPartDescriptor] = &[SEGMENT];
    static LEAD_IN: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "P",
            LayoutPartKind::LeadIn(LeadInDescriptor::new("P", &[TAG])),
        ),
    ];
    static FOOTER: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "P",
            LayoutPartKind::Footer(FooterDescriptor::new("P", &[TAG])),
        ),
    ];
    static METADATA: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "P",
            LayoutPartKind::Metadata(MetadataDescriptor::new("P", LayoutBytesSource::Caller)),
        ),
    ];
    static RAW_REGION: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "P",
            LayoutPartKind::RawRegion(RawRegionDescriptor::new("P", LayoutBytesSource::Caller)),
        ),
    ];
    static RENAMED_INNER: &[LayoutPartDescriptor] = &[
        SEGMENT,
        LayoutPartDescriptor::new(
            "P",
            LayoutPartKind::RawRegion(RawRegionDescriptor::new("Q", LayoutBytesSource::Caller)),
        ),
    ];
    static ALL: &[LayoutPartDescriptor] = &[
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

    // The four single parts share one name and, where they have fields, the
    // same fields: only the kind of part tells them apart.
    let hashes = [
        ("segment only", custom(BASE).computed_schema_hash()),
        ("lead-in", custom(LEAD_IN).computed_schema_hash()),
        ("footer", custom(FOOTER).computed_schema_hash()),
        ("metadata", custom(METADATA).computed_schema_hash()),
        ("raw region", custom(RAW_REGION).computed_schema_hash()),
        (
            "renamed raw region",
            custom(RENAMED_INNER).computed_schema_hash(),
        ),
        ("all four", custom(ALL).computed_schema_hash()),
    ];
    assert_distinct(&hashes);
    assert_eq!(
        hashes.map(|(_, hash)| hash),
        [
            0x3657_aaa9_cee3_8c81,
            0xbaf1_0ec7_bff0_0903,
            0xd3d7_9328_bfa1_feb6,
            0x6e18_d40d_4f12_9119,
            0x6c89_f21c_32ba_969a,
            0x6c86_8e1c_32b7_b6d7,
            0x4d06_f567_0d45_0c97,
        ],
        "{hashes:#x?}"
    );

    // The resolved plan names each part by its kind too.
    let plan = custom(ALL).effective_layout();
    let kinds: Vec<&str> = plan
        .parts
        .iter()
        .map(|part| match &part.kind {
            LayoutPlanPartKind::FileHeader(_) => "file header",
            LayoutPlanPartKind::Segment(_) => "segment",
            LayoutPlanPartKind::LeadIn(group) => {
                assert_eq!((part.name.as_str(), group.name.as_str()), ("L", "L"));
                assert_eq!(group.fields.len(), 1);
                "lead-in"
            }
            LayoutPlanPartKind::Metadata(region) => {
                assert_eq!(region.name, "M");
                "metadata"
            }
            LayoutPlanPartKind::RawRegion(region) => {
                assert_eq!(region.name, "R");
                "raw region"
            }
            LayoutPlanPartKind::Footer(group) => {
                assert_eq!(group.name, "F");
                "footer"
            }
        })
        .collect();
    assert_eq!(
        kinds,
        ["segment", "lead-in", "metadata", "raw region", "footer"]
    );
}

#[test]
fn a_signed_literal_field_changes_the_computed_hash_with_its_value() {
    macro_rules! with_bias {
        ($name:ident, $source:expr) => {
            static $name: &[LayoutPartDescriptor] = &[LayoutPartDescriptor::new(
                "Seg",
                LayoutPartKind::Segment(SegmentDescriptor::new(
                    "Seg",
                    SegmentRepeat::UntilEof,
                    LeadInDescriptor::new(
                        "Lead",
                        &[TAG, field("bias", LayoutFieldType::I64, $source), END, RAW],
                    ),
                    MetadataDescriptor::new("Meta", LayoutBytesSource::Caller),
                    RawRegionDescriptor::new("Raw", LayoutBytesSource::Caller),
                    None,
                )),
            )];
        };
    }
    with_bias!(MINUS_FIVE, LayoutFieldSource::LiteralI64(-5));
    with_bias!(MINUS_SIX, LayoutFieldSource::LiteralI64(-6));
    with_bias!(PLUS_FIVE, LayoutFieldSource::LiteralI64(5));
    with_bias!(CALLER, LayoutFieldSource::Caller);

    let hashes = [
        ("-5", custom(MINUS_FIVE).computed_schema_hash()),
        ("-6", custom(MINUS_SIX).computed_schema_hash()),
        ("+5", custom(PLUS_FIVE).computed_schema_hash()),
        ("caller", custom(CALLER).computed_schema_hash()),
    ];
    assert_distinct(&hashes);
    assert_eq!(
        hashes.map(|(_, hash)| hash),
        [
            0xcb72_ee74_9492_e4f6,
            0xa3b5_bf54_c357_c303,
            0x196b_37bb_ee8b_23ab,
            0xb573_c358_fd5e_fffb,
        ],
        "{hashes:#x?}"
    );

    let plan = custom(MINUS_FIVE).effective_layout();
    let LayoutPlanPartKind::Segment(segment) = &plan.parts[0].kind else {
        panic!("the part is a segment");
    };
    assert_eq!(
        segment.lead_in.fields[1].source,
        LayoutPlanFieldSource::LiteralI64(-5)
    );
}

const PLAIN: u32 = 1;
const TEXT: u32 = 2;
const BLOB: u32 = 3;

static BLOCKS: &[BlockDescriptor] = &[
    BlockDescriptor::new(PLAIN, "Plain", 1, BlockKind::Fixed, &[]),
    BlockDescriptor::new(TEXT, "Text", 1, BlockKind::Variable, &[]),
    BlockDescriptor::new(BLOB, "Blob", 1, BlockKind::Variable, &[]),
];

const ZSTD: VariableCompression = VariableCompression::zstd(CompressionHeaderMode::RecordExplicit);

const fn tuned(
    level: CompressionLevel,
    min: u64,
    only_if_smaller: bool,
    max: u64,
) -> VariableCompression {
    VariableCompression::new(
        CompressionAlgorithm::Zstd,
        level,
        CompressionHeaderMode::RecordExplicit,
        min,
        only_if_smaller,
        max,
    )
}

#[test]
fn a_block_compression_override_changes_the_computed_hash_with_each_setting() {
    static TEXT_ZSTD: &[BlockCompressionDescriptor] =
        &[BlockCompressionDescriptor::new(TEXT, ZSTD)];
    static BLOB_ZSTD: &[BlockCompressionDescriptor] =
        &[BlockCompressionDescriptor::new(BLOB, ZSTD)];
    static BOTH: &[BlockCompressionDescriptor] = &[
        BlockCompressionDescriptor::new(TEXT, ZSTD),
        BlockCompressionDescriptor::new(BLOB, ZSTD),
    ];
    static BOTH_REVERSED: &[BlockCompressionDescriptor] = &[
        BlockCompressionDescriptor::new(BLOB, ZSTD),
        BlockCompressionDescriptor::new(TEXT, ZSTD),
    ];
    static BEST: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
        TEXT,
        tuned(
            CompressionLevel::Best,
            0,
            true,
            VariableCompression::DEFAULT_MAX_UNCOMPRESSED_LEN,
        ),
    )];
    static EXACT_19: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
        TEXT,
        tuned(
            CompressionLevel::Exact(19),
            0,
            true,
            VariableCompression::DEFAULT_MAX_UNCOMPRESSED_LEN,
        ),
    )];
    static EXACT_18: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
        TEXT,
        tuned(
            CompressionLevel::Exact(18),
            0,
            true,
            VariableCompression::DEFAULT_MAX_UNCOMPRESSED_LEN,
        ),
    )];
    static MIN_LEN: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
        TEXT,
        tuned(
            CompressionLevel::Default,
            64,
            true,
            VariableCompression::DEFAULT_MAX_UNCOMPRESSED_LEN,
        ),
    )];
    static ALWAYS: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
        TEXT,
        tuned(
            CompressionLevel::Default,
            0,
            false,
            VariableCompression::DEFAULT_MAX_UNCOMPRESSED_LEN,
        ),
    )];
    static MAX_LEN: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
        TEXT,
        tuned(CompressionLevel::Default, 0, true, 1024),
    )];

    let hash = |overrides: &'static [BlockCompressionDescriptor]| {
        let spec = spec_of(BLOCKS).with_block_compression(overrides);
        spec.validate().expect("the spec is one a file can have");
        spec.computed_schema_hash()
    };
    let hashes = [
        ("none", spec_of(BLOCKS).computed_schema_hash()),
        ("text", hash(TEXT_ZSTD)),
        ("blob", hash(BLOB_ZSTD)),
        ("both", hash(BOTH)),
        ("best", hash(BEST)),
        ("exact 19", hash(EXACT_19)),
        ("exact 18", hash(EXACT_18)),
        ("minimum length", hash(MIN_LEN)),
        ("always", hash(ALWAYS)),
        ("maximum length", hash(MAX_LEN)),
    ];
    assert_distinct(&hashes);
    // The order the overrides are declared in is not part of the format.
    assert_eq!(hash(BOTH), hash(BOTH_REVERSED));
    assert_eq!(
        hashes.map(|(_, hash)| hash),
        [
            0x3a6b_eaf3_d043_b45b,
            0xd478_fecc_370a_c1be,
            0x5682_5115_6fb2_28fd,
            0x714f_047d_4e2d_8a78,
            0x90ab_1bf5_5458_13ab,
            0x7526_8e74_fe34_672d,
            0x0141_37cd_5c36_5bb2,
            0xf27e_c7a2_dc8c_d3fe,
            0x49db_4a00_73de_49f7,
            0xece1_5451_f3f0_9b1e,
        ],
        "{hashes:#x?}"
    );
}
