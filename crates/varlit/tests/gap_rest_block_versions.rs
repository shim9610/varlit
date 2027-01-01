//! A file whose records carry block version 1, read with a format that
//! declares the same block ids at version 2: every typed read route refuses
//! instead of decoding one schema's payload with another's codec.
#![allow(deprecated)] // exercises the deprecated stream handles

use varlit::{
    Error, StreamOptions, VarlitBlock, VarlitEmpty, VarlitFile, VarlitStreamReader,
    VarlitStreamWriter, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Plain {
    value: u32,
}

/// Version 2 reads the same four bytes as something else.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 2, kind = "fixed")]
struct PlainV2 {
    low: u16,
    high: u16,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable", key = "id")]
struct User {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 2, kind = "variable", key = "id")]
struct UserV2 {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    name: String,
}

// A literal schema hash: both formats open the same file, as two releases
// of an application that pinned the hash by hand would.
varlit_format! {
    struct Old {
        magic: b"VERSGAP1";
        version: 1;
        endian: little;
        schema_hash: 77;
        blocks: [Plain, User];
    }
}

varlit_format! {
    struct New {
        magic: b"VERSGAP1";
        version: 1;
        endian: little;
        schema_hash: 77;
        blocks: [PlainV2, UserV2];
    }
}

fn assert_version_mismatch<T: std::fmt::Debug>(result: varlit::Result<T>, block_id: u32) {
    match result {
        Err(Error::BlockVersionMismatch {
            block_id: id,
            expected: 2,
            actual: 1,
        }) if id == block_id => {}
        other => panic!("expected a version mismatch for block {block_id}, got {other:?}"),
    }
}

fn write_old(path: &std::path::Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(Old::spec(), path)?;
    file.push(&Plain { value: 0x0001_0002 })?;
    file.push(&User {
        id: 7,
        name: "seven".into(),
    })?;
    file.push(&Plain { value: 3 })?;
    file.sync()?;
    Ok(())
}

#[test]
fn a_block_collection_refuses_a_record_of_another_block_version() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blocks.vl");
    write_old(&path)?;

    let file = VarlitFile::open_readonly(New::spec(), &path)?;
    let mut index = Vec::new();
    file.index_entries_into(&mut index)?;
    let blocks = file.with_directory(&index)?.blocks::<PlainV2>()?;
    // The collection lists the records; decoding one is what is refused.
    assert_eq!(blocks.len(), 2);
    let mut out = PlainV2::empty();
    let mut payload = Vec::new();
    for index in 0..blocks.len() {
        assert_version_mismatch(blocks.get(index, &mut out), 1);
        assert_version_mismatch(blocks.get_into(index, &mut payload, &mut out), 1);
    }
    assert_eq!(out, PlainV2::empty(), "nothing was decoded");
    assert_version_mismatch(blocks.cursor().next_into(&mut out), 1);
    assert!(!blocks.get(blocks.len(), &mut out)?);

    // The format that wrote the file still reads it.
    let file = VarlitFile::open_readonly(Old::spec(), &path)?;
    let mut index = Vec::new();
    file.index_entries_into(&mut index)?;
    let blocks = file.with_directory(&index)?.blocks::<Plain>()?;
    let mut out = Plain::empty();
    assert!(blocks.get(0, &mut out)?);
    assert_eq!(out, Plain { value: 0x0001_0002 });
    Ok(())
}

#[test]
fn a_keyed_collection_refuses_a_record_of_another_block_version() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keyed.vl");
    write_old(&path)?;

    let file = VarlitFile::open_readonly(New::spec(), &path)?;
    // The keyed collection reads every record's key while it is built, so
    // the refusal comes before any lookup can decode a payload.
    assert_version_mismatch(file.keyed_blocks::<UserV2>().map(|users| users.len()), 2);
    let mut entries = Vec::new();
    let mut by_key = std::collections::HashMap::new();
    assert_version_mismatch(
        file.keyed_blocks_into::<UserV2>(&mut entries, &mut by_key),
        2,
    );

    let file = VarlitFile::open_readonly(Old::spec(), &path)?;
    let users = file.keyed_blocks::<User>()?;
    let mut out = User::empty();
    assert!(users.get(&7, &mut out)?);
    assert_eq!(out.name, "seven");
    Ok(())
}

#[test]
fn a_stream_cursor_refuses_a_record_of_another_block_version_and_stays_ended() -> varlit::Result<()>
{
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream.vl");
    let mut writer = VarlitStreamWriter::create(Old::spec(), &path, StreamOptions::default())?;
    writer.push_info(&Plain { value: 0x0001_0002 })?;
    writer.push_info(&Plain { value: 3 })?;
    writer.sync()?;
    drop(writer);

    let reader = VarlitStreamReader::open(New::spec(), &path, StreamOptions::default())?;
    let mut cursor = reader.blocks::<PlainV2>()?;
    let mut out = PlainV2::empty();
    assert_version_mismatch(cursor.next_into(&mut out), 1);
    assert_eq!(out, PlainV2::empty(), "nothing was decoded");
    // The walk does not resume past the refused record.
    assert!(!matches!(cursor.next_into(&mut out), Ok(true)));
    assert_eq!(out, PlainV2::empty());

    let reader = VarlitStreamReader::open(Old::spec(), &path, StreamOptions::default())?;
    let mut cursor = reader.blocks::<Plain>()?;
    let mut out = Plain::empty();
    assert!(cursor.next_into(&mut out)?);
    assert_eq!(out, Plain { value: 0x0001_0002 });
    Ok(())
}
