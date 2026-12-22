#[path = "support/pages.rs"]
mod pages;

use std::collections::{BTreeMap, HashMap};
use std::fs::{OpenOptions, remove_file};
use std::io::Write;
#[cfg(feature = "integrity")]
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use varlit::{
    BlockDescriptor, BlockKind, CommitPolicy, CompressionHeaderMode, CompressionPolicy, Decoder,
    Encoder, Endian, Error, FieldDescriptor, FieldPresence, FormatSpec, IndexPolicy,
    IntegrityPolicy, ManifestPolicy, RecoveryPolicy, VariableCompression, VarlitBlock,
    VarlitDecode, VarlitEncode, VarlitMerge, VarlitMigration, WireType, WriterLockBreakPolicy,
    decode_from_slice, encode_to_vec, varlit_format,
};

use varlit::__private::{INDEX_BLOCK_ID, MANIFEST_BLOCK_ID};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 20, version = 1, kind = "fixed")]
struct ContractBlock {
    value: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 20, version = 2, kind = "fixed")]
struct ContractBlockV2 {
    value: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 22, version = 1, kind = "fixed")]
struct ForeignFixed {
    value: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 23, version = 1, kind = "variable", key = "id")]
struct ForeignUser {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 24, version = 1, kind = "variable")]
struct ForeignUserOp {
    #[varlit(field_id = 1)]
    name: String,
}

impl VarlitMerge for ForeignUser {
    type Op = ForeignUserOp;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.name = op.name;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 21, version = 1, kind = "variable")]
struct RichBlock {
    #[varlit(field_id = 1)]
    maybe: Option<u32>,
    #[varlit(field_id = 2)]
    fixed: [u16; 3],
    #[varlit(field_id = 3)]
    numbers: Vec<u16>,
    #[varlit(field_id = 4)]
    names: Vec<String>,
    #[varlit(field_id = 5)]
    bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 25, version = 1, kind = "variable")]
struct MapBlock {
    #[varlit(field_id = 1)]
    values: BTreeMap<String, u32>,
    #[varlit(field_id = 2)]
    hash_values: HashMap<String, u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PackedPair {
    left: u32,
    right: u32,
}

impl varlit::VarlitEmpty for PackedPair {
    fn empty() -> Self {
        Self { left: 0, right: 0 }
    }
}

impl VarlitEncode for PackedPair {
    const WIRE_TYPE: WireType = WireType::U64;
    // A hand-written codec must declare an identity that changes whenever its
    // emitted bytes change: WireType::U64 alone cannot separate this packing
    // from any other u64 packing. Changing the shift below must change this.
    const SCHEMA_ID: u64 = 0x5041_434b_5041_4952;

    fn encode_varlit(&self, encoder: &mut Encoder) -> varlit::Result<()> {
        let packed = (u64::from(self.left) << 32) | u64::from(self.right);
        packed.encode_varlit(encoder)
    }
}

impl VarlitDecode for PackedPair {
    const WIRE_TYPE: WireType = WireType::U64;
    const SCHEMA_ID: u64 = 0x5041_434b_5041_4952;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> varlit::Result<Self> {
        let packed = u64::decode_varlit(decoder)?;
        Ok(Self {
            left: (packed >> 32) as u32,
            right: packed as u32,
        })
    }
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 27, version = 1, kind = "fixed")]
struct CustomCodecBlock {
    packed: PackedPair,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 26, version = 1, kind = "variable")]
struct DefaultedBlock {
    #[varlit(field_id = 1, default)]
    value: u32,
}

varlit_format! {
    pub struct ContractFormat {
        magic: b"CONTRACT";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: 99;
        blocks: [ContractBlock, RichBlock, MapBlock, CustomCodecBlock];
    }
}

varlit_format! {
    pub struct CheckpointFormat {
        magic: b"CHECKPT";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        index: checkpoint_on_flush;
        blocks: [ContractBlock];
    }
}

varlit_format! {
    pub struct ManifestFormat {
        magic: b"MANIFEST";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: 77;
        manifest: embedded;
        blocks: [ContractBlock, RichBlock, DefaultedBlock];
    }
}

struct ContractMigration;

impl VarlitMigration<ContractBlock, ContractBlockV2> for ContractMigration {
    fn migrate(from: ContractBlock) -> varlit::Result<ContractBlockV2> {
        Ok(ContractBlockV2 { value: from.value })
    }
}

#[cfg(feature = "integrity")]
varlit_format! {
    pub struct CrcFormat {
        magic: b"CRC";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        integrity: crc32;
        blocks: [ContractBlock];
    }
}

/// The record count the checkpoint-format tests write: enough that a writer
/// which still checkpointed (the old floor was 16) would have done so.
const CHECKPOINT_MIN_RECORDS: u32 = 16;

