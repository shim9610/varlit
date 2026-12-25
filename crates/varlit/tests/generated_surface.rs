//! Generated and small public surface that no other test calls, and
//! `varlit_format!` option values that no other test declares.
//!
//! The first half calls each item and pins the exact value it returns. The
//! second half declares a format with each option value, writes a file with
//! it, reads the file back, and reads the option off the `FormatSpec` where
//! a getter shows it.

use std::fmt::Debug;
use std::path::Path;

use varlit::{FormatSpec, VarlitBlock};

/// Writes `values` with `spec`, reopens the file read-only and returns what
/// it holds.
fn round_trip<T>(spec: FormatSpec, path: &Path, values: &[T]) -> varlit::Result<Vec<T>>
where
    T: VarlitBlock,
{
    let mut writer = spec.create_writer(path)?;
    for value in values {
        writer.push(value)?;
    }
    writer.flush()?;
    writer.sync()?;
    drop(writer);
    let file = spec.open_readonly(path)?;
    let mut read = Vec::new();
    file.decode_blocks_into::<T>(&mut read)?;
    Ok(read)
}

mod key_equality {
    //! `VarlitKeyedBlock::key_eq` answers "is this your key?" without
    //! building the key. The derive writes it field by field; whatever the
    //! key's shape, it has to agree with comparing `key()`.

