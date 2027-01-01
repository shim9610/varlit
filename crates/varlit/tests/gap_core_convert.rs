//! Converting a stream file large enough that the new file is committed
//! part-way, into targets with and without commit markers.

#![allow(deprecated)] // exercises the deprecated stream handles

use std::path::Path;

use varlit::{
    FormatSpec, StreamOptions, VarlitBlock, VarlitEmpty, VarlitFile, VarlitStreamWriter,
    varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "id")]
struct User {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    name: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "fixed")]
struct Tick {
    step: u64,
}

varlit_format! {
    pub struct Streamed {
        magic: b"GCCONVS1";
        version: 1;
        endian: little;
        commit: record_footer;
        integrity: crc32_with_header;
        blocks: [User, Tick];
    }
}

varlit_format! {
    pub struct Marked {
        magic: b"GCCONVM1";
        version: 1;
        endian: little;
        schema_hash: computed;
        commit: transaction_marker(explicit, single_barrier);
        integrity: crc32_with_header;
        blocks: [User, Tick];
    }
}

varlit_format! {
    pub struct Unmarked {
        magic: b"GCCONVU1";
        version: 1;
        endian: little;
        schema_hash: computed;
        log_storage: linear;
        integrity: crc32_with_header;
        blocks: [User, Tick];
    }
}

/// What the source holds, in order.
#[derive(Clone, Debug, PartialEq)]
enum Item {
    User(User),
    Tick(u64),
    Delete(u64),
}

fn user(id: u64, len: usize) -> User {
    User {
        id,
        name: (0..len).map(|i| ((i as u64 * 131) ^ id) as u8).collect(),
    }
}

fn write_stream(path: &Path, items: &[Item]) -> varlit::Result<()> {
    let mut writer = VarlitStreamWriter::create(Streamed::spec(), path, StreamOptions::default())?;
    for (at, item) in items.iter().enumerate() {
        match item {
            Item::User(user) => {
                writer.push_info(user)?;
            }
            Item::Tick(step) => {
                writer.push_info(&Tick { step: *step })?;
            }
            Item::Delete(id) => {
                writer.delete_with_prev_key_info::<User>(id, None)?;
            }
        }
        if at % 5_000 == 4_999 {
            writer.sync()?;
        }
    }
    writer.sync()
}

/// Every record of the converted file, in file order.
fn read_back(spec: FormatSpec, path: &Path) -> varlit::Result<Vec<Item>> {
    let reader = spec.open_reader(path)?;
    reader.verify_all()?;
    let mut entries = Vec::new();
    reader.index_entries_into(&mut entries)?;
    let mut items = Vec::new();
    let mut scratch = Vec::new();
    for entry in &entries {
        if entry.block_id() == User::ID {
            let mut out = User::empty();
            reader.decode_block_into(entry, &mut scratch, &mut out)?;
            items.push(Item::User(out));
        } else if entry.block_id() == Tick::ID {
            let mut out = Tick::empty();
            reader.decode_block_into(entry, &mut scratch, &mut out)?;
            items.push(Item::Tick(out.step));
        } else if entry.block_id() == varlit::__private::TOMBSTONE_BLOCK_ID {
            // Which key it deletes is checked through the keyed view below.
            items.push(Item::Delete(u64::MAX));
        }
    }
    Ok(items)
}

fn same_records(expected: &[Item], actual: &[Item]) {
    assert_eq!(actual.len(), expected.len());
    for (at, (expected, actual)) in expected.iter().zip(actual).enumerate() {
        match (expected, actual) {
            (Item::Delete(_), Item::Delete(_)) => {}
            _ => assert!(expected == actual, "record {at} differs"),
        }
    }
}

fn convert_and_compare(
    target_spec: FormatSpec,
    marked: bool,
    items: &[Item],
    deleted: &[u64],
    kept: &[u64],
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (source, target) = (dir.path().join("s.varlit"), dir.path().join("t.varlit"));
    write_stream(&source, items).expect("write stream");

    let mut payload = Vec::new();
    let report = VarlitFile::convert_from_stream(
        Streamed::spec(),
        &source,
        target_spec,
        &target,
        &mut payload,
    )
    .expect("convert");
    let tombstones = items
        .iter()
        .filter(|item| matches!(item, Item::Delete(_)))
        .count() as u64;
    assert_eq!(report.tombstones, tombstones);
    assert_eq!(report.records, items.len() as u64 - tombstones);

    let actual = read_back(target_spec, &target).expect("read back");
    same_records(items, &actual);

    let reader = target_spec.open_reader(&target).expect("open");
    let live = reader.keyed_blocks::<User>().expect("keyed");
    let mut out = User::empty();
    for id in deleted {
        assert!(
            !live.get(id, &mut out).expect("get"),
            "user {id} is deleted"
        );
    }
    for id in kept {
        assert!(live.get(id, &mut out).expect("get"), "user {id} is kept");
        assert_eq!(out.id, *id);
    }

    // The converted file is a complete one: a writer can go on from it.
    let mut writer = target_spec.open_writer(&target).expect("writer");
    writer.push(&Tick { step: u64::MAX }).expect("push");
    if marked {
        writer.commit().expect("commit");
    }
    writer.sync().expect("sync");
    drop(writer);
    let after = read_back(target_spec, &target).expect("read back");
    assert_eq!(after.len(), items.len() + 1);
    assert_eq!(after.last(), Some(&Item::Tick(u64::MAX)));
}

/// More records than one commit of the new file takes, with deletes on both
/// sides of the commit.
fn many_small_items() -> (Vec<Item>, Vec<u64>, Vec<u64>) {
    let mut items = Vec::new();
    for step in 0..20_000u64 {
        if step % 1_000 == 0 {
            items.push(Item::User(user(step / 1_000, 30)));
        }
        items.push(Item::Tick(step));
        if step == 9_000 {
            items.push(Item::Delete(2));
        }
        if step == 18_000 {
            items.push(Item::Delete(11));
            // Put back after its delete.
            items.push(Item::User(user(2, 5)));
        }
    }
    items.push(Item::Delete(19));
    (items, vec![11, 19], vec![0, 2, 10, 18])
}

/// Few records, more bytes than one commit of the new file takes.
fn few_large_items() -> (Vec<Item>, Vec<u64>, Vec<u64>) {
    let mut items = Vec::new();
    for id in 0..7u64 {
        items.push(Item::User(user(id, 1_500_000)));
        items.push(Item::Tick(id));
    }
    items.insert(8, Item::Delete(1));
    items.push(Item::Delete(6));
    (items, vec![1, 6], vec![0, 2, 5])
}

#[test]
fn a_long_stream_converts_into_a_marked_file_across_commits() {
    let (items, deleted, kept) = many_small_items();
    convert_and_compare(Marked::spec(), true, &items, &deleted, &kept);
}

#[test]
fn a_long_stream_converts_into_an_unmarked_file_across_flushes() {
    let (items, deleted, kept) = many_small_items();
    convert_and_compare(Unmarked::spec(), false, &items, &deleted, &kept);
}

#[test]
fn a_large_stream_converts_into_a_marked_file_across_commits() {
    let (items, deleted, kept) = few_large_items();
    convert_and_compare(Marked::spec(), true, &items, &deleted, &kept);
}

#[test]
fn a_large_stream_converts_into_an_unmarked_file_across_flushes() {
    let (items, deleted, kept) = few_large_items();
    convert_and_compare(Unmarked::spec(), false, &items, &deleted, &kept);
}