#[test]
fn header_contract_rejects_version_endian_and_schema_mismatch() -> varlit::Result<()> {
    let path = temp_path("header");
    cleanup(&path);

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 7 })?;
        file.flush()?;
    }

    let mut bad_version = ContractFormat::spec();
    bad_version = bad_version.with_version(2);
    assert!(matches!(
        bad_version.open_readonly(&path),
        Err(Error::FormatVersionMismatch {
            expected: 2,
            actual: 1
        })
    ));

    let mut bad_endian = ContractFormat::spec();
    bad_endian = bad_endian.with_endian(Endian::Big);
    assert!(matches!(
        bad_endian.open_readonly(&path),
        Err(Error::EndianMismatch { .. })
    ));

    let mut bad_schema = ContractFormat::spec();
    bad_schema = bad_schema.with_schema_hash(100);
    assert!(matches!(
        bad_schema.open_readonly(&path),
        Err(Error::SchemaHashMismatch {
            expected: 100,
            actual: 99
        })
    ));

    cleanup(&path);
    Ok(())
}

#[test]
fn typed_read_rejects_unexpected_block_version() -> varlit::Result<()> {
    let path = temp_path("block_version");
    cleanup(&path);

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 42 })?;
        file.flush()?;
    }

    let file = ContractFormat::open_readonly(&path)?;
    assert!(matches!(
        crate::pages::all_blocks!(file, ContractBlockV2),
        Err(Error::BlockVersionMismatch {
            block_id: 20,
            expected: 1,
            actual: 2
        })
    ));

    cleanup(&path);
    Ok(())
}

#[test]
fn write_apis_enforce_registry_membership_and_version() -> varlit::Result<()> {
    let path = temp_path("write_registry");
    cleanup(&path);

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 1 })?;

        assert!(matches!(
            file.push(&ForeignFixed { value: 2 }),
            Err(Error::UnregisteredBlock(22))
        ));
        assert!(matches!(
            file.push(&ContractBlockV2 { value: 2 }),
            Err(Error::BlockVersionMismatch {
                block_id: 20,
                expected: 1,
                actual: 2
            })
        ));
        assert!(matches!(
            file.replace_fixed(0, &ContractBlockV2 { value: 3 }),
            Err(Error::BlockVersionMismatch {
                block_id: 20,
                expected: 1,
                actual: 2
            })
        ));
        assert!(matches!(
            file.replace_rewrite(0, &ForeignFixed { value: 3 }),
            Err(Error::UnregisteredBlock(22))
        ));
        assert!(matches!(
            file.delete::<ForeignUser>(&1),
            Err(Error::UnregisteredBlock(23))
        ));
        assert!(matches!(
            file.push_op::<ForeignUser>(
                &1,
                &ForeignUserOp {
                    name: "x".to_string()
                }
            ),
            Err(Error::UnregisteredBlock(23))
        ));
    }

    cleanup(&path);
    Ok(())
}

