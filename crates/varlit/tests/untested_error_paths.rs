//! Errors the library constructs that no other test makes it return.
//!
//! Each test drives the public API (or, where only a damaged file can reach
//! the check, a file written by this build and then edited) to the one place
//! that builds the error, and matches the variant and its fields. The crafted
//! files have their record checksums put right after the edit, so the check
//! under test is the only one left to refuse them.

#[path = "support/ring_frames.rs"]
mod ring_frames;

use std::path::Path;

use varlit::{Error, FormatSpec, VarlitWriter};

const RECORD_HEADER_LEN: usize = 32;
const RECORD_FOOTER_LEN: usize = 32;
/// Where a record header keeps its payload length and its checksum.
const PAYLOAD_LEN_AT: usize = 16;
const CHECKSUM_AT: usize = 24;

fn word_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

/// Recomputes the checksum of the record that starts at `at` and runs to
/// `end`. `crc32` covers the payload and the footer; `crc32_with_header`
/// covers the header too, with its checksum field as zeros.
fn reseal_record(bytes: &mut [u8], at: usize, end: usize, with_header: bool) {
    bytes[at + CHECKSUM_AT..at + CHECKSUM_AT + 4].fill(0);
    let from = if with_header {
        at
    } else {
        at + RECORD_HEADER_LEN
    };
    let crc = ring_frames::crc32(&[&bytes[from..end]]);
    bytes[at + CHECKSUM_AT..at + CHECKSUM_AT + 4].copy_from_slice(&crc.to_le_bytes());
}

/// One way to open a file: what it holds, as a record count.
type OpenRoute = fn(FormatSpec, &Path) -> varlit::Result<usize>;

