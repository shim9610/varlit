use super::*;

/// Distinct, non-symmetric values in every field: a transposition of two
/// roles moves at least two bytes.
const PROBE_HEADER: RecordHeaderFields = RecordHeaderFields {
    block_id: 0x1122_3344,
    block_version: 0x5566,
    flags: 0x7788,
    sequence: 0x99AA_BBCC_DDEE_FF00,
    payload_len: 0,
    checksum: 0x0102_0304,
    uncompressed_len_hint: 0x0506_0708,
};

const PROBE_FOOTER: RecordFooterFields = RecordFooterFields {
    prev_same_block_offset: Some(0x1122_3344_5566_7788),
    prev_same_key_offset: Some(0x0102_0304_0506_0708),
    // Zero, so the captured bytes below stay the bytes this format has
    // always written: `LivenessPolicy::None` never sets a bit here, and
    // that is what "the option is inert when off" means at this layer.
    mutable_flags: 0,
};

/// Captured from the build before the role dispatch replaced the
/// field-name dispatch, by printing `encode_native_record_header`'s output
/// for `PROBE_HEADER`.
const PROBE_HEADER_BYTES: [u8; crate::file::RECORD_HEADER_LEN as usize] = [
    0x44, 0x33, 0x22, 0x11, // block_id
    0x66, 0x55, // block_version
    0x88, 0x77, // flags
    0x00, 0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, // sequence
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // payload_len
    0x04, 0x03, 0x02, 0x01, // checksum
    0x08, 0x07, 0x06, 0x05, // uncompressed_len_hint
];

/// Same capture, for `encode_native_record_footer(PROBE_FOOTER)`.
const PROBE_FOOTER_BYTES: [u8; crate::file::RECORD_FOOTER_LEN as usize] = [
    0x56, 0x52, 0x46, 0x31, // magic "VRF1"
    0x01, 0x00, // footer_version
    0x03, 0x00, // footer_flags: prev_same_block | prev_same_key
    0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // prev_same_block_offset
    0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // prev_same_key_offset
    0x00, 0x00, 0x00, 0x00, // footer_crc32
    0x00, 0x00, 0x00, 0x00, // reserved
];

/// The safety assertion for the role dispatch, not a speed assertion.
///
/// A `role` transposed between two same-width adjacent fields — `checksum`
/// and `uncompressed_len_hint`, say — round-trips symmetrically and is
/// invisible to every encode/decode test in the workspace. It is not
/// invisible here: every probe field holds a distinct, non-symmetric value,
/// so any transposition moves at least two bytes away from the literal
/// captured from the pre-change build.
#[test]
fn native_record_header_bytes_are_unchanged_by_the_role_dispatch() {
    let header = encode_native_record_header(PROBE_HEADER, 0x40, 32)
        .expect("probe header encodes within a 32-byte header");
    assert_eq!(header, PROBE_HEADER_BYTES);

    let footer = encode_native_record_footer(PROBE_FOOTER).expect("probe footer encodes");
    assert_eq!(footer.as_slice(), PROBE_FOOTER_BYTES.as_slice());
}

/// The decoders must read back exactly what the byte literals hold, so a
/// role transposed on the *decode* side alone is caught too.
#[test]
fn native_record_header_and_footer_decode_the_captured_bytes() {
    let decoded = read_native_record_header(&mut PROBE_HEADER_BYTES.as_slice(), 0x40)
        .expect("captured header decodes");
    assert_eq!(decoded.fields, PROBE_HEADER);
    assert_eq!(decoded.lead_in_len, crate::file::RECORD_HEADER_LEN);

    let record_offset = 0x1122_3344_5566_7789;
    let footer = decode_native_record_footer(
        PROBE_FOOTER_BYTES.as_slice(),
        record_offset + 64,
        record_offset,
    )
    .expect("captured footer decodes");
    assert_eq!(footer, PROBE_FOOTER);
}