#[test]
fn rich_codec_roundtrips_options_arrays_sequences_and_bytes() -> varlit::Result<()> {
    let path = temp_path("rich_codec");
    cleanup(&path);
    let value = RichBlock {
        maybe: Some(9),
        fixed: [1, 2, 3],
        numbers: vec![5, 8, 13],
        names: vec!["alpha".to_string(), "beta".to_string()],
        bytes: vec![1, 3, 3, 7],
    };

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&value)?;
        file.flush()?;
    }

    let file = ContractFormat::open_readonly(&path)?;
    assert_eq!(
        opt(|o| crate::pages::all_blocks!(file, RichBlock)?.get(0, o))?,
        Some(value)
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn map_codec_roundtrips_in_canonical_key_order() -> varlit::Result<()> {
    let path = temp_path("map_codec");
    cleanup(&path);
    let value = MapBlock {
        values: BTreeMap::from([
            ("bravo".to_string(), 2),
            ("alpha".to_string(), 1),
            ("charlie".to_string(), 3),
        ]),
        hash_values: HashMap::from([
            ("bravo".to_string(), 2),
            ("alpha".to_string(), 1),
            ("charlie".to_string(), 3),
        ]),
    };
    let mut left = HashMap::new();
    left.insert("bravo".to_string(), 2u32);
    left.insert("alpha".to_string(), 1u32);
    left.insert("charlie".to_string(), 3u32);
    let mut right = HashMap::new();
    right.insert("charlie".to_string(), 3u32);
    right.insert("alpha".to_string(), 1u32);
    right.insert("bravo".to_string(), 2u32);
    assert_eq!(
        encode_to_vec(&left, Endian::Little)?,
        encode_to_vec(&right, Endian::Little)?
    );

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&value)?;
        file.flush()?;
    }

    let file = ContractFormat::open_readonly(&path)?;
    assert_eq!(
        opt(|o| crate::pages::all_blocks!(file, MapBlock)?.get(0, o))?,
        Some(value)
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn user_defined_codec_type_roundtrips_as_block_field() -> varlit::Result<()> {
    let path = temp_path("custom_codec");
    cleanup(&path);
    let value = CustomCodecBlock {
        packed: PackedPair {
            left: 0xCAFE_BABE,
            right: 0x0123_4567,
        },
    };

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&value)?;
        file.flush()?;
    }

    let file = ContractFormat::open_readonly(&path)?;
    assert_eq!(
        opt(|o| crate::pages::all_blocks!(file, CustomCodecBlock)?.get(0, o))?,
        Some(value)
    );
    assert_eq!(
        <CustomCodecBlock as VarlitBlock>::FIELDS[0].wire_type,
        WireType::U64
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn variable_unknown_field_policy_is_skip_known_wire_reject_unknown_wire() -> varlit::Result<()> {
    let value = RichBlock {
        maybe: None,
        fixed: [1, 2, 3],
        numbers: vec![10, 20],
        names: vec!["known".to_string()],
        bytes: vec![7, 8, 9],
    };
    let mut encoded = encode_to_vec(&value, Endian::Little)?;
    let future_payload = encode_to_vec(&"future".to_string(), Endian::Little)?;
    append_raw_field(&mut encoded, 9_999, WireType::String, &future_payload);
    assert_eq!(
        decode_from_slice::<RichBlock>(&encoded, Endian::Little)?,
        value
    );

    append_raw_field_header(&mut encoded, 10_000, u16::MAX, 0);
    assert!(matches!(
        decode_from_slice::<RichBlock>(&encoded, Endian::Little),
        Err(Error::UnknownWireType(u16::MAX))
    ));
    Ok(())
}

#[test]
fn metadata_is_written_and_no_checkpoint_is() -> varlit::Result<()> {
    let path = temp_path("metadata_checkpoint");
    cleanup(&path);

    {
        let mut file = CheckpointFormat::create(&path)?;
        file.write_metadata("creator", b"varlit")?;
        file.write_metadata("creator", b"varlit-2")?;
        for value in 0..CHECKPOINT_MIN_RECORDS {
            file.push(&ContractBlock { value })?;
        }
        file.flush()?;
    }

    let file = CheckpointFormat::open_readonly(&path)?;
    assert_eq!(file.metadata("creator")?, Some(b"varlit-2".to_vec()));
    assert_eq!(file.all_metadata()?.len(), 2);
    // A writer no longer serializes its index into the file.
    assert!(
        !crate::pages::all_entries!(file)
            .iter()
            .any(|entry| entry.block_id() == INDEX_BLOCK_ID)
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn embedded_manifest_is_optional_and_retrievable() -> varlit::Result<()> {
    let absent_path = temp_path("manifest_absent");
    let present_path = temp_path("manifest_present");
    cleanup(&absent_path);
    cleanup(&present_path);

    {
        let mut file = ContractFormat::create(&absent_path)?;
        file.push(&ContractBlock { value: 3 })?;
        file.flush()?;
    }
    let file = ContractFormat::open_readonly(&absent_path)?;
    assert_eq!(file.schema_manifest()?, None);

    {
        let mut file = ManifestFormat::create(&present_path)?;
        assert!(
            crate::pages::all_entries!(file)
                .iter()
                .any(|entry| entry.block_id() == MANIFEST_BLOCK_ID)
        );
        file.push(&ContractBlock { value: 4 })?;
        file.flush()?;
    }
    let file = ManifestFormat::open_readonly(&present_path)?;
    let manifest = file.schema_manifest()?.expect("embedded manifest");
    assert_eq!(manifest.payload_version, 5);
    assert_eq!(manifest.format_version, 1);
    assert_eq!(manifest.endian, Endian::Little);
    assert_eq!(manifest.schema_hash, 77);
    assert_eq!(manifest.extension, None);
    assert_eq!(manifest.manifest_policy, ManifestPolicy::Embedded);
    assert_eq!(manifest.commit_policy, CommitPolicy::None);
    assert_eq!(manifest.compression_policy, CompressionPolicy::None);
    assert_eq!(manifest.blocks.len(), 3);
    assert_eq!(manifest.blocks[0].id, ContractBlock::ID);
    assert_eq!(manifest.blocks[0].version, ContractBlock::VERSION);
    assert_eq!(manifest.blocks[0].fields.len(), 1);
    assert_eq!(manifest.blocks[0].fields[0].id, 1);
    assert_eq!(manifest.blocks[0].fields[0].name, "value");
    assert_eq!(manifest.blocks[0].fields[0].wire_type, WireType::U32);
    assert_eq!(
        manifest.blocks[0].fields[0].presence,
        FieldPresence::Required
    );
    let defaulted = manifest
        .blocks
        .iter()
        .find(|block| block.id == DefaultedBlock::ID)
        .expect("defaulted block manifest entry");
    assert_eq!(defaulted.fields.len(), 1);
    assert_eq!(defaulted.fields[0].presence, FieldPresence::Defaulted);
    assert_eq!(
        opt(|o| crate::pages::all_blocks!(file, ContractBlock)?.get(0, o))?,
        Some(ContractBlock { value: 4 })
    );

    cleanup(&absent_path);
    cleanup(&present_path);
    Ok(())
}

#[test]
fn schema_debug_dump_and_hash_are_stable_and_field_aware() {
    let spec = ManifestFormat::spec();
    let hash = spec.computed_schema_hash();
    assert_ne!(hash, 0);
    assert_eq!(hash, ManifestFormat::spec().computed_schema_hash());

    let mut repinned = spec;
    repinned = repinned.with_schema_hash(hash.wrapping_add(1));
    assert_eq!(repinned.computed_schema_hash(), hash);

    let mut versioned = spec;
    versioned = versioned.with_version(spec.version() + 1);
    assert_ne!(versioned.computed_schema_hash(), hash);

    let dump = spec.schema_debug_dump();
    assert!(dump.contains("block 20 ContractBlock v1 Fixed"));
    assert!(dump.contains("field 1 value U32 Required"));
    assert!(dump.contains("field 1 value U32 Defaulted"));
}

#[test]
fn explicit_migration_reads_source_version_while_normal_read_rejects_mismatch() -> varlit::Result<()>
{
    let path = temp_path("migration");
    cleanup(&path);

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 15 })?;
        file.flush()?;
    }

    let file = ContractFormat::open_readonly(&path)?;
    assert!(matches!(
        crate::pages::all_blocks!(file, ContractBlockV2),
        Err(Error::BlockVersionMismatch {
            block_id: 20,
            expected: 1,
            actual: 2
        })
    ));
    assert_eq!(
        file.blocks_migrated::<ContractBlock, ContractBlockV2, ContractMigration>()?,
        vec![ContractBlockV2 { value: 15 }]
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn strict_open_rejects_and_recover_truncates_partial_tail() -> varlit::Result<()> {
    let path = temp_path("recover_tail");
    cleanup(&path);

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 1 })?;
        file.push(&ContractBlock { value: 2 })?;
        file.flush()?;
    }

    let original_len = std::fs::metadata(&path)?.len();
    append_partial_record_header(&path)?;
    let corrupt_len = std::fs::metadata(&path)?.len();
    let recovering_spec = ContractFormat::spec().with_recovery_policy(RecoveryPolicy::TruncateTail);
    assert!(matches!(
        recovering_spec.open(&path),
        Err(Error::CorruptTail { .. })
    ));
    assert_eq!(std::fs::metadata(&path)?.len(), corrupt_len);
    let readonly = recovering_spec.open_readonly(&path)?;
    assert_eq!(crate::pages::all_blocks!(readonly, ContractBlock)?.len(), 2);
    drop(readonly);
    assert_eq!(std::fs::metadata(&path)?.len(), corrupt_len);

    {
        let (file, report) = recovering_spec.open_recover_with_report(&path)?;
        assert_eq!(report.original_len, original_len + 4);
        assert_eq!(report.recovered_len, original_len);
        assert_eq!(report.records_preserved, 2);
        assert_eq!(crate::pages::all_blocks!(file, ContractBlock)?.len(), 2);
    }

    append_incomplete_payload(&path)?;
    assert!(matches!(
        ContractFormat::open_readonly(&path),
        Err(Error::CorruptTail { .. })
    ));
    let (_file, report) = recovering_spec.open_recover_with_report(&path)?;
    assert_eq!(report.recovered_len, original_len);

    cleanup(&path);
    Ok(())
}