/// The error every open route gives for `bytes`, each on its own copy.
/// A route that opens the file, or changes its copy, fails the test.
fn open_every_way(spec: FormatSpec, bytes: &[u8]) -> varlit::Result<Vec<(&'static str, Error)>> {
    let dir = tempfile::tempdir()?;
    let mut refusals = Vec::new();
    let routes: [(&'static str, OpenRoute); 3] = [
        ("reader", |spec, path| {
            spec.open_readonly(path)?.record_count()
        }),
        ("writer", |spec, path| {
            spec.open_writer(path)?.file().record_count()
        }),
        ("recover", |spec, path| {
            VarlitWriter::open_recover(spec, path)?
                .file()
                .record_count()
        }),
    ];
    for (route, open) in routes {
        let path = dir.path().join(route);
        std::fs::write(&path, bytes)?;
        match open(spec, &path) {
            Ok(count) => panic!("{route}: opened the damaged file with {count} records"),
            Err(error) => refusals.push((route, error)),
        }
        assert_eq!(
            std::fs::read(&path)?,
            bytes,
            "{route}: a refused open changed the file"
        );
    }
    Ok(refusals)
}

mod commit_markers {
    //! A commit marker whose record checksum holds and whose payload is not
    //! a marker's: bytes no writer of this format produced, as opposed to a
    //! torn append, which fails its checksum and is cut.

    use super::*;
    use varlit::{VarlitBlock, varlit_format};

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 4, version = 1, kind = "fixed")]
    struct Tick {
        step: u64,
        at: u64,
    }

    varlit_format! {
        pub struct Plain {
            magic: b"BADMARK1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32;
            log_storage: linear;
            commit: transaction_marker(on_flush);
            blocks: [Tick];
        }
    }

    varlit_format! {
        pub struct SingleBarrier {
            magic: b"BADMARK2";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            log_storage: linear;
            commit: transaction_marker(on_flush, single_barrier);
            blocks: [Tick];
        }
    }

    varlit_format! {
        pub struct Linked {
            magic: b"BADMARK3";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            log_storage: linear;
            commit: transaction_marker(on_flush, linked);
            blocks: [Tick];
        }
    }

    const COMMIT_BLOCK_ID: u32 = 0xFFFF_FFF9;
    /// The payloads of the three markers: `"VCMT"`, the 28-byte `VCM2` and
    /// the 32-byte `VCM3`.
    const PLAIN_MARKER_LEN: usize = 4;
    const SINGLE_BARRIER_MARKER_LEN: usize = 28;
    const LINKED_MARKER_LEN: usize = 32;

    /// Two committed ticks. The file ends with the second commit's marker.
    fn committed(spec: FormatSpec) -> varlit::Result<Vec<u8>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("committed.varlit");
        let mut writer = spec.create_writer(&path)?;
        for step in 0..2 {
            writer.push(&Tick { step, at: step })?;
            writer.flush()?;
            writer.sync()?;
        }
        drop(writer);
        Ok(std::fs::read(&path)?)
    }

    /// Where the marker that ends `bytes` starts, checked against its header.
    fn last_marker(bytes: &[u8], payload_len: usize, footer_len: usize) -> usize {
        let at = bytes.len() - footer_len - payload_len - RECORD_HEADER_LEN;
        assert_eq!(
            bytes[at..at + 4],
            COMMIT_BLOCK_ID.to_le_bytes(),
            "the file ends with a commit marker"
        );
        assert_eq!(word_at(bytes, at + PAYLOAD_LEN_AT), payload_len as u64);
        at
    }

    fn expect_invalid_marker(spec: FormatSpec, bytes: &[u8], at: usize) -> varlit::Result<()> {
        for (route, error) in open_every_way(spec, bytes)? {
            match error {
                Error::InvalidCommitMarker { offset } => assert_eq!(offset, at as u64, "{route}"),
                other => panic!("{route}: expected InvalidCommitMarker at {at}, got {other:?}"),
            }
        }
        Ok(())
    }

    #[test]
    fn a_marker_without_its_magic_is_an_invalid_commit_marker() -> varlit::Result<()> {
        // `crc32` covers the payload and the footer, so the checksum is
        // recomputed over both after the magic is changed.
        let spec = Plain::spec();
        let mut bytes = committed(spec)?;
        let end = bytes.len();
        let at = last_marker(&bytes, PLAIN_MARKER_LEN, RECORD_FOOTER_LEN);
        assert_eq!(
            &bytes[at + RECORD_HEADER_LEN..][..PLAIN_MARKER_LEN],
            b"VCMT"
        );
        bytes[at + RECORD_HEADER_LEN + 3] = b'X';
        reseal_record(&mut bytes, at, end, false);
        expect_invalid_marker(spec, &bytes, at)
    }

    #[test]
    fn a_marker_of_the_wrong_length_is_an_invalid_commit_marker() -> varlit::Result<()> {
        // The marker is rewritten one byte shorter, its footer moved up
        // behind it: a record that frames and passes its checksum, with a
        // three-byte payload where the magic is four.
        let spec = Plain::spec();
        let good = committed(spec)?;
        let at = last_marker(&good, PLAIN_MARKER_LEN, RECORD_FOOTER_LEN);
        let payload_end = at + RECORD_HEADER_LEN + PLAIN_MARKER_LEN;
        let mut bytes = good[..payload_end - 1].to_vec();
        bytes.extend_from_slice(&good[payload_end..]);
        bytes[at + PAYLOAD_LEN_AT..at + PAYLOAD_LEN_AT + 8]
            .copy_from_slice(&(PLAIN_MARKER_LEN as u64 - 1).to_le_bytes());
        let end = bytes.len();
        reseal_record(&mut bytes, at, end, false);
        expect_invalid_marker(spec, &bytes, at)
    }

    #[test]
    fn a_single_barrier_marker_without_its_magic_is_an_invalid_commit_marker() -> varlit::Result<()>
    {
        // `crc32_with_header`: the checksum covers the header as well.
        let spec = SingleBarrier::spec();
        let mut bytes = committed(spec)?;
        let end = bytes.len();
        let at = last_marker(&bytes, SINGLE_BARRIER_MARKER_LEN, RECORD_FOOTER_LEN);
        assert_eq!(&bytes[at + RECORD_HEADER_LEN..][..4], b"VCM2");
        bytes[at + RECORD_HEADER_LEN + 3] = b'X';
        reseal_record(&mut bytes, at, end, true);
        expect_invalid_marker(spec, &bytes, at)
    }

    #[test]
    fn a_linked_marker_that_does_not_decode_is_an_invalid_commit_marker() -> varlit::Result<()> {
        // A linked marker carries a checksum of its own fields. One changed
        // field under a record checksum that holds is a marker that does not
        // decode; linked records have no footer.
        let spec = Linked::spec();
        let good = committed(spec)?;
        let end = good.len();
        let at = last_marker(&good, LINKED_MARKER_LEN, 0);
        assert_eq!(&good[at + RECORD_HEADER_LEN..][..4], b"VCM3");
        // The magic, the flags, the link's start and the marker's own check.
        for field in [3, 4, 8, 28] {
            let mut bytes = good.clone();
            bytes[at + RECORD_HEADER_LEN + field] ^= 0x40;
            reseal_record(&mut bytes, at, end, true);
            expect_invalid_marker(spec, &bytes, at)?;
        }
        Ok(())
    }

    #[test]
    fn a_linked_marker_of_the_wrong_length_is_an_invalid_commit_marker() -> varlit::Result<()> {
        // One byte shorter, under a checksum that holds. A reader frames the
        // record and refuses its payload. A writer is refused earlier and
        // differently: the file now ends before its published end.
        let spec = Linked::spec();
        let mut bytes = committed(spec)?;
        let at = last_marker(&bytes, LINKED_MARKER_LEN, 0);
        bytes.truncate(bytes.len() - 1);
        bytes[at + PAYLOAD_LEN_AT..at + PAYLOAD_LEN_AT + 8]
            .copy_from_slice(&(LINKED_MARKER_LEN as u64 - 1).to_le_bytes());
        let end = bytes.len();
        reseal_record(&mut bytes, at, end, true);
        for (route, error) in open_every_way(spec, &bytes)? {
            match (route, error) {
                ("reader", Error::InvalidCommitMarker { offset }) => {
                    assert_eq!(offset, at as u64);
                }
                ("writer" | "recover", Error::CorruptTail { offset }) => {
                    assert_eq!(offset, end as u64, "{route}");
                }
                (_, other) => panic!("{route}: got {other:?}"),
            }
        }
        Ok(())
    }
}

#[cfg(feature = "__test-fault-injection")]
mod immediate_boundary {
    //! A record whose append succeeded and whose Immediate boundary failed:
    //! the caller is told the record is in the file, and it is.