    use super::*;
    use varlit::{
        BlockKind, Decoder, Encoder, Endian, VarlitDecode, VarlitEmpty, VarlitEncode,
        VarlitKeyedBlock, WireType, varlit_format,
    };

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 1, version = 1, kind = "variable", key = "id")]
    struct ById {
        #[varlit(field_id = 1)]
        id: u64,
        #[varlit(field_id = 2)]
        name: String,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 2, version = 1, kind = "variable", key = "tenant, region")]
    struct ByPair {
        #[varlit(field_id = 1)]
        tenant: u64,
        #[varlit(field_id = 2)]
        region: u16,
        #[varlit(field_id = 3)]
        name: String,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 3, version = 1, kind = "variable", key = "name")]
    struct ByName {
        #[varlit(field_id = 1)]
        name: String,
        #[varlit(field_id = 2)]
        value: u64,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 4, version = 1, kind = "variable", key = "tenant, name")]
    struct ByNamePair {
        #[varlit(field_id = 1)]
        tenant: String,
        #[varlit(field_id = 2)]
        name: String,
        #[varlit(field_id = 3)]
        value: u64,
    }

    // The same shapes declared inline, which is the other way a keyed block
    // is generated.
    varlit_format! {
        pub format Inline {
            magic: b"KEYEQ001";
            version: 1;
            endian: little;
            schema_hash: computed;
            blocks {
                variable Account(id = 1, key = [id]) { id: u64, note: Vec<u8>, }
                variable Label(id = 2, key = [scope, text]) { scope: u32, text: String, n: u8, }
            }
        }
    }

    /// A hand-written keyed block that does not override `key_eq`.
    #[derive(Clone, Debug, PartialEq)]
    struct Manual {
        id: u64,
        tag: String,
    }

    impl VarlitEncode for Manual {
        const WIRE_TYPE: WireType = WireType::Nested;

        fn encode_varlit(&self, encoder: &mut Encoder) -> varlit::Result<()> {
            self.id.encode_varlit(encoder)?;
            self.tag.encode_varlit(encoder)
        }
    }

    impl VarlitDecode for Manual {
        const WIRE_TYPE: WireType = WireType::Nested;

        fn decode_varlit(decoder: &mut Decoder<'_>) -> varlit::Result<Self> {
            Ok(Self {
                id: u64::decode_varlit(decoder)?,
                tag: String::decode_varlit(decoder)?,
            })
        }
    }

    impl VarlitEmpty for Manual {
        fn empty() -> Self {
            Self {
                id: 0,
                tag: String::new(),
            }
        }
    }

    impl VarlitBlock for Manual {
        const ID: u32 = 9;
        const VERSION: u16 = 1;
        const KIND: BlockKind = BlockKind::Variable;
        const ENDIAN: Option<Endian> = None;
        const IS_KEYED: bool = true;
        const SCHEMA_FINGERPRINT: u64 = 0x6d61_6e75_616c_0009;
    }

    impl VarlitKeyedBlock for Manual {
        type Key = (u64, String);

        fn key(&self) -> Self::Key {
            (self.id, self.tag.clone())
        }
    }

    /// `key_eq` is `true` for `own` and `false` for each of `others`, and
    /// both answers are what comparing `key()` gives.
    fn agrees<T>(value: &T, own: T::Key, others: &[T::Key])
    where
        T: VarlitKeyedBlock,
        T::Key: PartialEq + Debug,
    {
        assert_eq!(value.key(), own);
        assert!(value.key_eq(&own), "its own key {own:?}");
        for other in others {
            assert_ne!(&value.key(), other);
            assert!(!value.key_eq(other), "another key {other:?}");
        }
    }

    fn a_single_field_key_compares_as_its_key_does() {
        let value = ById {
            id: 7,
            name: "seven".into(),
        };
        agrees(&value, 7, &[0, 6, 8, u64::MAX]);
        // The other fields are no part of the key.
        let renamed = ById {
            name: "other".into(),
            ..value
        };
        assert!(renamed.key_eq(&7));
    }

    fn a_tuple_key_compares_every_field() {
        let value = ByPair {
            tenant: 7,
            region: 82,
            name: "seven".into(),
        };
        // A key that differs in the first field only, the second only, both,
        // and with the two swapped.
        agrees(&value, (7, 82), &[(8, 82), (7, 83), (8, 83), (82, 7)]);
    }

    fn a_string_key_compares_by_content() {
        let value = ByName {
            name: "alpha".into(),
            value: 1,
        };
        agrees(
            &value,
            "alpha".to_string(),
            &[
                String::new(),
                "alph".to_string(),
                "alphaa".to_string(),
                "Alpha".to_string(),
            ],
        );

        let pair = ByNamePair {
            tenant: "t".into(),
            name: "alpha".into(),
            value: 1,
        };
        agrees(
            &pair,
            ("t".to_string(), "alpha".to_string()),
            &[
                ("u".to_string(), "alpha".to_string()),
                ("t".to_string(), "beta".to_string()),
                ("alpha".to_string(), "t".to_string()),
                (String::new(), String::new()),
            ],
        );
    }

    fn an_inline_keyed_block_compares_as_its_key_does() {
        let account = Account {
            id: 3,
            note: vec![1, 2, 3],
        };
        agrees(&account, 3, &[0, 2, 4]);
        let label = Label {
            scope: 5,
            text: "x".into(),
            n: 1,
        };
        agrees(
            &label,
            (5, "x".to_string()),
            &[
                (6, "x".to_string()),
                (5, "y".to_string()),
                (5, String::new()),
            ],
        );
    }

    fn a_hand_written_keyed_block_gets_the_default() {
        let value = Manual {
            id: 4,
            tag: "four".into(),
        };
        agrees(
            &value,
            (4, "four".to_string()),
            &[(5, "four".to_string()), (4, "five".to_string())],
        );
    }

    /// Every shape of keyed block. Each check is named before it runs, so the
    /// output of a failing test ends with the one that failed.
    #[test]
    fn key_eq_agrees_with_the_key_of_every_keyed_block() {
        println!("check: a_single_field_key_compares_as_its_key_does");
        a_single_field_key_compares_as_its_key_does();
        println!("check: a_tuple_key_compares_every_field");
        a_tuple_key_compares_every_field();
        println!("check: a_string_key_compares_by_content");
        a_string_key_compares_by_content();
        println!("check: an_inline_keyed_block_compares_as_its_key_does");
        an_inline_keyed_block_compares_as_its_key_does();
        println!("check: a_hand_written_keyed_block_gets_the_default");
        a_hand_written_keyed_block_gets_the_default();
    }
}

mod matrix_rebuild {
    //! `rebuild_<block>_commit_from_crc`, the generated name for
    //! `rebuild_matrix_commit_from_crc::<Block>`: it commits every written
    //! cell whose checksum holds and returns how many.

    use varlit::{MatrixCellStatus, MatrixKey, varlit_format};

    varlit_format! {
        pub format Grid {
            magic: b"REBUILD1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            dims { scan: u32, ch: u32, }
            commit: cell_bitmap {
                keyspace = [scan, ch];
                categories = [data, side];
            };
            blocks {
                matrix Cell(id = 1, dims = [scan, ch], category = data, tile = [4, 8]) {
                    value: u64,
                }
                matrix Side(id = 2, dims = [scan, ch], category = side, tile = [4, 8]) {
                    value: u32,
                }
            }
        }
    }

    /// Written and committed, written only, and untouched.
    const COMMITTED: (u64, u64) = (0, 0);
    const WRITTEN: [(u64, u64); 3] = [(0, 1), (5, 2), (7, 7)];
    const UNTOUCHED: (u64, u64) = (3, 3);