#[cfg(feature = "integrity")]
#[test]
fn crc_integrity_detects_payload_tampering() -> varlit::Result<()> {
    let path = temp_path("crc");
    cleanup(&path);

    let payload_offset = {
        let mut file = CrcFormat::create(&path)?;
        file.push(&ContractBlock { value: 123 })?;
        file.flush()?;
        crate::pages::all_entries!(file)[0].payload_offset()
    };

    tamper_byte(&path, payload_offset)?;
    // Declaring AtOpen keeps the original contract: damage announced while
    // opening. IntegrityVerification::DEFAULT is now OnDemand, which moves the
    // announcement to the read rather than losing it -- asserted below.
    let eager = CrcFormat::spec().with_read_limits(
        varlit::ReadLimits::MISSING
            .with_integrity_verification(varlit::IntegrityVerification::AtOpen),
    );
    assert!(matches!(
        varlit::VarlitFile::open_readonly(eager, &path),
        Err(Error::ChecksumMismatch { .. })
    ));
    let lazy = CrcFormat::open_readonly(&path)?;
    assert!(matches!(
        opt(|o| crate::pages::all_blocks!(lazy, ContractBlock)?.get(0, o)),
        Err(Error::ChecksumMismatch { .. })
    ));
    drop(lazy);
    // Recovery verifies whatever the policy says: the checksum mismatch is the
    // evidence TruncateTail truncates on, so this must hold under the default.
    let recovering_spec = CrcFormat::spec().with_recovery_policy(RecoveryPolicy::TruncateTail);
    assert!(matches!(
        recovering_spec.open_recover_with_report(&path),
        Err(Error::ChecksumMismatch { .. })
    ));

    cleanup(&path);
    Ok(())
}

