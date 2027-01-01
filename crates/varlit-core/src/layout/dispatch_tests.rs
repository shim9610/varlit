//! The segment dispatch against a table `FormatSpec::validate` would refuse.
//!
//! Every open validates the format first, and validation refuses two segment
//! keys of which one is a prefix of the other. The scan still answers for
//! such a table, because picking the first match would read the file as the
//! wrong segment.
use super::*;

fn spec() -> FormatSpec {
    FormatSpec::new(
        b"DISPATCH",
        1,
        Endian::Little,
        0,
        crate::IndexPolicy::ScanOnOpen,
        crate::IntegrityPolicy::None,
        crate::RecoveryPolicy::Strict,
        crate::ManifestPolicy::None,
        &[],
    )
    .with_read_limits(crate::ReadLimits::finite_all(u64::MAX))
}

fn candidate(name: &'static str, key: &[u8]) -> SegmentDispatch {
    SegmentDispatch {
        descriptor: SegmentDescriptor::new(
            name,
            crate::SegmentRepeat::UntilEof,
            crate::LeadInDescriptor::new(name, &[]),
            crate::MetadataDescriptor::new(name, crate::LayoutBytesSource::Caller),
            crate::RawRegionDescriptor::new(name, crate::LayoutBytesSource::Caller),
            None,
        ),
        key: Some(key.to_vec()),
        lead_in_len: key.len() as u64,
    }
}

fn select(bytes: &[u8], dispatch: &[SegmentDispatch]) -> Result<usize> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("segments");
    std::fs::write(&path, bytes).unwrap();
    let snapshot = SnapshotFile::new(File::open(&path).unwrap())?;
    let mut cursor = snapshot.cursor_at(0)?;
    select_segment_descriptor(spec(), dispatch, &mut cursor, 0, bytes.len() as u64)
}

#[test]
fn two_keys_that_match_at_one_offset_are_ambiguous() {
    let dispatch = [candidate("Short", b"PA"), candidate("Long", b"PART")];
    assert!(matches!(
        select(b"PARTICLE", &dispatch),
        Err(Error::LayoutAmbiguousSegment { offset: 0 })
    ));
}

#[test]
fn one_matching_key_selects_its_segment() {
    let dispatch = [candidate("Short", b"PA"), candidate("Long", b"PART")];
    assert_eq!(select(b"PAGE", &dispatch).unwrap(), 0);
    let dispatch = [candidate("Data", b"DATA"), candidate("Part", b"PART")];
    assert_eq!(select(b"PARTICLE", &dispatch).unwrap(), 1);
}
