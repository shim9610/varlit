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
//!
//! A `KeyedBatch` encodes each key and value after every earlier operation
//! in its buffer, so there the prefix was the whole batch: once it passed the
//! record limit, every later put of a block with a `HashMap` field was
//! refused, with room left in the batch.

use std::collections::{BTreeMap, HashMap};

use varlit::{
    Error, KeyedBatch, KeyedStorage, ResourceLimits, StreamOptions, VarlitBlock, VarlitStreamWriter,
};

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

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "variable", key = "id")]
struct KeyedHashed {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    tags: HashMap<u64, u64>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "variable", key = "id")]
struct KeyedOrdered {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    tags: BTreeMap<u64, u64>,
}

varlit::varlit_format! {
    struct KeyedMapFormat {
        magic: b"VRMAPLMK";
        version: 1;
        endian: little;
        blocks: [KeyedHashed, KeyedOrdered];
    }
}

fn keyed_spec() -> varlit::FormatSpec {
    KeyedMapFormat::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_resource_limits(ResourceLimits::MISSING.with_max_record_payload_len(LIMIT))
}

fn keyed_values(id: u64, entries: u64) -> (KeyedHashed, KeyedOrdered) {
    let tags: BTreeMap<u64, u64> = (0..entries).map(|key| (key, key * 3)).collect();
    (
        KeyedHashed {
            id,
            tags: tags.iter().map(|(key, value)| (*key, *value)).collect(),
        },
        KeyedOrdered { id, tags },
    )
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
#[allow(deprecated)]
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

/// The issue's case: a batch with room for a thousand small records refused a
/// `HashMap` put once the batch held more bytes than one record may.
#[test]
fn a_keyed_batch_takes_small_hash_map_records_until_it_is_full() -> varlit::Result<()> {
    let mut hashed = KeyedBatch::<KeyedHashed>::new(
        keyed_spec(),
        Vec::with_capacity(1 << 20),
        Vec::with_capacity(1000),
    )?;
    let mut ordered = KeyedBatch::<KeyedOrdered>::new(
        keyed_spec(),
        Vec::with_capacity(1 << 20),
        Vec::with_capacity(1000),
    )?;
    for id in 0..1000 {
        let (by_hash, by_order) = keyed_values(id, 1);
        ordered.push(&by_order)?;
        hashed.push(&by_hash)?;
    }
    assert_eq!(hashed.len(), 1000);
    assert_eq!(ordered.len(), 1000);
    Ok(())
}

/// Puts accepted before the batch reports it is full.
fn puts_until_full(mut put: impl FnMut(u64) -> varlit::Result<()>) -> u64 {
    let mut id = 0;
    loop {
        match put(id) {
            Ok(()) => id += 1,
            Err(Error::LimitExceeded { resource, .. }) => {
                assert_eq!(resource, "keyed batch bytes", "after {id} puts");
                return id;
            }
            Err(other) => panic!("expected LimitExceeded, got {other:?}"),
        }
    }
}

/// A batch whose byte buffer fills up refuses a `HashMap` put at the same
/// operation a `BTreeMap` put is refused, with the batch's own resource.
#[test]
fn a_keyed_batch_fills_up_at_the_same_put_for_both_maps() -> varlit::Result<()> {
    let capacity = 1 << 16;
    let mut hashed = KeyedBatch::<KeyedHashed>::new(
        keyed_spec(),
        Vec::with_capacity(capacity),
        Vec::with_capacity(capacity),
    )?;
    let mut ordered = KeyedBatch::<KeyedOrdered>::new(
        keyed_spec(),
        Vec::with_capacity(capacity),
        Vec::with_capacity(capacity),
    )?;
    let by_order = puts_until_full(|id| ordered.push(&keyed_values(id, 1).1));
    let by_hash = puts_until_full(|id| hashed.push(&keyed_values(id, 1).0));
    assert!(by_order > 1000, "the batch holds many records: {by_order}");
    assert_eq!(by_hash, by_order);
    Ok(())
}