#[test]
fn format_spec_validation_rejects_bad_specs() {
    static DUPLICATE_FIELDS: &[FieldDescriptor] = &[
        FieldDescriptor::new(1, "a", WireType::U32, FieldPresence::Required),
        FieldDescriptor::new(1, "b", WireType::U64, FieldPresence::Required),
    ];
    static BLOCKS: &[BlockDescriptor] = &[BlockDescriptor::new(
        0xFFFF_FF00,
        "bad",
        1,
        BlockKind::Fixed,
        &[],
    )];
    static FIELD_BLOCKS: &[BlockDescriptor] = &[BlockDescriptor::new(
        30,
        "bad-fields",
        1,
        BlockKind::Variable,
        DUPLICATE_FIELDS,
    )];

    assert!(matches!(
        FormatSpec::new(
            b"",
            1,
            Endian::Little,
            0,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            &[],
        )
        .validate(),
        Err(Error::InvalidFormatSpec(_))
    ));

    assert!(matches!(
        FormatSpec::new(
            b"BAD",
            1,
            Endian::Little,
            0,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            BLOCKS,
        )
        .validate(),
        Err(Error::InvalidFormatSpec(_))
    ));

    assert!(matches!(
        FormatSpec::new(
            b"BADFIELD",
            1,
            Endian::Little,
            0,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            FIELD_BLOCKS,
        )
        .validate(),
        Err(Error::InvalidFormatSpec("duplicate field id"))
    ));

    assert!(matches!(
        FormatSpec::new(
            b"BADEXT",
            1,
            Endian::Little,
            0,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            &[],
        )
        .with_extension(Some(""))
        .validate(),
        Err(Error::InvalidFormatSpec("extension must not be empty"))
    ));

    assert!(matches!(
        FormatSpec::new(
            b"BADCONTRACT",
            1,
            Endian::Little,
            1,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            &[],
        )
        .with_compression_policy(CompressionPolicy::VariableBlocks(
            VariableCompression::zstd(CompressionHeaderMode::FormatContract,)
        ))
        .validate(),
        Err(Error::InvalidFormatSpec(
            "format contract compression requires schema_hash to equal computed_schema_hash"
        ))
    ));
}

#[test]
fn format_spec_builder_matches_direct_spec_construction() -> varlit::Result<()> {
    static BLOCKS: &[BlockDescriptor] = &[BlockDescriptor::new(
        ContractBlock::ID,
        "ContractBlock",
        ContractBlock::VERSION,
        BlockKind::Fixed,
        ContractBlock::FIELDS,
    )];

    let spec = FormatSpec::builder()
        .magic(b"BUILDER")
        .version(7)
        .endian(Endian::Big)
        .schema_hash(1234)
        .extension(Some("vbf"))
        .index_policy(IndexPolicy::CheckpointOnFlush)
        .integrity_policy(IntegrityPolicy::None)
        .recovery_policy(RecoveryPolicy::TruncateTail)
        .manifest_policy(ManifestPolicy::Embedded)
        .blocks(BLOCKS)
        .build()?;

    assert_eq!(spec.magic(), b"BUILDER");
    assert_eq!(spec.version(), 7);
    assert_eq!(spec.endian(), Endian::Big);
    assert_eq!(spec.schema_hash(), 1234);
    assert_eq!(spec.extension(), Some("vbf"));
    assert_eq!(spec.index_policy(), IndexPolicy::CheckpointOnFlush);
    assert_eq!(spec.recovery_policy(), RecoveryPolicy::TruncateTail);
    assert_eq!(spec.manifest_policy(), ManifestPolicy::Embedded);
    assert_eq!(spec.blocks()[0].id, ContractBlock::ID);
    assert!(matches!(
        FormatSpec::builder().build(),
        Err(Error::InvalidFormatSpec("missing magic"))
    ));

    Ok(())
}

// A generated format that sets the matrix, aux, header-slot and liveness
// parts of a spec, so rebuilding it through the builder exercises every
// builder setter with a non-default value.
varlit_format! {
    pub format BuilderMirrorGrid {
        magic: b"BLDMIRR1";
        version: 1;
        endian: little;
        schema_hash: computed;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        header_slots {
            capacity: 256;
            integrity: rolling;
            blocks: [MirrorNote];
        }
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        aux { thumbnail: 16, }
        blocks {
            matrix MirrorCell(id = 1, dims = [row, col], category = data) { value: u64, }
            variable MirrorNote(id = 2) { text: String, }
        }
    }
}

// A generated keyed format that declares its ring, ring growth and device
// flush, so the builder's keyed-storage and ring setters are exercised too.
varlit_format! {
    pub format BuilderMirrorKeyed {
        magic: b"BLDMIRK1";
        version: 1;
        endian: little;
        schema_hash: computed;
        keyed_storage: in_place(free_space = 3%);
        ring_bytes: 4_194_304;
        ring_growth: 40;
        device_flush: os;
        blocks {
            variable MirrorProfile(id = 1, key = [user]) { user: String, bio: String, }
        }
    }
}