    use super::*;
    use varlit::{MatrixDimensions, MatrixKey, VarlitBlock, VarlitFile, varlit_format};

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 7, version = 1, kind = "fixed", durability = "immediate")]
    struct Barrier {
        value: u64,
    }

    varlit_format! {
        pub struct LinkedBarrier {
            magic: b"IMMFAIL1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            log_storage: linear;
            commit: transaction_marker(on_flush, linked);
            blocks: [Barrier];
        }
    }

    varlit_format! {
        pub format MatrixBarrier {
            magic: b"IMMFAIL2";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            // Appended records, so the only in-place write is the matrix's.
            log_storage: linear;
            dims { scan: u32, ch: u32, }
            commit: cell_bitmap {
                keyspace = [scan, ch];
                categories = [data];
            };
            blocks {
                matrix Cell(id = 1, dims = [scan, ch], category = data, tile = [4, 8]) {
                    value: u64,
                }
                fixed Mark(id = 2, durability = immediate) { value: u64 }
            }
        }
    }

    fn barriers(spec: FormatSpec, path: &Path) -> varlit::Result<Vec<u64>> {
        let file = spec.open_readonly(path)?;
        let mut values = Vec::new();
        file.decode_blocks_into::<Barrier>(&mut values)?;
        Ok(values.into_iter().map(|barrier| barrier.value).collect())
    }

    #[test]
    fn a_failed_boundary_reports_the_record_it_already_appended() -> varlit::Result<()> {
        // The boundary of a linked on-flush format is a commit marker and a
        // barrier. The barrier is made to fail: the record and its marker
        // are in the file, and the error says which record.
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("linked.varlit");
        let spec = LinkedBarrier::spec();
        let mut writer = spec.create_writer(&path)?;
        let first = writer.push(&Barrier { value: 1 })?;

        VarlitFile::inject_commit_durability_failures(1);
        let result = writer.push(&Barrier { value: 2 });
        VarlitFile::inject_commit_durability_failures(0);
        match result {
            Err(Error::AppendedButImmediateFailed { sequence, source }) => {
                assert!(sequence > first, "the second record, not the first");
                assert!(
                    matches!(*source, Error::CommittedButDurabilityUnproven { .. }),
                    "the boundary failed after its marker: {source:?}"
                );
            }
            other => panic!("expected AppendedButImmediateFailed, got {other:?}"),
        }
        // The writer is poisoned: the documented response is to reopen.
        assert!(matches!(
            writer.push(&Barrier { value: 3 }),
            Err(Error::WriterPoisoned(_))
        ));
        drop(writer);

        // Appending it again would duplicate it: the next writer finds the
        // record committed.
        let reopened = spec.open_writer(&path)?;
        drop(reopened);
        assert_eq!(barriers(spec, &path)?, [1, 2]);
        Ok(())
    }

    #[test]
    fn a_boundary_that_fails_before_any_marker_carries_the_sync_error() -> varlit::Result<()> {
        // A pending matrix publication rides the same barrier. Its first
        // in-place write is made to fail, so the boundary fails with the I/O
        // error itself, after the record was appended.
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("matrix.varlit");
        let spec = MatrixBarrier::spec();
        let dims = MatrixDimensions::from_pairs([("scan", 8), ("ch", 8)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        writer.push(&Mark { value: 1 })?;
        let key = MatrixKey::new(1, 1);
        writer.write_matrix_cell(key, &Cell { value: 7 })?;
        writer.commit_matrix_cell::<Cell>(key)?;

        VarlitFile::inject_in_place_write_failure(Some(0));
        let result = writer.push(&Mark { value: 2 });
        VarlitFile::inject_in_place_write_failure(None);
        match result {
            Err(Error::AppendedButImmediateFailed { source, .. }) => match *source {
                Error::Io(error) => {
                    assert_eq!(error.to_string(), "injected in-place write failure");
                }
                other => panic!("expected the injected I/O error, got {other:?}"),
            },
            other => panic!("expected AppendedButImmediateFailed, got {other:?}"),
        }
        drop(writer);

        let file = spec.open_readonly(&path)?;
        let mut marks = Vec::new();
        file.decode_blocks_into::<Mark>(&mut marks)?;
        assert_eq!(marks, [Mark { value: 1 }, Mark { value: 2 }]);
        Ok(())
    }
}

#[cfg(feature = "__test-fault-injection")]
mod matrix_publication {
    //! A durable cell write whose barriers both returned and whose
    //! publication then failed before the generation advanced.

    use super::*;
    use varlit::{
        MatrixCellStatus, MatrixCommitEvent, MatrixDimensions, MatrixDurabilityBarrier, MatrixKey,
        VarlitFile, varlit_format,
    };

    varlit_format! {
        pub format Durable {
            magic: b"MPUBUNC1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            dims { scan: u32, ch: u32, }
            commit: cell_bitmap {
                keyspace = [scan, ch];
                categories = [data];
            };
            blocks {
                matrix Cell(id = 1, dims = [scan, ch], category = data, tile = [4, 8]) {
                    value: u64,
                }
            }
        }
    }

    /// Lets both barriers through, and arms a failure of the next in-place
    /// write as the second one returns: the write that publishes.
    struct FailsPublication {
        calls: Vec<&'static str>,
    }

    impl MatrixDurabilityBarrier for FailsPublication {
        fn sync_matrix_data(&mut self, file: &mut std::fs::File) -> varlit::Result<()> {
            self.calls.push("data");
            file.sync_data()?;
            Ok(())
        }

        fn sync_matrix_commit(&mut self, file: &mut std::fs::File) -> varlit::Result<()> {
            self.calls.push("commit");
            file.sync_data()?;
            VarlitFile::inject_in_place_write_failure(Some(0));
            Ok(())
        }
    }

    #[test]
    fn a_publication_that_fails_with_the_generation_unchanged_is_uncertain() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("durable.varlit");
        let spec = Durable::spec();
        let dims = MatrixDimensions::from_pairs([("scan", 8), ("ch", 8)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        let settled = MatrixKey::new(0, 0);
        writer.write_matrix_cell_durable(settled, &Cell { value: 1 }, |_| Ok(()))?;
        let generation = writer.matrix_generation();

        let key = MatrixKey::new(2, 3);
        let mut barrier = FailsPublication { calls: Vec::new() };
        let mut hook_ran = false;
        let result = writer.write_matrix_cell_durable_with_barrier(
            key,
            &Cell { value: 9 },
            &mut barrier,
            |_: MatrixCommitEvent| {
                hook_ran = true;
                Ok(())
            },
        );
        VarlitFile::inject_in_place_write_failure(None);
        assert_eq!(barrier.calls, ["data", "commit"]);
        match result {
            Err(Error::MatrixPublicationUncertain { event, source }) => {
                assert_eq!(event.block_id, 1);
                assert_eq!(event.category, "data");
                assert_eq!(event.key, key);
                assert_eq!(event.slot_len, 8);
                match *source {
                    Error::Io(error) => {
                        assert_eq!(error.to_string(), "injected in-place write failure");
                    }
                    other => panic!("expected the injected I/O error, got {other:?}"),
                }
            }
            other => panic!("expected MatrixPublicationUncertain, got {other:?}"),
        }
        assert!(!hook_ran, "the hook runs only after a durable publication");
        assert_eq!(
            writer.matrix_generation(),
            generation,
            "the generation did not advance"
        );
        // The writer is poisoned: the response is to reopen and inspect.
        assert!(matches!(
            writer.write_matrix_cell(key, &Cell { value: 9 }),
            Err(Error::WriterPoisoned(_))
        ));
        drop(writer);

        // The confirmed generation holds the earlier cell and not this one.
        let reader = spec.open_reader(&path)?;
        let mut cell = Cell { value: 0 };
        reader.read_matrix_cell::<Cell>(settled, &mut cell)?;
        assert_eq!(cell.value, 1);
        assert_eq!(
            reader.matrix_cell_status::<Cell>(key)?,
            MatrixCellStatus::NotCommitted
        );
        Ok(())
    }
}

mod merge_ops {
    //! A merge op names a key; applying it needs that key's value. An op
    //! whose key has no value (never written, or deleted since) cannot be
    //! applied, and nothing is made up for it.

    use std::collections::HashMap;

    use super::*;
    use varlit::{
        VarlitBlock, VarlitFile, VarlitMerge, compact_keyed_file, merge_keyed_files, varlit_format,
    };

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 2, version = 1, kind = "variable", key = "id")]
    struct User {
        #[varlit(field_id = 1)]
        id: u64,
        #[varlit(field_id = 2)]
        name: String,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 3, version = 1, kind = "variable")]
    struct Rename {
        #[varlit(field_id = 1)]
        to: String,
    }

    impl VarlitMerge for User {
        type Op = Rename;

        fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
            self.name = op.to;
            Ok(())
        }
    }

    varlit_format! {
        pub struct Users {
            magic: b"MERGEOPS";
            version: 1;
            endian: little;
            blocks: [User, Rename];
        }
    }

    fn user(id: u64, name: &str) -> User {
        User {
            id,
            name: name.into(),
        }
    }

    fn rename(to: &str) -> Rename {
        Rename { to: to.into() }
    }

    fn materialized(path: &Path) -> varlit::Result<HashMap<u64, User>> {
        let file = Users::open_readonly(path)?;
        let mut users = HashMap::new();
        file.materialized_keyed_blocks_into::<User>(&mut users)?;
        Ok(users)
    }

    #[test]
    fn an_op_for_a_key_that_was_never_written_has_no_merge_target() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("absent.varlit");
        let mut file = Users::create(&path)?;
        file.push(&user(1, "one"))?;
        file.push_op::<User>(&1, &rename("uno"))?;
        file.flush()?;
        assert_eq!(materialized(&path)?, HashMap::from([(1, user(1, "uno"))]));

        // The op is appended as written: the key is not looked up then.
        file.push_op::<User>(&2, &rename("dos"))?;
        file.flush()?;
        drop(file);
        assert!(matches!(
            materialized(&path),
            Err(Error::MissingMergeTarget)
        ));
        Ok(())
    }

    #[test]
    fn an_op_for_a_deleted_key_has_no_merge_target() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("deleted.varlit");
        let mut file = Users::create(&path)?;
        file.push(&user(1, "one"))?;
        file.delete::<User>(&1)?;
        file.push_op::<User>(&1, &rename("uno"))?;
        file.flush()?;
        drop(file);
        assert!(matches!(
            materialized(&path),
            Err(Error::MissingMergeTarget)
        ));
        Ok(())
    }

    #[test]
    fn a_merge_refuses_a_delta_op_without_a_target_and_writes_no_output() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("base.varlit");
        let delta = dir.path().join("delta.varlit");
        let output = dir.path().join("output.varlit");
        {
            let mut file = Users::create(&base)?;
            file.push(&user(1, "one"))?;
            file.flush()?;
        }
        {
            let mut file = Users::create(&delta)?;
            file.push_op::<User>(&2, &rename("dos"))?;
            file.flush()?;
        }
        assert!(matches!(
            merge_keyed_files::<User, _>(Users::spec(), &base, &[&delta], &output),
            Err(Error::MissingMergeTarget)
        ));
        assert!(!output.exists(), "a refused merge publishes nothing");
        assert!(matches!(
            compact_keyed_file::<User, _>(Users::spec(), &delta, &output),
            Err(Error::MissingMergeTarget)
        ));
        assert!(!output.exists(), "a refused compaction publishes nothing");

        // The same op on a key the base holds merges.
        {
            let mut file = VarlitFile::create(Users::spec(), &delta)?;
            file.push_op::<User>(&1, &rename("uno"))?;
            file.flush()?;
        }
        merge_keyed_files::<User, _>(Users::spec(), &base, &[&delta], &output)?;
        assert_eq!(materialized(&output)?, HashMap::from([(1, user(1, "uno"))]));
        Ok(())
    }
}