    fn key((scan, ch): (u64, u64)) -> CellKey {
        CellKey { scan, ch }
    }

    /// A file with one committed cell and three written ones in `Cell`,
    /// and one written cell in `Side`.
    fn written(path: &std::path::Path) -> varlit::Result<()> {
        let mut writer = Grid::create_writer_with_dims(path, GridDims { scan: 8, ch: 8 })?;
        writer.write_cell(key(COMMITTED), &Cell { value: 100 })?;
        writer.commit_cell(key(COMMITTED))?;
        for (index, at) in WRITTEN.into_iter().enumerate() {
            writer.write_cell(
                key(at),
                &Cell {
                    value: index as u64,
                },
            )?;
        }
        writer.write_side(SideKey { scan: 1, ch: 1 }, &Side { value: 9 })?;
        writer.sync()?;
        Ok(())
    }

    fn statuses(reader: &GridReader) -> varlit::Result<Vec<MatrixCellStatus>> {
        let mut statuses = vec![reader.cell_status(key(COMMITTED))?];
        for at in WRITTEN {
            statuses.push(reader.cell_status(key(at))?);
        }
        statuses.push(reader.cell_status(key(UNTOUCHED))?);
        Ok(statuses)
    }

    /// The same call through the generated write trait.
    fn rebuild_through_the_trait<W: GridWrite>(writer: &mut W) -> varlit::Result<u64> {
        writer.rebuild_cell_commit_from_crc()
    }

    #[test]
    fn the_generated_rebuild_commits_what_the_core_rebuild_commits() -> varlit::Result<()> {
        use MatrixCellStatus::{Committed, NotCommitted};
        let dir = tempfile::tempdir()?;
        let generated = dir.path().join("generated");
        let through_trait = dir.path().join("trait");
        let core = dir.path().join("core");
        written(&generated)?;
        std::fs::copy(&generated, &through_trait)?;
        std::fs::copy(&generated, &core)?;
        assert_eq!(
            statuses(&Grid::open_reader(&generated)?)?,
            [
                Committed,
                NotCommitted,
                NotCommitted,
                NotCommitted,
                NotCommitted
            ]
        );

        // The reference: the core call on a copy of the file.
        let mut writer = Grid::spec().open_writer(&core)?;
        let expected = writer.rebuild_matrix_commit_from_crc::<Cell>()?;
        assert_eq!(expected, 1 + WRITTEN.len() as u64);
        writer.sync()?;
        drop(writer);

        let mut writer = Grid::open_writer(&generated)?;
        assert_eq!(writer.rebuild_cell_commit_from_crc()?, expected);
        writer.sync()?;
        drop(writer);

        let mut writer = Grid::open_writer(&through_trait)?;
        assert_eq!(rebuild_through_the_trait(&mut writer)?, expected);
        writer.sync()?;
        drop(writer);

        let after = [Committed, Committed, Committed, Committed, NotCommitted];
        for path in [&core, &generated, &through_trait] {
            let reader = Grid::open_reader(path)?;
            assert_eq!(statuses(&reader)?, after);
            let mut cell = Cell { value: 0 };
            reader.cell(key(WRITTEN[2]), &mut cell)?;
            assert_eq!(cell.value, 2);
            // The rebuild is of one block: the other block's written cell
            // stays uncommitted.
            assert_eq!(
                reader
                    .inner()
                    .matrix_cell_status::<Side>(MatrixKey::new(1, 1))?,
                NotCommitted
            );
        }

        // Each block has its own generated rebuild.
        let mut writer = Grid::open_writer(&generated)?;
        assert_eq!(writer.rebuild_side_commit_from_crc()?, 1);
        assert_eq!(writer.side_status(SideKey { scan: 1, ch: 1 })?, Committed);
        Ok(())
    }
}

mod small_surface {
    //! One exact-value test for each small public item nothing else calls.