/// Rebuilds `spec` field by field through `FormatSpecBuilder`.
fn rebuilt_through_builder(spec: FormatSpec) -> varlit::Result<FormatSpec> {
    let mut builder = FormatSpec::builder()
        .magic(spec.magic())
        .version(spec.version())
        .endian(spec.endian())
        .schema_hash(spec.schema_hash())
        .extension(spec.extension())
        .index_policy(spec.index_policy())
        .commit_policy(spec.commit_policy())
        .header_slots(spec.header_slots())
        .liveness_policy(spec.liveness_policy())
        .integrity_policy(spec.integrity_policy())
        .recovery_policy(spec.recovery_policy())
        .manifest_policy(spec.manifest_policy())
        .compression_policy(spec.compression_policy())
        .block_compression(spec.block_compression())
        .block_residency(spec.block_residency())
        .blocks(spec.blocks())
        .matrix_spec(
            spec.matrix_dimensions(),
            spec.matrix_commits(),
            spec.matrix_blocks(),
        )
        .matrix_aux(spec.matrix_aux())
        .block_identities(spec.block_identities())
        .layout(spec.layout())
        .read_limits(spec.read_limits())
        .ring_growth_percent(spec.ring_growth_percent())
        .anchors(spec.effective_anchors())
        .device_flush(spec.device_flush());
    if let Some(bytes) = spec.ring_bytes() {
        builder = builder.ring_bytes(bytes);
    }
    if let Some(storage) = spec.keyed_storage() {
        builder = builder.keyed_storage(storage);
    }
    if let Some(growing) = spec.growing_matrix() {
        builder = builder.growing_matrix_dimension(growing.name, growing.rows_per_chunk);
    }
    builder.build()
}

#[test]
fn format_spec_builder_reproduces_every_setting_of_a_generated_spec() -> varlit::Result<()> {
    let grid = BuilderMirrorGrid::spec();
    let growing = grid
        .with_growing_matrix_dimension("row", 4)
        .with_resource_limits(varlit::ReadLimits::STANDARD);
    let keyed = BuilderMirrorKeyed::spec();
    let unanchored = ContractFormat::spec().with_anchors(varlit::AnchorPolicy::NONE);
    let small_anchors = ContractFormat::spec().with_anchors(varlit::AnchorPolicy::every(16, true));
    for (name, spec) in [
        ("matrix with aux, header slots and liveness", grid),
        ("growing matrix", growing),
        ("plain log", ContractFormat::spec()),
        (
            "keyed storage, ring bytes, ring growth, device flush",
            keyed,
        ),
        ("no anchors", unanchored),
        ("small anchors", small_anchors),
    ] {
        spec.validate()?;
        let rebuilt = rebuilt_through_builder(spec)?;
        assert_eq!(format!("{rebuilt:?}"), format!("{spec:?}"), "{name}");
        assert_eq!(
            rebuilt.computed_schema_hash(),
            spec.computed_schema_hash(),
            "{name}"
        );
    }
    assert!(!grid.header_slots().blocks.is_empty());
    assert_eq!(grid.matrix_aux().len(), 1);
    assert!(keyed.keyed_storage().is_some());
    assert_eq!(keyed.ring_bytes(), Some(4_194_304));
    assert_eq!(keyed.ring_growth_percent(), 40);
    assert_eq!(keyed.device_flush(), varlit::DeviceFlush::Os);
    assert!(!unanchored.effective_anchors().is_anchored());

    Ok(())
}

#[test]
fn writer_lock_metadata_is_inspectable_and_default_open_refuses() -> varlit::Result<()> {
    let path = temp_path("writer_lock_metadata");
    cleanup(&path);

    assert_eq!(ContractFormat::spec().inspect_writer_lock(&path)?, None);

    let file = ContractFormat::create(&path)?;
    let info = ContractFormat::spec()
        .inspect_writer_lock(&path)?
        .expect("writer lock");
    assert_eq!(info.path, writer_lock_path(&path));
    assert_eq!(info.target_path, absolute_test_path(&path)?);
    assert_eq!(info.process_id, std::process::id());
    assert!(info.created_unix_ms > 0);
    assert!(matches!(
        ContractFormat::open(&path),
        Err(Error::WriterLockHeld(_))
    ));
    assert!(matches!(
        ContractFormat::create(&path),
        Err(Error::WriterLockHeld(_))
    ));
    assert!(matches!(
        ContractFormat::open_recover(&path),
        Err(Error::WriterLockHeld(_))
    ));
    assert!(matches!(
        ContractFormat::spec().open_with_lock_policy(&path, WriterLockBreakPolicy::Refuse),
        Err(Error::WriterLockHeld(_))
    ));
    assert!(matches!(
        ContractFormat::spec().open_with_lock_policy(
            &path,
            WriterLockBreakPolicy::BreakIfOlderThan(Duration::ZERO)
        ),
        Err(Error::WriterLockBreakRefused(_))
    ));

    drop(file);
    assert_eq!(ContractFormat::spec().inspect_writer_lock(&path)?, None);
    cleanup(&path);
    Ok(())
}