mod fixed_replacement {
    //! `replace_fixed` overwrites a record where it lies, so the replacement
    //! must encode to the length of the record it replaces.

    use super::*;
    use varlit::{
        BlockKind, Decoder, Encoder, Endian, VarlitBlock, VarlitDecode, VarlitEmpty, VarlitEncode,
        VarlitFile, WireType, varlit_format,
    };

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 5, version = 1, kind = "fixed")]
    struct Reading {
        value: u32,
    }

    /// A hand-written type that claims to be `Reading` (its id, version,
    /// kind and schema fingerprint) and encodes eight bytes where `Reading`
    /// encodes four: the one way a fixed block arrives with another length.
    #[derive(Clone, Debug, PartialEq)]
    struct WideReading {
        value: u64,
    }

    impl VarlitEncode for WideReading {
        const WIRE_TYPE: WireType = WireType::Nested;

        fn encode_varlit(&self, encoder: &mut Encoder) -> varlit::Result<()> {
            self.value.encode_varlit(encoder)
        }
    }

    impl VarlitDecode for WideReading {
        const WIRE_TYPE: WireType = WireType::Nested;

        fn decode_varlit(decoder: &mut Decoder<'_>) -> varlit::Result<Self> {
            Ok(Self {
                value: u64::decode_varlit(decoder)?,
            })
        }
    }

    impl VarlitEmpty for WideReading {
        fn empty() -> Self {
            Self { value: 0 }
        }
    }

    impl VarlitBlock for WideReading {
        const ID: u32 = 5;
        const VERSION: u16 = 1;
        const KIND: BlockKind = BlockKind::Fixed;
        const ENDIAN: Option<Endian> = None;
        const IS_KEYED: bool = false;
        const SCHEMA_FINGERPRINT: u64 = <Reading as VarlitBlock>::SCHEMA_FINGERPRINT;
    }

    // No footer and an appended log: the routes that patch a record in place.
    varlit_format! {
        pub struct Readings {
            magic: b"FIXEDLEN";
            version: 1;
            endian: little;
            schema_hash: computed;
            log_storage: linear;
            integrity: crc32;
            index: scan_on_open;
            commit: none;
            blocks: [Reading];
        }
    }

    fn readings(path: &Path) -> varlit::Result<Vec<Reading>> {
        let file = Readings::open_readonly(path)?;
        let mut values = Vec::new();
        file.decode_blocks_into::<Reading>(&mut values)?;
        Ok(values)
    }

    #[test]
    fn a_fixed_replacement_of_another_length_is_refused_and_changes_nothing() -> varlit::Result<()>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("readings.varlit");
        let mut file = VarlitFile::create(Readings::spec(), &path)?;
        file.push(&Reading { value: 1 })?;
        file.push(&Reading { value: 2 })?;
        file.sync()?;
        let before = std::fs::read(&path)?;

        match file.replace_fixed(1, &WideReading { value: 3 }) {
            Err(Error::ReplaceSizeMismatch { old, new }) => assert_eq!((old, new), (4, 8)),
            other => panic!("expected ReplaceSizeMismatch, got {other:?}"),
        }
        // SAFETY: this handle is the only one on the file, and no reader or
        // map of it exists.
        #[allow(unsafe_code)]
        let in_place =
            unsafe { file.replace_fixed_in_place_exclusive(1, &WideReading { value: 3 }) };
        match in_place {
            Err(Error::ReplaceSizeMismatch { old, new }) => assert_eq!((old, new), (4, 8)),
            other => panic!("expected ReplaceSizeMismatch, got {other:?}"),
        }
        assert_eq!(std::fs::read(&path)?, before, "a refusal writes nothing");

        // The writer is still usable, and a replacement of the same length
        // goes through.
        file.replace_fixed(1, &Reading { value: 3 })?;
        drop(file);
        assert_eq!(
            readings(&path)?,
            [Reading { value: 1 }, Reading { value: 3 }]
        );
        Ok(())
    }
}