#[test]
fn scalar_header_decoder_matches_table_on_full_width_values_and_short_io() {
    let mut state = 0x582a_637c_9ed4_f013u64;
    for _ in 0..128 {
        let mut bytes = [0; 32];
        for byte in &mut bytes {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
        let actual = read_native_record_header(&mut bytes.as_slice(), u64::MAX).unwrap();
        let expected =
            read_native_record_header_reference(&mut bytes.as_slice(), u64::MAX).unwrap();
        assert_eq!(actual, expected);
    }
    struct ShortRead<'a> {
        bytes: &'a [u8],
        at: usize,
        chunk: usize,
        fail: Option<usize>,
        interrupted: bool,
    }
    impl Read for ShortRead<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.interrupted {
                self.interrupted = false;
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            if self.fail == Some(self.at) {
                return Err(std::io::ErrorKind::Other.into());
            }
            let len = out
                .len()
                .min(self.chunk)
                .min(self.bytes.len() - self.at)
                .min(self.fail.unwrap_or(usize::MAX) - self.at);
            out[..len].copy_from_slice(&self.bytes[self.at..self.at + len]);
            self.at += len;
            Ok(len)
        }
    }
    for cut in 0..=32 {
        for chunk in [1, 3, 32] {
            for fail in [None, Some(cut)] {
                let bytes = if fail.is_some() {
                    &PROBE_HEADER_BYTES[..]
                } else {
                    &PROBE_HEADER_BYTES[..cut]
                };
                let new_reader = || ShortRead {
                    bytes,
                    at: 0,
                    chunk,
                    fail,
                    interrupted: true,
                };
                let mut a = new_reader();
                let mut b = new_reader();
                let actual = read_native_record_header(&mut a, 123);
                let expected = read_native_record_header_reference(&mut b, 123);
                match (actual, expected) {
                    (Ok(a), Ok(b)) => assert_eq!(a, b),
                    (Err(Error::Io(a)), Err(Error::Io(b))) => assert_eq!(a.kind(), b.kind()),
                    other => panic!("header result mismatch: {other:?}"),
                }
                assert_eq!(a.at, b.at);
            }
        }
    }
}

#[test]
fn scalar_footer_decoder_matches_table_on_corruption_and_pointer_edges() {
    fn compare(bytes: &[u8], record: u64) {
        let actual = decode_native_record_footer(bytes, 777, record);
        let expected = decode_native_record_footer_reference(bytes, 777, record);
        match (actual, expected) {
            (Ok(a), Ok(b)) => assert_eq!(a, b),
            (
                Err(Error::InvalidRecordFooter { offset: a }),
                Err(Error::InvalidRecordFooter { offset: b }),
            ) => assert_eq!(a, b),
            other => panic!("footer result mismatch: {other:?}"),
        }
    }
    for len in 0..=33 {
        compare(&[0; 33][..len], 100);
    }
    for at in 0..32 {
        for value in 0..=u8::MAX {
            let mut bytes = PROBE_FOOTER_BYTES;
            bytes[at] = value;
            compare(&bytes, u64::MAX);
        }
    }
    for record in [0, 1, 2, u64::MAX - 1, u64::MAX] {
        for previous in [0, 1, record.saturating_sub(1), record, u64::MAX] {
            for flags in 0..8u16 {
                let mut bytes = PROBE_FOOTER_BYTES;
                bytes[6..8].copy_from_slice(&flags.to_le_bytes());
                bytes[8..16].copy_from_slice(&previous.to_le_bytes());
                bytes[16..24].copy_from_slice(&previous.to_le_bytes());
                compare(&bytes, record);
            }
        }
    }
}

/// The length contract is discharged at compile time; assert that the two
/// published constants are what the tables actually sum to, so a reader of
/// this module does not have to trust the `const _: ()` block alone.
#[test]
fn record_field_tables_sum_to_the_published_lengths() {
    assert_eq!(native_record_header_len(), crate::file::RECORD_HEADER_LEN);
    assert_eq!(native_record_footer_len(), crate::file::RECORD_FOOTER_LEN);
}