#[test]
fn explicit_age_based_lock_break_is_opt_in() -> varlit::Result<()> {
    let path = temp_path("writer_lock_break_age");
    cleanup(&path);

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 88 })?;
        file.flush()?;
    }

    write_test_lock(&path, std::process::id(), current_unix_time_ms())?;
    assert!(matches!(
        ContractFormat::spec().open_with_lock_policy(
            &path,
            WriterLockBreakPolicy::BreakIfOlderThan(Duration::MAX)
        ),
        Err(Error::WriterLockBreakRefused(_))
    ));
    assert!(writer_lock_path(&path).exists());

    write_test_lock(&path, 0, 0)?;
    {
        let file = ContractFormat::spec().open_with_lock_policy(
            &path,
            WriterLockBreakPolicy::BreakIfOlderThan(Duration::ZERO),
        )?;
        assert_eq!(
            opt(|o| crate::pages::all_blocks!(file, ContractBlock)?.get(0, o))?,
            Some(ContractBlock { value: 88 })
        );
        let info = ContractFormat::spec()
            .inspect_writer_lock(&path)?
            .expect("replacement writer lock");
        assert_eq!(info.process_id, std::process::id());
    }

    cleanup(&path);
    Ok(())
}

#[test]
fn stale_lock_can_be_cleared_without_opening_the_data_file() -> varlit::Result<()> {
    let path = temp_path("writer_lock_clear_without_open");
    cleanup(&path);

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 144 })?;
        file.flush()?;
    }

    write_test_lock(&path, std::process::id(), current_unix_time_ms())?;
    assert!(matches!(
        ContractFormat::clear_stale_writer_lock(&path, WriterLockBreakPolicy::BreakIfProcessAbsent),
        Err(Error::WriterLockBreakRefused(_))
    ));
    assert!(writer_lock_path(&path).exists());

    let mut child = Command::new(std::env::current_exe()?)
        .arg("--list")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let exited_process = child.id();
    assert!(child.wait()?.success());
    write_test_lock(&path, exited_process, current_unix_time_ms())?;
    ContractFormat::clear_stale_writer_lock(&path, WriterLockBreakPolicy::BreakIfProcessAbsent)?;
    drop(child);
    assert_eq!(ContractFormat::spec().inspect_writer_lock(&path)?, None);
    assert_eq!(
        opt(
            |o| crate::pages::all_blocks!(ContractFormat::open_readonly(&path)?, ContractBlock)?
                .get(0, o)
        )?,
        Some(ContractBlock { value: 144 })
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn concurrent_stale_lock_recovery_allows_exactly_one_writer() -> varlit::Result<()> {
    const WORKERS: usize = 16;

    let path = temp_path("writer_lock_concurrent_recovery");
    cleanup(&path);
    drop(ContractFormat::create(&path)?);
    write_test_lock(&path, 0, 0)?;

    let start = Arc::new(Barrier::new(WORKERS + 1));
    let finish = Arc::new(Barrier::new(WORKERS + 1));
    let successes = Arc::new(AtomicUsize::new(0));
    let mut workers = Vec::with_capacity(WORKERS);
    for _ in 0..WORKERS {
        let path = path.clone();
        let start = Arc::clone(&start);
        let finish = Arc::clone(&finish);
        let successes = Arc::clone(&successes);
        workers.push(std::thread::spawn(move || {
            start.wait();
            let writer = ContractFormat::spec().open_with_lock_policy(
                &path,
                WriterLockBreakPolicy::BreakIfOlderThan(Duration::ZERO),
            );
            match &writer {
                Ok(_) => {
                    successes.fetch_add(1, Ordering::SeqCst);
                }
                Err(error) => assert!(matches!(error, Error::WriterLockBreakRefused(_))),
            }
            finish.wait();
            drop(writer);
        }));
    }

    start.wait();
    finish.wait();
    for worker in workers {
        worker.join().expect("lock recovery worker");
    }
    assert_eq!(successes.load(Ordering::SeqCst), 1);
    assert_eq!(ContractFormat::spec().inspect_writer_lock(&path)?, None);

    cleanup(&path);
    Ok(())
}

#[test]
fn malformed_writer_lock_is_reported_and_not_broken() -> varlit::Result<()> {
    let path = temp_path("writer_lock_malformed");
    cleanup(&path);

    {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 1 })?;
        file.flush()?;
    }

    let lock = writer_lock_path(&path);
    std::fs::write(&lock, b"not a varlit lock")?;
    assert!(matches!(
        ContractFormat::spec().inspect_writer_lock(&path),
        Err(Error::WriterLockMalformed(_))
    ));
    assert!(matches!(
        ContractFormat::spec().open_with_lock_policy(
            &path,
            WriterLockBreakPolicy::BreakIfOlderThan(Duration::ZERO)
        ),
        Err(Error::WriterLockMalformed(_))
    ));
    assert!(lock.exists());

    cleanup(&path);
    Ok(())
}