mod migrations {
    //! A migration reads records of one block id as a later version of the
    //! same block. Two types with different ids are two blocks.

    use super::*;
    use varlit::{VarlitBlock, VarlitMigration, varlit_format};

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 11, version = 1, kind = "fixed")]
    struct Tick {
        at: u64,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 11, version = 2, kind = "fixed")]
    struct TickV2 {
        at: u64,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 12, version = 1, kind = "fixed")]
    struct Tock {
        at: u64,
    }

    struct Bump;

    impl VarlitMigration<Tick, TickV2> for Bump {
        fn migrate(from: Tick) -> varlit::Result<TickV2> {
            Ok(TickV2 { at: from.at + 1 })
        }
    }

    impl VarlitMigration<Tick, Tock> for Bump {
        fn migrate(from: Tick) -> varlit::Result<Tock> {
            Ok(Tock { at: from.at })
        }
    }

    varlit_format! {
        pub struct Ticks {
            magic: b"MIGRATE1";
            version: 1;
            endian: little;
            blocks: [Tick, Tock];
        }
    }

    #[test]
    fn a_migration_between_two_block_ids_is_refused() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ticks.varlit");
        let mut file = Ticks::create(&path)?;
        file.push(&Tick { at: 1 })?;
        file.push(&Tock { at: 9 })?;
        file.flush()?;
        drop(file);

        let file = Ticks::open_readonly(&path)?;
        // The output is left as it was: a refusal is not an empty result.
        let mut out = vec![Tock { at: 77 }];
        match file.blocks_migrated_into::<Tick, Tock, Bump>(&mut out) {
            Err(Error::MigrationBlockIdMismatch { from, to }) => assert_eq!((from, to), (11, 12)),
            other => panic!("expected MigrationBlockIdMismatch, got {other:?}"),
        }
        assert_eq!(out, [Tock { at: 77 }]);
        match file.blocks_migrated::<Tick, Tock, Bump>() {
            Err(Error::MigrationBlockIdMismatch { from, to }) => assert_eq!((from, to), (11, 12)),
            other => panic!("expected MigrationBlockIdMismatch, got {other:?}"),
        }

        // The same records migrate to a later version of their own block.
        assert_eq!(
            file.blocks_migrated::<Tick, TickV2, Bump>()?,
            [TickV2 { at: 2 }]
        );
        Ok(())
    }
}

