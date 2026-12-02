// Open digests: the sequence mark round trip, unknown flags, and agreement
// between the digest route and the scan route.

// Included by `tests.rs`, whose module it shares.

/// The digest's sequence mark counts the digest record itself.
///
/// `Available(next)` means `next` is the number the digest is about to
/// take, so the mark once it is down is `next`. Storing `next - 1` reported
/// the digest's own sequence as unused, and a writer seeded from that
/// digest would hand it out a second time. The encode/decode pair is the
/// whole of what can be checked here without a writer, and it is where the
/// off-by-one lived.
#[test]
fn a_digest_sequence_mark_survives_the_round_trip_including_the_last_number() {
    for mark in [
        None,
        Some(0u64),
        Some(1),
        Some(u64::MAX - 1),
        Some(u64::MAX),
    ] {
        let payload =
            encode_digest_payload(test_spec(), mark, &[(7, 128)], 4096).expect("encode digest");
        let decoded = decode_digest_payload(&payload, 64, 4096, 4200).expect("decode digest");
        assert_eq!(
            decoded.sequence_high_water, mark,
            "a mark of {mark:?} did not survive the round trip"
        );
    }
}

/// `u64::MAX` is a real mark, not the absence of one.
///
/// It used to be the sentinel for "no mark", which made the two
/// indistinguishable on the wire and left `SequenceState::Exhausted`
/// unrepresentable — the decode arm that maps it was unreachable.
#[test]
fn the_last_sequence_number_is_not_the_absence_of_one() {
    let spec = test_spec();
    let present =
        encode_digest_payload(spec, Some(u64::MAX), &[(7, 128)], 4096).expect("encode present");
    let absent = encode_digest_payload(spec, None, &[(7, 128)], 4096).expect("encode absent");
    assert_ne!(present, absent, "a real u64::MAX mark encodes as no mark");
    assert_eq!(
        decode_digest_payload(&present, 64, 4096, 4200)
            .expect("decode")
            .sequence_high_water,
        Some(u64::MAX)
    );
    assert_eq!(
        decode_digest_payload(&absent, 64, 4096, 4200)
            .expect("decode")
            .sequence_high_water,
        None
    );
}

/// A flag this build does not define means the writer meant more by this
/// record than this build knows, so it is answered with the scan rather
/// than half-understood. The field was written as zero and never read,
/// which foreclosed exactly this evolution path.
#[test]
fn a_digest_with_an_unknown_flag_is_refused() {
    let mut payload =
        encode_digest_payload(test_spec(), Some(9), &[(7, 128)], 4096).expect("encode digest");
    payload[6..8].copy_from_slice(&(DIGEST_FLAGS_KNOWN | 0x0002).to_le_bytes());
    assert!(matches!(
        decode_digest_payload(&payload, 64, 4096, 4200),
        Err(Error::InvalidIndexSegment)
    ));
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplaceString(String);

impl crate::VarlitEmpty for ReplaceString {
    fn empty() -> Self {
        Self(String::new())
    }
}

impl VarlitEncode for ReplaceString {
    const WIRE_TYPE: crate::WireType = crate::WireType::String;

    fn encode_varlit(&self, encoder: &mut crate::Encoder) -> Result<()> {
        self.0.encode_varlit(encoder)
    }
}

impl VarlitDecode for ReplaceString {
    const WIRE_TYPE: crate::WireType = crate::WireType::String;

    fn decode_varlit(decoder: &mut crate::Decoder<'_>) -> Result<Self> {
        Ok(Self(String::decode_varlit(decoder)?))
    }
}

impl VarlitBlock for ReplaceString {
    const ID: u32 = 43;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Variable;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = 0x4649_4C45_0000_002B;
}

impl VarlitReplaceBlock for ReplaceString {
    fn validate_replacement(_old: &Self, _new: &Self) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplaceKeyed {
    key: u64,
    value: String,
}

impl VarlitEncode for ReplaceKeyed {
    const WIRE_TYPE: crate::WireType = <(u64, String) as VarlitEncode>::WIRE_TYPE;

    fn encode_varlit(&self, encoder: &mut crate::Encoder) -> Result<()> {
        (self.key, self.value.clone()).encode_varlit(encoder)
    }
}

impl VarlitDecode for ReplaceKeyed {
    const WIRE_TYPE: crate::WireType = <(u64, String) as VarlitDecode>::WIRE_TYPE;

    fn decode_varlit(decoder: &mut crate::Decoder<'_>) -> Result<Self> {
        let (key, value) = <(u64, String)>::decode_varlit(decoder)?;
        Ok(Self { key, value })
    }
}

impl VarlitBlock for ReplaceKeyed {
    const ID: u32 = 44;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Variable;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = true;
    const SCHEMA_FINGERPRINT: u64 = 0x4649_4C45_0000_002C;
}

impl VarlitKeyedBlock for ReplaceKeyed {
    type Key = u64;

    fn key(&self) -> Self::Key {
        self.key
    }
}

impl VarlitReplaceBlock for ReplaceKeyed {
    fn validate_replacement(old: &Self, new: &Self) -> Result<()> {
        if old.key == new.key {
            Ok(())
        } else {
            Err(Error::ReplacementKeyMismatch)
        }
    }
}

fn digest_test_spec() -> FormatSpec {
    const BLOCKS: &[BlockDescriptor] = &[BlockDescriptor {
        id: 12,
        name: "line",
        version: 1,
        kind: BlockKind::Variable,
        fields: &[],
    }];
    let spec = FormatSpec::new(
        b"VSDIG",
        1,
        Endian::Little,
        0,
        IndexPolicy::BlockOffsetChain,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        BLOCKS,
    )
    .with_read_limits(crate::ReadLimits::finite_all(u64::MAX));
    spec.with_index_policy(spec.index_policy.with_open_digest_on_flush(true))
}

/// The two open routes must agree on what sequence the next append takes.
///
/// This is the assertion the encode/decode round trip cannot make, and it
/// is where the off-by-one actually lived: the digest stored the high-water
/// mark as it stood *before* its own record, so a digest open reported the
/// digest's own sequence as still unused. The scan open frames that record
/// like any other and counts it.
///
/// Latent today only because the digest route builds read-only handles;
/// the day a writer is seeded from a digest it is a sequence handed out
/// twice. Pinned here rather than left to that day.
#[test]
fn the_digest_route_and_the_scan_route_agree_on_the_next_sequence() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("digest-sequence.varlit");
    let mut file = VarlitFile::create(digest_test_spec(), &path)?;
    for _ in 0..4 {
        file.push_info_for_test(12, b"row")?;
    }
    file.flush()?;
    drop(file);

    let scanned = VarlitFile::open_readonly(digest_test_spec(), &path)?;
    let (lazy, source) = VarlitFile::open_readonly_lazy_with_report(digest_test_spec(), &path)?;
    assert_eq!(
        source,
        LazyOpenSource::Digest,
        "the fixture fell back to the scan, so this case compares nothing",
    );
    assert_eq!(
        lazy.sequence_state, scanned.sequence_state,
        "the digest open disagrees with the scan on the next sequence",
    );
    Ok(())
}