#[test]
fn a_marker_cut_short_by_a_crash_is_broken_by_an_explicit_policy() -> varlit::Result<()> {
    let path = temp_path("writer_lock_torn");
    cleanup(&path);
    let lock = writer_lock_path(&path);
    let marker = {
        let mut file = ContractFormat::create(&path)?;
        file.push(&ContractBlock { value: 7 })?;
        file.flush()?;
        std::fs::read(&lock)?
    };
    assert!(marker.len() > 16);

    // The kill lands inside the marker write: either only its leading part
    // reached the disk, or its length did and its bytes did not. The cut is
    // inside the timestamp line. A cut inside the last line (the target
    // path) still parses, with its pid and timestamp whole, and is judged by
    // the policy like any marker; where half the marker falls depends on the
    // length of the path, so the cut is not placed by halving.
    let cut = marker
        .windows(b"created_unix_ms=".len())
        .position(|window| window == b"created_unix_ms=")
        .expect("the marker has a timestamp line")
        + b"created_unix_ms=".len()
        + 3;
    let mut zero_filled = marker[..cut].to_vec();
    zero_filled.resize(marker.len(), 0);
    // Or only its later part did, after zeros where the beginning was.
    let mut tail_only = vec![0; cut];
    tail_only.extend_from_slice(&marker[cut..]);
    for torn in [&marker[..cut], &zero_filled[..], &tail_only[..]] {
        std::fs::write(&lock, torn)?;
        assert!(matches!(
            ContractFormat::open(&path),
            Err(Error::WriterLockHeld(_))
        ));
        assert!(matches!(
            ContractFormat::spec().inspect_writer_lock(&path),
            Err(Error::WriterLockMalformed(_))
        ));
        ContractFormat::clear_stale_writer_lock(
            &path,
            WriterLockBreakPolicy::BreakIfProcessAbsent,
        )?;
        assert_eq!(ContractFormat::spec().inspect_writer_lock(&path)?, None);

        std::fs::write(&lock, torn)?;
        let mut writer = ContractFormat::spec().open_with_lock_policy(
            &path,
            WriterLockBreakPolicy::BreakIfOlderThan(Duration::from_secs(3600)),
        )?;
        writer.push(&ContractBlock { value: 8 })?;
        writer.flush()?;
        drop(writer);
        assert_eq!(ContractFormat::spec().inspect_writer_lock(&path)?, None);
    }
    assert_eq!(
        crate::pages::all_blocks!(ContractFormat::open_readonly(&path)?, ContractBlock)?.len(),
        4
    );

    cleanup(&path);
    Ok(())
}

fn append_partial_record_header(path: &Path) -> varlit::Result<()> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    file.write_all(&[1, 2, 3, 4])?;
    Ok(())
}

fn append_incomplete_payload(path: &Path) -> varlit::Result<()> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    file.write_all(&20u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&0u16.to_le_bytes())?;
    file.write_all(&99u64.to_le_bytes())?;
    file.write_all(&100u64.to_le_bytes())?;
    file.write_all(&0u32.to_le_bytes())?;
    file.write_all(&0u32.to_le_bytes())?;
    file.write_all(&[0xAA])?;
    Ok(())
}

#[cfg(feature = "integrity")]
fn tamper_byte(path: &Path, offset: u64) -> varlit::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut byte = [0; 1];
    file.read_exact(&mut byte)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(&[byte[0] ^ 0xFF])?;
    Ok(())
}

struct TempPath {
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl std::ops::Deref for TempPath {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

impl AsRef<Path> for TempPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

fn temp_path(name: &str) -> TempPath {
    let dir = tempfile::tempdir().expect("create per-test temp directory");
    let path = dir
        .path()
        .join(format!("varlit_policy_{name}_{}.vrv", std::process::id()));
    TempPath { path, _dir: dir }
}

fn writer_lock_path(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    PathBuf::from(lock)
}

fn write_test_lock(path: &Path, process_id: u32, created_unix_ms: u64) -> varlit::Result<()> {
    std::fs::write(
        writer_lock_path(path),
        format!(
            "varve-lock-v1\npid={process_id}\ncreated_unix_ms={created_unix_ms}\ntarget={}\n",
            absolute_test_path(path)?.display()
        ),
    )?;
    Ok(())
}

fn absolute_test_path(path: &Path) -> varlit::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn current_unix_time_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

fn append_raw_field(output: &mut Vec<u8>, field_id: u32, wire_type: WireType, payload: &[u8]) {
    append_raw_field_header(output, field_id, wire_type as u16, payload.len() as u64);
    output.extend_from_slice(payload);
}

fn append_raw_field_header(output: &mut Vec<u8>, field_id: u32, wire_type: u16, payload_len: u64) {
    output.extend_from_slice(&field_id.to_le_bytes());
    output.extend_from_slice(&wire_type.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&payload_len.to_le_bytes());
}

fn cleanup(path: &Path) {
    let _ = remove_file(path);
    let _ = remove_file(writer_lock_path(path));
}

// Test-local adapters over the caller-owned-output read API: the assertions
// around each call keep their old `Option` / value shape.
/// Decodes into a fresh caller-owned value; `None` when the read reports absence.
fn opt<T: varlit::VarlitEmpty>(
    read: impl FnOnce(&mut T) -> varlit::Result<bool>,
) -> varlit::Result<Option<T>> {
    let mut out = T::empty();
    Ok(read(&mut out)?.then_some(out))
}