mod compression_algorithms {
    //! A stored record names the algorithm that compressed it with one byte.
    //! A byte this build has no algorithm for is reported as that byte.

    use super::*;
    use varlit::{VarlitBlock, varlit_format};

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 21, version = 1, kind = "variable")]
    struct Blob {
        #[varlit(field_id = 1)]
        bytes: Vec<u8>,
    }

    // Records without a footer, appended, so a record is its header and its
    // payload and the last one ends the file.
    varlit_format! {
        pub struct Chunked {
            magic: b"ALGBYTE1";
            version: 1;
            endian: little;
            schema_hash: computed;
            log_storage: linear;
            integrity: crc32;
            index: scan_on_open;
            commit: none;
            blocks: [Blob];
        }
    }

    #[cfg(feature = "compression-zstd")]
    varlit_format! {
        pub struct Enveloped {
            magic: b"ALGBYTE2";
            version: 1;
            endian: little;
            schema_hash: computed;
            log_storage: linear;
            integrity: crc32;
            index: scan_on_open;
            commit: none;
            compression: variable_blocks(
                zstd,
                level = default,
                header = record_explicit,
                min_len = 32,
                only_if_smaller = true,
                max_len = 1048576,
            );
            blocks: [Blob];
        }
    }

    /// An algorithm byte no build assigns.
    const UNKNOWN_ALGORITHM: u8 = 9;

    /// One synced `Blob` of `len` bytes; the file's bytes.
    fn written(spec: FormatSpec, len: usize) -> varlit::Result<Vec<u8>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("blob.varlit");
        let mut writer = spec.create_writer(&path)?;
        writer.push(&Blob {
            bytes: vec![7; len],
        })?;
        writer.sync()?;
        drop(writer);
        Ok(std::fs::read(&path)?)
    }

    /// Where the payload that starts with `magic` is: the last record of
    /// the file, checked against its header.
    fn payload_at(bytes: &[u8], magic: &[u8; 4]) -> usize {
        let payload = bytes
            .windows(4)
            .position(|window| window == magic)
            .expect("a payload with this magic");
        let record = payload - RECORD_HEADER_LEN;
        assert_eq!(
            payload as u64 + word_at(bytes, record + PAYLOAD_LEN_AT),
            bytes.len() as u64,
            "the record is the last one and has no footer"
        );
        payload
    }

    /// Reads the one `Blob` of `bytes` through a reader.
    fn read_back(spec: FormatSpec, bytes: &[u8]) -> varlit::Result<Vec<Blob>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("edited.varlit");
        std::fs::write(&path, bytes)?;
        let file = spec.open_readonly(&path)?;
        let mut blobs = Vec::new();
        file.decode_blocks_into::<Blob>(&mut blobs)?;
        Ok(blobs)
    }

    #[test]
    fn an_unknown_algorithm_in_a_chunked_record_is_reported_by_its_byte() -> varlit::Result<()> {
        // Longer than one 64 KiB chunk, so the payload starts with the
        // chunk header: `"VRCK" | version | algorithm | ..`, whose own
        // CRC-32 over bytes 0..20 sits at 20..24. The header's checksum and
        // the record's are both recomputed after the algorithm is changed.
        let spec = Chunked::spec();
        let mut bytes = written(spec, 70_000)?;
        assert_eq!(read_back(spec, &bytes)?.len(), 1);
        let end = bytes.len();
        let payload = payload_at(&bytes, b"VRCK");
        assert_eq!(bytes[payload + 5], 0, "stored without compression");
        bytes[payload + 5] = UNKNOWN_ALGORITHM;
        let header_crc = ring_frames::crc32(&[&bytes[payload..payload + 20]]);
        bytes[payload + 20..payload + 24].copy_from_slice(&header_crc.to_le_bytes());
        reseal_record(&mut bytes, payload - RECORD_HEADER_LEN, end, false);

        match read_back(spec, &bytes) {
            Err(Error::UnsupportedCompressionAlgorithm(byte)) => {
                assert_eq!(byte, UNKNOWN_ALGORITHM);
            }
            other => panic!("expected UnsupportedCompressionAlgorithm, got {other:?}"),
        }
        Ok(())
    }

    #[cfg(feature = "compression-zstd")]
    #[test]
    fn an_unknown_algorithm_in_a_compression_envelope_is_reported_by_its_byte() -> varlit::Result<()>
    {
        // A record-explicit compressed payload starts with the envelope
        // `"VCMP" | version | algorithm | ..`. The record checksum covers
        // it and is recomputed.
        let spec = Enveloped::spec();
        let mut bytes = written(spec, 16 * 1024)?;
        assert_eq!(read_back(spec, &bytes)?.len(), 1);
        let end = bytes.len();
        let payload = payload_at(&bytes, b"VCMP");
        assert_eq!(bytes[payload + 5], 1, "zstd");
        bytes[payload + 5] = UNKNOWN_ALGORITHM;
        reseal_record(&mut bytes, payload - RECORD_HEADER_LEN, end, false);

        match read_back(spec, &bytes) {
            Err(Error::UnsupportedCompressionAlgorithm(byte)) => {
                assert_eq!(byte, UNKNOWN_ALGORITHM);
            }
            other => panic!("expected UnsupportedCompressionAlgorithm, got {other:?}"),
        }
        Ok(())
    }
}