/// The plan's extension length must be the length the writer emits.
///
/// `native_file_header_plan_extension_len` restates the writer's terms, and
/// a term left out of it does not fail to compile — it publishes a header
/// length short by exactly that block, which puts the first record inside
/// it. So the two are compared directly, over every combination of the
/// blocks that make up the region.
#[test]
fn the_plan_extension_length_is_the_length_the_writer_emits() {
    use crate::{
        CommitPolicy, FormatSpecBuilder, HeaderSlotIntegrity, HeaderSlots, IndexPolicy,
        LivenessPolicy, ReadLimits,
    };

    const HEADER_BLOCK: u32 = 7;
    const BLOCKS: &[crate::BlockDescriptor] = &[crate::BlockDescriptor {
        id: HEADER_BLOCK,
        name: "header_block",
        version: 1,
        kind: crate::BlockKind::Variable,
        fields: &[],
    }];
    let base = FormatSpecBuilder::new()
        .magic(b"PLNEXTLN")
        .blocks(BLOCKS)
        .read_limits(ReadLimits::TRUSTED_UNBOUNDED)
        .build()
        .expect("base spec");

    let chained = base
        .with_index_policy(IndexPolicy::BlockOffsetChain)
        .with_commit_policy(CommitPolicy::TransactionMarker(
            crate::TransactionMarkerMode::OnFlush,
        ));
    let slots = HeaderSlots::new(512, HeaderSlotIntegrity::Rolling, &[HEADER_BLOCK]);

    // Mutated only by the `integrity`-gated block below, so without that
    // feature the `mut` is genuinely unused. Annotated rather than
    // restructured, so both halves of the case list stay in one place.
    #[cfg_attr(not(feature = "integrity"), allow(unused_mut))]
    let mut cases: Vec<(&str, FormatSpec)> = vec![
        ("bare", base),
        ("header_slots", base.with_header_slots(slots)),
        (
            "liveness",
            chained.with_liveness_policy(LivenessPolicy::FooterFlags),
        ),
        (
            "liveness + header_slots",
            chained
                .with_liveness_policy(LivenessPolicy::FooterFlags)
                .with_header_slots(slots),
        ),
    ];

    // `header_tails` checksums its slots and so demands `IntegrityPolicy::Crc32`,
    // which is refused at create when the `integrity` feature is off. The
    // region under test demands nothing of the sort — that is what its own
    // feature-independent checksum buys — so only these two cases are gated.
    #[cfg(feature = "integrity")]
    {
        let tails = chained
            .with_integrity_policy(crate::IntegrityPolicy::Crc32)
            .with_index_policy(IndexPolicy {
                header_tails: true,
                ..IndexPolicy::BlockOffsetChain
            });
        cases.push(("header_tails", tails));
        cases.push((
            "all three",
            tails
                .with_liveness_policy(LivenessPolicy::FooterFlags)
                .with_header_slots(slots),
        ));
    }

    for (name, spec) in cases {
        spec.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
        let written = crate::file::file_header_extensions(spec)
            .unwrap_or_else(|e| panic!("{name}: {e}"))
            .len() as u64;
        assert_eq!(
            native_file_header_plan_extension_len(spec),
            written,
            "{name}: the plan and the writer disagree about the extension region",
        );
    }
}

/// The builder's dropped `liveness_policy` changed the schema hash, so the
/// migration note has to say so. Measured rather than asserted.
#[test]
fn liveness_policy_moves_the_schema_hash() {
    use crate::{CommitPolicy, FormatSpecBuilder, IndexPolicy, LivenessPolicy, ReadLimits};

    const BLOCKS: &[crate::BlockDescriptor] = &[crate::BlockDescriptor {
        id: 7,
        name: "b",
        version: 1,
        kind: crate::BlockKind::Variable,
        fields: &[],
    }];
    let base = FormatSpecBuilder::new()
        .magic(b"LIVEHASH")
        .blocks(BLOCKS)
        .read_limits(ReadLimits::TRUSTED_UNBOUNDED)
        .index_policy(IndexPolicy::BlockOffsetChain)
        .commit_policy(CommitPolicy::TransactionMarker(
            crate::TransactionMarkerMode::OnFlush,
        ))
        .build()
        .expect("spec");
    assert_ne!(
        base.computed_schema_hash(),
        base.with_liveness_policy(LivenessPolicy::FooterFlags)
            .computed_schema_hash(),
    );
}
