//! A `HashMap`'s encode pre-check counts only the bytes the encoder appends
//! (#199).
//!
//! The pre-check refuses, before sorting the entries, a map whose smallest
//! possible encoding cannot fit the limit. It added the encoder's whole
//! output, so on an encoder that appends after bytes already in its buffer
//! (the record header placeholder of a stream push, the chunk-table room of a
//! native variable push, a keyed value after its key) it counted that prefix
//! against a limit that covers only the appended bytes, and refused records
//! that fit. A `BTreeMap` of the same entries, which has no pre-check, was
//! accepted. Both are now accepted and refused at exactly the same sizes.

use std::collections::{BTreeMap, HashMap};

use varlit::{Error, ResourceLimits, StreamOptions, VarlitBlock, VarlitStreamWriter};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Hashed {
    #[varlit(field_id = 1)]
    tags: HashMap<u64, u64>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct Ordered {
    #[varlit(field_id = 1)]
    tags: BTreeMap<u64, u64>,
}

varlit::varlit_format! {
    struct MapFormat {
        magic: b"VRMAPLIM";
        version: 1;
        endian: little;
        blocks: [Hashed, Ordered];
    }
}

const LIMIT: u64 = 4096;

fn spec() -> varlit::FormatSpec {
    MapFormat::spec()
        .with_resource_limits(ResourceLimits::MISSING.with_max_logical_payload_len(LIMIT))
}

/// Entry counts around the limit: each entry encodes to 16 bytes.
fn counts() -> std::ops::RangeInclusive<u64> {
    (LIMIT / 16 - 8)..=(LIMIT / 16 + 2)
}

fn values(entries: u64) -> (Hashed, Ordered) {
    let tags: BTreeMap<u64, u64> = (0..entries).map(|key| (key, key * 3)).collect();
    (
        Hashed {
            tags: tags.iter().map(|(key, value)| (*key, *value)).collect(),
        },
        Ordered { tags },
    )
}

/// Whether a push succeeded, and if not, that it failed on the limit.
fn accepted<T>(result: varlit::Result<T>) -> bool {
    match result {
        Ok(_) => true,
        Err(Error::LimitExceeded { .. }) => false,
        Err(other) => panic!("expected LimitExceeded, got {other:?}"),
    }
}

#[test]
fn a_native_push_accepts_a_hash_map_wherever_it_accepts_a_btree_map() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut file = varlit::VarlitFile::create(spec(), directory.path().join("native.varlit"))?;
    let mut fits = 0;
    for entries in counts() {
        let (hashed, ordered) = values(entries);
        let by_order = accepted(file.push(&ordered));
        let by_hash = accepted(file.push(&hashed));
        assert_eq!(by_hash, by_order, "{entries} entries");
        fits += u64::from(by_order);
    }
    assert!(
        fits > 0 && fits < counts().count() as u64,
        "the sweep crosses the limit"
    );
    Ok(())
}

#[test]
fn a_stream_push_accepts_a_hash_map_wherever_it_accepts_a_btree_map() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut writer = VarlitStreamWriter::create(
        spec(),
        directory.path().join("stream.varlit"),
        StreamOptions::default(),
    )?;
    let mut fits = 0;
    for entries in counts() {
        let (hashed, ordered) = values(entries);
        let by_order = accepted(writer.push_info(&ordered));
        let by_hash = accepted(writer.push_info(&hashed));
        assert_eq!(by_hash, by_order, "{entries} entries");
        fits += u64::from(by_order);
    }
    assert!(
        fits > 0 && fits < counts().count() as u64,
        "the sweep crosses the limit"
    );
    writer.sync()?;
    Ok(())
}