mod matrix_names {
    //! A matrix is addressed by the names its format declares: dimensions
    //! at create, commit flags and categories afterwards. A name the format
    //! does not declare is reported as that name.

    use super::*;
    use varlit::{MatrixDimensions, MatrixKey, varlit_format};

    varlit_format! {
        pub format Named {
            magic: b"MTXNAMES";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            dims { scan: u32, ch: u32, }
            commit: cell_bitmap {
                keyspace = [scan, ch];
                categories = [data];
                singles = [done];
                per_channel = [threshold];
            };
            blocks {
                matrix Cell(id = 1, dims = [scan, ch], category = data, tile = [4, 8]) {
                    value: u64,
                }
            }
        }
    }

    fn missing_dimension<T>(result: varlit::Result<T>) -> String {
        match result {
            Err(Error::MatrixDimensionMissing(name)) => name,
            Err(other) => panic!("expected MatrixDimensionMissing, got {other:?}"),
            Ok(_) => panic!("expected MatrixDimensionMissing, the call succeeded"),
        }
    }

    fn missing_commit<T>(result: varlit::Result<T>) -> String {
        match result {
            Err(Error::MatrixCommitMissing(name)) => name,
            Err(other) => panic!("expected MatrixCommitMissing, got {other:?}"),
            Ok(_) => panic!("expected MatrixCommitMissing, the call succeeded"),
        }
    }

    #[test]
    fn create_names_the_dimension_it_was_not_given() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("dims.varlit");
        let only_scan = MatrixDimensions::from_pairs([("scan", 8)]);
        assert_eq!(
            missing_dimension(Named::spec().create_writer_with_dims(&path, only_scan)),
            "ch"
        );
        let misspelt = MatrixDimensions::from_pairs([("scans", 8), ("ch", 8)]);
        assert_eq!(
            missing_dimension(Named::spec().create_writer_with_dims(&path, misspelt)),
            "scan"
        );
        // A growing dimension is looked up first, for its chunk height.
        let growing = Named::spec().with_growing_matrix_dimension("scan", 8);
        let only_ch = MatrixDimensions::from_pairs([("ch", 8)]);
        assert_eq!(
            missing_dimension(growing.create_writer_with_dims(&path, only_ch)),
            "scan"
        );
        Ok(())
    }

    #[test]
    fn commit_flags_and_categories_are_refused_by_the_name_asked_for() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("flags.varlit");
        let dims = MatrixDimensions::from_pairs([("scan", 8), ("ch", 8)]);
        let mut writer = Named::spec().create_writer_with_dims(&path, dims)?;

        assert_eq!(
            missing_commit(writer.is_matrix_single_committed("finished")),
            "finished"
        );
        assert_eq!(
            missing_commit(writer.set_matrix_single_committed("finished", true)),
            "finished"
        );
        assert_eq!(
            missing_commit(writer.is_matrix_channel_committed("limit", 0)),
            "limit"
        );
        assert_eq!(
            missing_commit(writer.set_matrix_channel_committed("limit", 0, true)),
            "limit"
        );
        // A declared per-channel flag has one bit per channel and no more.
        assert_eq!(
            missing_commit(writer.set_matrix_channel_committed("threshold", 8, true)),
            "threshold"
        );
        assert_eq!(
            missing_commit(writer.is_matrix_channel_committed("threshold", 8)),
            "threshold"
        );
        // A cell category is a commit name too.
        assert_eq!(
            missing_commit(writer.clear_matrix_cell_by_category("spectra", MatrixKey::new(0, 0))),
            "spectra"
        );
        assert_eq!(
            missing_commit(writer.clear_matrix_category("spectra")),
            "spectra"
        );

        // The declared names work on the same handle.
        writer.set_matrix_single_committed("done", true)?;
        writer.set_matrix_channel_committed("threshold", 7, true)?;
        writer.sync()?;
        assert!(writer.is_matrix_single_committed("done")?);
        assert!(writer.is_matrix_channel_committed("threshold", 7)?);
        assert_eq!(writer.clear_matrix_category("data")?, 0);
        Ok(())
    }
}

mod layouts {
    //! A custom layout with two kinds of segment, told apart by the literal
    //! bytes their lead-ins start with.

    use super::*;
    use varlit::{SegmentWrite, varlit_format};

    varlit_format! {
        pub format TwoKinds {
            magic: b"TWOK";
            version: 1;
            endian: little;
            schema_hash: computed;
            extension: "twok";
            preset: none;

            layout {
                file_header TwoKindsHeader {
                    bytes signature = b"TWO!";
                    u16 header_version = 1;
                }

                segment MetaSegment repeat until_eof {
                    lead_in MetaLeadIn {
                        bytes tag = b"STAG";
                        u16 kind = 1;
                        i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                        i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                    }

                    metadata MetaMetadata;
                    raw_region MetaRaw;
                }

                segment RawSegment repeat until_eof {
                    lead_in RawLeadIn {
                        bytes tag = b"STAG";
                        u16 kind = 2;
                        i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                        i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                    }

                    metadata RawMetadata;
                    raw_region RawRaw;
                }
            }
        }
    }