    use varlit::{
        BlockResidencyDescriptor, Diagnostic, DiagnosticDomain, DiagnosticSeverity, Endian,
        FormatDiagnostics, HeaderSlotIntegrity, HeaderSlots, IndexPolicy, ReadLimit, VarlitBlock,
        WireType, diagnose_spec, varlit_format,
    };

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 1, version = 1, kind = "fixed")]
    struct Sample {
        value: u64,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 2, version = 1, kind = "variable")]
    struct Watermark {
        #[varlit(field_id = 1)]
        value: u64,
    }

    varlit_format! {
        pub struct Plain {
            magic: b"SURFACE1";
            version: 1;
            endian: little;
            schema_hash: computed;
            blocks: [Sample, Watermark];
        }
    }

    varlit_format! {
        pub struct Unpinned {
            magic: b"SURFACE2";
            version: 1;
            endian: little;
            blocks: [Sample];
        }
    }

    varlit_format! {
        pub struct Slotted {
            magic: b"SURFACE3";
            version: 1;
            endian: little;
            schema_hash: computed;
            header_slots {
                capacity: 256;
                integrity: none;
                blocks: [Watermark];
            }
            blocks: [Sample, Watermark];
        }
    }

    varlit_format! {
        pub format Segmented {
            magic: b"SURF";
            version: 1;
            endian: little;
            schema_hash: computed;
            preset: none;

            layout {
                file_header SegmentedHeader {
                    bytes signature = b"SRF!";
                }

                segment First repeat once {
                    lead_in FirstLeadIn {
                        bytes tag = b"ONE!";
                        i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                        i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                    }

                    metadata FirstMetadata;
                    raw_region FirstRaw;
                }

                segment Second repeat until_eof {
                    lead_in SecondLeadIn {
                        bytes tag = b"TWO!";
                        i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                        i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                    }

                    metadata SecondMetadata;
                    raw_region SecondRaw;
                }
            }
        }
    }

    fn with_scan_on_open_sets_that_flag_and_no_other() {
        let policy = IndexPolicy::new(false, false, true, true);
        assert!(!policy.scan_on_open());
        let on = policy.with_scan_on_open(true);
        assert!(on.scan_on_open());
        assert_eq!(on, IndexPolicy::new(true, false, true, true));
        let off = on.with_scan_on_open(false);
        assert!(!off.scan_on_open());
        assert_eq!(off, policy);
    }

    fn a_trusted_ceiling_is_the_finite_value_and_nothing_else() {
        assert_eq!(ReadLimit::Finite(0).trusted_ceiling(), Some(0));
        assert_eq!(ReadLimit::Finite(4096).trusted_ceiling(), Some(4096));
        assert_eq!(
            ReadLimit::Finite(u64::MAX).trusted_ceiling(),
            Some(u64::MAX)
        );
        assert_eq!(ReadLimit::Missing.trusted_ceiling(), None);
        assert_eq!(ReadLimit::TrustedUnbounded.trusted_ceiling(), None);
    }

    #[test]
    fn a_warning_is_a_warning_and_warnings_lists_only_those() {
        let warning = Diagnostic::warning(DiagnosticDomain::CallerUsage, "test.code", "careful");
        assert_eq!(warning.severity, DiagnosticSeverity::Warning);
        assert_eq!(warning.domain, DiagnosticDomain::CallerUsage);
        assert_eq!(warning.code, "test.code");
        assert_eq!(warning.message, "careful");
        assert_eq!(warning.hint, None);

        let mut report = FormatDiagnostics::new("subject", Plain::spec());
        assert_eq!(report.warnings().count(), 0);
        report.items.push(Diagnostic::info(
            DiagnosticDomain::FormatDefinition,
            "test.info",
            "fine",
        ));
        report.items.push(warning.clone());
        report.items.push(Diagnostic::error(
            DiagnosticDomain::FileData,
            "test.error",
            "broken",
        ));
        assert_eq!(report.warnings().collect::<Vec<_>>(), [&warning]);

        // A pinned schema hash diagnoses clean; an unpinned one is the
        // warning the diagnosis exists to give, and still passes.
        assert_eq!(diagnose_spec(Plain::spec()).warnings().count(), 0);
        let unpinned = diagnose_spec(Unpinned::spec());
        let codes: Vec<_> = unpinned.warnings().map(|item| item.code).collect();
        assert_eq!(codes, ["format.schema_hash.unpinned"]);
        assert!(unpinned.passed());
    }

    fn the_first_segment_is_the_first_one_declared() {
        let layout = Segmented::spec().layout();
        let first = layout.first_segment().expect("a declared segment");
        assert_eq!(first.name, "First");
        // A native layout declares no parts, so it has no segment.
        assert!(Plain::spec().layout().first_segment().is_none());
    }

    fn an_endian_byte_is_one_for_little_and_two_for_big() {
        assert_eq!(Endian::from_byte(1), Some(Endian::Little));
        assert_eq!(Endian::from_byte(2), Some(Endian::Big));
        for other in [0, 3, 0x80, u8::MAX] {
            assert_eq!(Endian::from_byte(other), None, "{other}");
        }
    }

    fn a_wire_type_number_names_one_wire_type_up_to_seventeen() {
        let all = [
            WireType::Unit,
            WireType::Bool,
            WireType::U8,
            WireType::I8,
            WireType::U16,
            WireType::I16,
            WireType::U32,
            WireType::I32,
            WireType::U64,
            WireType::I64,
            WireType::U128,
            WireType::I128,
            WireType::F32,
            WireType::F64,
            WireType::Bytes,
            WireType::String,
            WireType::Seq,
            WireType::Nested,
        ];
        for (number, wire_type) in all.into_iter().enumerate() {
            assert_eq!(WireType::from_u16(number as u16), Some(wire_type));
        }
        for other in [18, 19, 255, 256, u16::MAX] {
            assert_eq!(WireType::from_u16(other), None, "{other}");
        }
    }

    fn a_format_has_non_resident_blocks_once_one_is_declared_so() {
        const ALL_RESIDENT: &[BlockResidencyDescriptor] = &[BlockResidencyDescriptor::new(1, true)];
        const ONE_NOT: &[BlockResidencyDescriptor] = &[
            BlockResidencyDescriptor::new(1, true),
            BlockResidencyDescriptor::new(2, false),
        ];
        assert!(!Plain::spec().has_non_resident_blocks());
        assert!(
            !Plain::spec()
                .with_block_residency(ALL_RESIDENT)
                .has_non_resident_blocks()
        );
        assert!(
            Plain::spec()
                .with_block_residency(ONE_NOT)
                .has_non_resident_blocks()
        );
    }

    fn header_slots_are_declared_when_they_reserve_bytes() {
        assert!(!Plain::spec().header_slots().is_declared());
        let declared = Slotted::spec().header_slots();
        assert!(declared.is_declared());
        assert_eq!(declared.capacity, 256);
        // A region of no bytes is no region, whatever blocks it lists.
        assert!(!HeaderSlots::new(0, HeaderSlotIntegrity::None, &[2]).is_declared());
        assert!(HeaderSlots::new(1, HeaderSlotIntegrity::None, &[]).is_declared());
    }

    /// The accessors that only read back a declaration. Each check is named
    /// before it runs, so the output of a failing test ends with the one that
    /// failed.
    #[test]
    fn small_accessors_return_what_was_declared() {
        println!("check: with_scan_on_open_sets_that_flag_and_no_other");
        with_scan_on_open_sets_that_flag_and_no_other();
        println!("check: a_trusted_ceiling_is_the_finite_value_and_nothing_else");
        a_trusted_ceiling_is_the_finite_value_and_nothing_else();
        println!("check: the_first_segment_is_the_first_one_declared");
        the_first_segment_is_the_first_one_declared();
        println!("check: an_endian_byte_is_one_for_little_and_two_for_big");
        an_endian_byte_is_one_for_little_and_two_for_big();
        println!("check: a_wire_type_number_names_one_wire_type_up_to_seventeen");
        a_wire_type_number_names_one_wire_type_up_to_seventeen();
        println!("check: a_format_has_non_resident_blocks_once_one_is_declared_so");
        a_format_has_non_resident_blocks_once_one_is_declared_so();
        println!("check: header_slots_are_declared_when_they_reserve_bytes");
        header_slots_are_declared_when_they_reserve_bytes();
    }
}