    /// The file header: `"TWO!"` and a `u16`.
    const FILE_HEADER_LEN: usize = 6;
    /// A lead-in: the tag, the kind and two `i64` offsets.
    const LEAD_IN_LEN: usize = 4 + 2 + 8 + 8;

    /// A meta segment, then a raw one. Returns where the second starts.
    fn written(path: &Path) -> varlit::Result<u64> {
        let mut writer = TwoKinds::create_layout_writer(path)?;
        writer.write_segment(SegmentWrite::new("MetaSegment", &[], &[], b"meta", b"one"))?;
        writer.flush()?;
        let second = std::fs::metadata(path)?.len();
        writer.write_segment(SegmentWrite::new("RawSegment", &[], &[], b"m", b"two"))?;
        writer.flush()?;
        Ok(second)
    }

    #[test]
    fn a_lead_in_that_is_no_declared_segment_matches_none() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("kinds.twok");
        let second = written(&path)?;
        assert_eq!(
            second as usize,
            FILE_HEADER_LEN + LEAD_IN_LEN + b"meta".len() + b"one".len()
        );
        let reader = TwoKinds::open_layout_reader(&path)?;
        assert_eq!(reader.segment_count(), 2);
        drop(reader);

        // The second segment's kind becomes one neither segment declares.
        let mut bytes = std::fs::read(&path)?;
        let kind_at = second as usize + 4;
        assert_eq!(bytes[kind_at..kind_at + 2], 2u16.to_le_bytes());
        bytes[kind_at..kind_at + 2].copy_from_slice(&3u16.to_le_bytes());
        std::fs::write(&path, &bytes)?;
        match TwoKinds::open_layout_reader(&path) {
            Err(Error::LayoutNoMatchingSegment { offset }) => assert_eq!(offset, second),
            Err(other) => panic!("expected LayoutNoMatchingSegment, got {other:?}"),
            Ok(_) => panic!("expected LayoutNoMatchingSegment, the file opened"),
        }
        Ok(())
    }

    #[test]
    fn a_file_shorter_than_the_declared_file_header_is_a_truncated_header() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("short.twok");
        written(&path)?;
        let bytes = std::fs::read(&path)?;
        for len in [0, 1, FILE_HEADER_LEN - 1] {
            std::fs::write(&path, &bytes[..len])?;
            match TwoKinds::open_layout_reader(&path) {
                Err(Error::LayoutTruncatedHeader { offset }) => assert_eq!(offset, 0, "{len}"),
                Err(other) => panic!("{len} bytes: expected LayoutTruncatedHeader, got {other:?}"),
                Ok(_) => panic!("{len} bytes: expected LayoutTruncatedHeader, the file opened"),
            }
        }
        // The header alone is a file with no segments.
        std::fs::write(&path, &bytes[..FILE_HEADER_LEN])?;
        assert_eq!(TwoKinds::open_layout_reader(&path)?.segment_count(), 0);
        Ok(())
    }

    #[test]
    fn writing_a_segment_the_layout_does_not_declare_is_refused_by_name() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("undeclared.twok");
        let mut writer = TwoKinds::create_layout_writer(&path)?;
        match writer.write_segment(SegmentWrite::new("DataSegment", &[], &[], b"m", b"raw")) {
            Err(Error::LayoutSegmentMissing(name)) => assert_eq!(name, "DataSegment"),
            other => panic!("expected LayoutSegmentMissing, got {other:?}"),
        }
        // Nothing of it was written, and the writer goes on.
        writer.write_segment(SegmentWrite::new("RawSegment", &[], &[], b"m", b"raw"))?;
        writer.flush()?;
        drop(writer);
        let reader = TwoKinds::open_layout_reader(&path)?;
        assert_eq!(reader.segment_count(), 1);
        assert_eq!(reader.segment(0)?.expect("segment 0").name, "RawSegment");
        Ok(())
    }

    #[test]
    fn reading_past_the_last_segment_of_a_kind_names_the_kind_and_the_index() -> varlit::Result<()>
    {
        // The generated readers count each kind's segments on their own:
        // the file has two segments and one of each kind.
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ordinals.twok");
        written(&path)?;
        let reader = TwoKinds::open_layout_reader(&path)?;
        let mut out = Vec::new();
        reader.read_meta_segment_raw_into(0, &mut out)?;
        assert_eq!(out, b"one");
        reader.read_raw_segment_raw_into(0, &mut out)?;
        assert_eq!(out, b"two");

        let out_of_bounds = |result: varlit::Result<()>| match result {
            Err(Error::LayoutSegmentIndexOutOfBounds { segment, index }) => (segment, index),
            other => panic!("expected LayoutSegmentIndexOutOfBounds, got {other:?}"),
        };
        assert_eq!(
            out_of_bounds(reader.read_meta_segment_raw_into(1, &mut out)),
            ("MetaSegment".to_string(), 1)
        );
        assert_eq!(
            out_of_bounds(reader.read_raw_segment_metadata_into(1, &mut out)),
            ("RawSegment".to_string(), 1)
        );
        assert_eq!(
            out_of_bounds(reader.read_raw_segment_raw_range_into(7, 0, 1, &mut out)),
            ("RawSegment".to_string(), 7)
        );
        assert_eq!(
            out_of_bounds(reader.read_meta_segment_metadata_range_into(2, 0, 1, &mut out)),
            ("MetaSegment".to_string(), 2)
        );
        // The typed getter answers the same question with `None`.
        assert!(reader.meta_segment(1)?.is_none());
        Ok(())
    }
}