mod option_values {
    //! `varlit_format!` option values no other test declares. Each format
    //! compiles, writes a file that reads back equal, and shows the option
    //! through its `FormatSpec` getter where there is one.

    use super::*;
    use varlit::{
        CompressionPolicy, DeviceFlush, LayoutFieldValue, LayoutPreset, LayoutValue,
        LivenessPolicy, RecoveryPolicy, SegmentWrite, varlit_format,
    };

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 1, version = 1, kind = "variable")]
    struct Note {
        #[varlit(field_id = 1)]
        step: u64,
        #[varlit(field_id = 2)]
        text: Vec<u8>,
    }

    fn notes() -> Vec<Note> {
        (0..4)
            .map(|step| Note {
                step,
                text: vec![b'a' + step as u8; 2000],
            })
            .collect()
    }

    varlit_format! {
        pub struct Uncompressed {
            magic: b"OPTNONE1";
            version: 1;
            endian: little;
            schema_hash: computed;
            // Appended records: the file is its header and what was pushed.
            log_storage: linear;
            compression: none;
            blocks: [Note];
        }
    }

    #[test]
    fn compression_none_stores_variable_blocks_as_they_are() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("none.varlit");
        let spec = Uncompressed::spec();
        assert_eq!(spec.compression_policy(), CompressionPolicy::None);
        assert_eq!(round_trip(spec, &path, &notes())?, notes());
        // Four 2000-byte runs of one letter are in the file as written.
        let bytes = std::fs::read(&path)?;
        for letter in *b"abcd" {
            let run = [letter; 2000];
            assert!(bytes.windows(2000).any(|window| window == run));
        }
        Ok(())
    }

    #[cfg(feature = "compression-zstd")]
    varlit_format! {
        pub struct BestLevel {
            magic: b"OPTBEST1";
            version: 1;
            endian: little;
            schema_hash: computed;
            log_storage: linear;
            compression: variable_blocks(
                zstd,
                level = best,
                header = record_explicit,
                min_len = 32,
                only_if_smaller = true,
                max_len = 1048576,
            );
            blocks: [Note];
        }
    }

    #[cfg(feature = "compression-zstd")]
    #[test]
    fn level_best_is_the_declared_level_and_compresses() -> varlit::Result<()> {
        use varlit::{
            CompressionAlgorithm, CompressionHeaderMode, CompressionLevel, VariableCompression,
        };
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("best.varlit");
        let spec = BestLevel::spec();
        assert_eq!(
            spec.compression_policy(),
            CompressionPolicy::VariableBlocks(VariableCompression::new(
                CompressionAlgorithm::Zstd,
                CompressionLevel::Best,
                CompressionHeaderMode::RecordExplicit,
                32,
                true,
                1_048_576,
            ))
        );
        assert_eq!(round_trip(spec, &path, &notes())?, notes());
        // 8000 bytes of four letters went in; the file holds none of the
        // runs and is shorter than them.
        let bytes = std::fs::read(&path)?;
        assert!(!bytes.windows(2000).any(|window| window == [b'a'; 2000]));
        assert!(bytes.len() < 8000, "{} bytes", bytes.len());
        Ok(())
    }

    varlit_format! {
        pub struct Explicit {
            magic: b"OPTEXPL1";
            version: 1;
            endian: little;
            schema_hash: computed;
            recovery: strict;
            liveness: none;
            device_flush: full;
            blocks: [Note];
        }
    }

    varlit_format! {
        pub struct Defaults {
            magic: b"OPTEXPL1";
            version: 1;
            endian: little;
            schema_hash: computed;
            blocks: [Note];
        }
    }

    #[test]
    fn the_explicit_defaults_are_the_defaults() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("explicit.varlit");
        let spec = Explicit::spec();
        assert_eq!(spec.recovery_policy(), RecoveryPolicy::Strict);
        assert_eq!(spec.liveness_policy(), LivenessPolicy::None);
        assert_eq!(spec.device_flush(), DeviceFlush::Full);
        assert_eq!(round_trip(spec, &path, &notes())?, notes());

        // Saying the default is declaring the same format: the schema hash
        // is the one of the format that says nothing, and that format reads
        // the file.
        let defaults = Defaults::spec();
        assert_eq!(defaults.recovery_policy(), RecoveryPolicy::Strict);
        assert_eq!(defaults.liveness_policy(), LivenessPolicy::None);
        assert_eq!(defaults.device_flush(), DeviceFlush::Full);
        assert_eq!(spec.schema_hash(), defaults.schema_hash());
        let file = defaults.open_readonly(&path)?;
        let mut read = Vec::new();
        file.decode_blocks_into::<Note>(&mut read)?;
        assert_eq!(read, notes());
        Ok(())
    }

    varlit_format! {
        pub format Regions {
            magic: b"OPTREGN1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            blocks {
                variable Shared(id = 1, log_region = shared) { step: u64, body: Vec<u8>, }
                variable Unsaid(id = 2) { step: u64, }
                variable Own(id = 3, log_region = own) { step: u64, }
            }
        }
    }

    #[test]
    fn log_region_shared_is_the_region_an_undeclared_block_gets() -> varlit::Result<()> {
        let spec = Regions::spec();
        assert!(!std::hint::black_box(
            <Shared as VarlitBlock>::OWN_LOG_REGION
        ));
        assert!(!std::hint::black_box(
            <Unsaid as VarlitBlock>::OWN_LOG_REGION
        ));
        assert!(std::hint::black_box(<Own as VarlitBlock>::OWN_LOG_REGION));
        assert_eq!(spec.own_log_regions(), 1);
        assert_eq!(spec.log_region_of(1), spec.log_region_of(2));
        assert_ne!(spec.log_region_of(1), spec.log_region_of(3));

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("regions.varlit");
        let shared: Vec<_> = (0..3)
            .map(|step| Shared {
                step,
                body: vec![step as u8; 100],
            })
            .collect();
        let mut writer = spec.create_writer(&path)?;
        for (step, value) in shared.iter().enumerate() {
            writer.push(value)?;
            writer.push(&Own { step: step as u64 })?;
        }
        writer.sync()?;
        drop(writer);
        let file = spec.open_readonly(&path)?;
        let mut read = Vec::new();
        file.decode_blocks_into::<Shared>(&mut read)?;
        assert_eq!(read, shared);
        let mut own = Vec::new();
        file.decode_blocks_into::<Own>(&mut own)?;
        assert_eq!(own, [Own { step: 0 }, Own { step: 1 }, Own { step: 2 }]);
        Ok(())
    }

    #[cfg(feature = "hash-chain")]
    varlit_format! {
        pub format Chained {
            magic: b"OPTCHAIN";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(on_flush);
            hash_chain: sha256;
            blocks {
                fixed Covered(id = 1, hash_chain = on) { step: u64, }
                fixed Quiet(id = 2) { step: u64, }
                fixed Left(id = 3, hash_chain = off) { step: u64, }
            }
        }
    }

    #[cfg(feature = "hash-chain")]
    #[test]
    fn hash_chain_on_is_the_membership_an_undeclared_block_gets() -> varlit::Result<()> {
        let spec = Chained::spec();
        assert!(std::hint::black_box(<Covered as VarlitBlock>::HASH_CHAIN));
        assert!(std::hint::black_box(<Quiet as VarlitBlock>::HASH_CHAIN));
        assert!(!std::hint::black_box(<Left as VarlitBlock>::HASH_CHAIN));
        assert!(spec.block_in_hash_chain(1));
        assert!(spec.block_in_hash_chain(2));
        assert!(!spec.block_in_hash_chain(3));

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("chained.varlit");
        let covered: Vec<_> = (0..3).map(|step| Covered { step }).collect();
        let mut writer = spec.create_writer(&path)?;
        for value in &covered {
            writer.push(value)?;
            // Outside the chain: written, read back, never folded.
            writer.push(&Left { step: value.step })?;
        }
        writer.flush()?;
        writer.sync()?;
        drop(writer);

        let file = spec.open_readonly(&path)?;
        let mut read = Vec::new();
        file.decode_blocks_into::<Covered>(&mut read)?;
        assert_eq!(read, covered);
        let mut left = Vec::new();
        file.decode_blocks_into::<Left>(&mut left)?;
        assert_eq!(left.len(), 3);
        // The chain holds the three covered records and none of the others.
        let report = file.verify_chain(None, None)?;
        assert_eq!(report.records, 3);
        let head = report.head.expect("a chained file has a head");
        assert_eq!(file.chain_head()?, Some(head));
        Ok(())
    }

    varlit_format! {
        pub format Anchored {
            magic: b"ANCH";
            version: 1;
            endian: little;
            schema_hash: computed;
            extension: "anch";
            preset: none;

            layout {
                file_header AnchoredHeader {
                    bytes signature = b"ANC!";
                }

                segment Part repeat until_eof {
                    lead_in PartLeadIn {
                        bytes tag = b"PART";
                        u32 kind;
                        i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                        i64 raw_data_offset = finalize(target = raw_region_start, relative_to = metadata_start);
                    }

                    metadata PartMetadata;
                    raw_region PartRaw;

                    footer PartFooter {
                        bytes seal = b"END!";
                        u64 footer_at = finalize(target = footer_start, relative_to = segment_start);
                        u64 footer_to = finalize(target = footer_end, relative_to = segment_start);
                    }
                }
            }
        }
    }

    #[test]
    fn the_metadata_and_footer_anchors_resolve_to_where_those_parts_are() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("anchored.anch");
        let parts: [(u32, &[u8], &[u8]); 2] = [(7, b"meta", b"raw bytes"), (8, b"", b"second")];
        let mut writer = Anchored::create_layout_writer(&path)?;
        for (kind, metadata, raw) in parts {
            let fields = [LayoutFieldValue::new("kind", LayoutValue::U32(kind))];
            writer.write_segment(SegmentWrite::new("Part", &fields, &[], metadata, raw))?;
        }
        writer.flush()?;
        drop(writer);

        // A lead-in is the tag, the kind and two offsets; a footer the seal
        // and two lengths.
        const LEAD_IN_LEN: u64 = 4 + 4 + 8 + 8;
        const FOOTER_LEN: u64 = 4 + 8 + 8;
        let reader = Anchored::open_layout_reader(&path)?;
        assert_eq!(reader.segment_count(), parts.len());
        let mut out = Vec::new();
        for (index, (kind, metadata, raw)) in parts.into_iter().enumerate() {
            let segment = reader.segment(index)?.expect("a written segment");
            assert_eq!(segment.field("kind"), Some(&LayoutValue::U32(kind)));
            // `metadata_start`: the raw region starts where the metadata
            // ends, counted from where the metadata starts.
            assert_eq!(
                segment.field("raw_data_offset"),
                Some(&LayoutValue::I64(metadata.len() as i64))
            );
            // `footer_start` is behind the raw region; `footer_end` ends
            // the segment.
            let body = LEAD_IN_LEN + metadata.len() as u64 + raw.len() as u64;
            assert_eq!(
                segment.footer_field("footer_at"),
                Some(&LayoutValue::U64(body))
            );
            assert_eq!(
                segment.footer_field("footer_to"),
                Some(&LayoutValue::U64(body + FOOTER_LEN))
            );
            reader.read_metadata_into(index, &mut out)?;
            assert_eq!(out, metadata);
            reader.read_raw_into(index, &mut out)?;
            assert_eq!(out, raw);
        }
        Ok(())
    }

    varlit_format! {
        pub format CustomPreset {
            magic: b"CUST";
            version: 1;
            endian: little;
            schema_hash: computed;
            extension: "cust";
            preset: custom;

            layout {
                segment Part repeat until_eof {
                    lead_in CustomLeadIn {
                        bytes tag = b"PART";
                        i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                        i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                    }

                    metadata CustomMetadata;
                    raw_region CustomRaw;
                }
            }
        }
    }

    varlit_format! {
        pub format NoPreset {
            magic: b"CUST";
            version: 1;
            endian: little;
            schema_hash: computed;
            extension: "cust";
            preset: none;

            layout {
                segment Part repeat until_eof {
                    lead_in NoPresetLeadIn {
                        bytes tag = b"PART";
                        i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                        i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                    }

                    metadata NoPresetMetadata;
                    raw_region NoPresetRaw;
                }
            }
        }
    }

    /// The layout writer and reader take `preset: custom` as they take
    /// `preset: none`: both declare a layout that owns byte zero, and the
    /// same parts written under either are the same bytes.
    #[test]
    fn preset_custom_writes_and_reads_its_declared_layout() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let parts: [(&[u8], &[u8]); 2] = [(b"meta", b"raw bytes"), (b"", b"second")];
        let custom = dir.path().join("custom.cust");
        let mut writer = CustomPreset::create_layout_writer(&custom)?;
        for (metadata, raw) in parts {
            writer.write_segment(SegmentWrite::new("Part", &[], &[], metadata, raw))?;
        }
        writer.flush()?;
        drop(writer);
        let none = dir.path().join("none.cust");
        let mut writer = NoPreset::create_layout_writer(&none)?;
        for (metadata, raw) in parts {
            writer.write_segment(SegmentWrite::new("Part", &[], &[], metadata, raw))?;
        }
        writer.flush()?;
        drop(writer);
        assert_eq!(std::fs::read(&custom)?, std::fs::read(&none)?);

        let reader = CustomPreset::open_layout_reader(&custom)?;
        assert_eq!(reader.segment_count(), parts.len());
        let mut out = Vec::new();
        for (index, (metadata, raw)) in parts.into_iter().enumerate() {
            reader.read_metadata_into(index, &mut out)?;
            assert_eq!(out, metadata);
            reader.read_raw_into(index, &mut out)?;
            assert_eq!(out, raw);
        }
        drop(reader);

        // A writer reopened on the file appends to it.
        let mut writer = CustomPreset::open_layout_writer(&custom)?;
        writer.write_segment(SegmentWrite::new("Part", &[], &[], b"m", b"third"))?;
        writer.flush()?;
        drop(writer);
        assert_eq!(
            CustomPreset::open_layout_reader(&custom)?.segment_count(),
            3
        );
        Ok(())
    }

    #[test]
    fn preset_custom_is_a_valid_format_of_its_own() -> varlit::Result<()> {
        let spec = CustomPreset::spec();
        spec.validate()?;
        let layout = spec.layout();
        assert_eq!(layout.preset, LayoutPreset::Custom);
        assert_eq!(layout.first_segment().expect("the segment").name, "Part");

        // The same parts under `preset: none` are another format.
        let none = NoPreset::spec();
        assert_eq!(none.layout().preset, LayoutPreset::None);
        assert_eq!(none.layout().parts.len(), layout.parts.len());
        assert_ne!(spec.schema_hash(), none.schema_hash());
        Ok(())
    }
}
