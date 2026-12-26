//! A record of another block, or of another version of the block, is never
//! decoded as the type the caller asked for.
//!
//! A reader's block types can be older or newer than the ones a file was
//! written with. The record header carries the block's id and version, and
//! every typed read has to compare both before it decodes: the bytes of one
//! version read as another are values nobody wrote. The cases here read a
//! file through a format that declares a different version of one block, on
//! every typed read route, and pass offsets of the wrong block to the reads
//! that take an offset.

#[path = "support/pages.rs"]
mod pages;

use std::collections::HashMap;
use std::path::Path;

use varlit::{Error, FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable", key = "id")]
struct UserV1 {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 2, kind = "variable", key = "id")]
struct UserV2 {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    region: u16,
    #[varlit(field_id = 3)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "fixed")]
struct Counter {
    value: u64,
}

// The same file format declared twice, differing only in the version of the
// user block. Neither pins a schema hash, so each opens the other's files.
varlit_format! {
    pub struct Old {
        magic: b"GVERREAD";
        version: 1;
        endian: little;
        integrity: crc32;
        blocks: [UserV1, Counter];
    }
}

varlit_format! {
    pub struct New {
        magic: b"GVERREAD";
        version: 1;
        endian: little;
        integrity: crc32;
        blocks: [UserV2, Counter];
    }
}

fn old_user(id: u64) -> UserV1 {
    UserV1 {
        id,
        name: format!("old {id}"),
    }
}

fn new_user(id: u64) -> UserV2 {
    UserV2 {
        id,
        region: 82,
        name: format!("new {id}"),
    }
}

fn mismatch(error: &Error, expected: u16, actual: u16) -> bool {
    matches!(
        error,
        Error::BlockVersionMismatch { block_id: 2, expected: e, actual: a }
            if *e == expected && *a == actual
    )
}

type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;

fn opens() -> [(&'static str, Open); 4] {
    [
        ("open_readonly", |spec, path| {
            VarlitFile::open_readonly(spec, path)
        }),
        ("open_readonly_scan", |spec, path| {
            VarlitFile::open_readonly_scan(spec, path)
        }),
        ("open_readonly_lazy_or_scan", |spec, path| {
            VarlitFile::open_readonly_lazy_or_scan(spec, path)
        }),
        ("open", |spec, path| VarlitFile::open(spec, path)),
    ]
}

/// The record offsets of every user record and every counter, in file order.
fn offsets(spec: FormatSpec, path: &Path) -> varlit::Result<(Vec<u64>, Vec<u64>)> {
    let file = VarlitFile::open_readonly(spec, path)?;
    let entries = crate::pages::all_entries!(file);
    let of = |id: u32| {
        entries
            .iter()
            .filter(|entry| entry.block_id() == id)
            .map(|entry| entry.record_offset())
            .collect()
    };
    Ok((of(2), of(Counter::ID)))
}

/// Every typed read of the user block through `file`, as `Old` declares it.
/// Each result is what the read returned, with its values where it has any.
fn old_user_reads(
    file: &VarlitFile,
    user_offset: u64,
) -> Vec<(&'static str, varlit::Result<Vec<UserV1>>)> {
    let mut reads: Vec<(&'static str, varlit::Result<Vec<UserV1>>)> = Vec::new();
    reads.push((
        "blocks",
        crate::pages::all_blocks!(file, UserV1).map(|blocks| blocks.0),
    ));
    reads.push(("decode_blocks_into", {
        let mut out = Vec::new();
        file.decode_blocks_into::<UserV1>(&mut out).map(|()| out)
    }));
    reads.push(("read_block_at", {
        let mut out = UserV1::empty();
        file.read_block_at::<UserV1>(user_offset, &mut Vec::new(), &mut out)
            .map(|()| vec![out])
    }));
    reads.push((
        "keyed_blocks",
        file.keyed_blocks::<UserV1>().map(|_| Vec::new()),
    ));
    reads.push(("keyed_blocks_into", {
        let mut entries = Vec::new();
        let mut by_key = HashMap::new();
        file.keyed_blocks_into::<UserV1>(&mut entries, &mut by_key)
            .map(|()| Vec::new())
    }));
    reads
}

fn counters(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    Ok(crate::pages::all_blocks!(file, Counter)?
        .iter()
        .map(|counter| counter.value)
        .collect())
}

#[test]
fn a_newer_version_of_a_block_is_refused_on_every_typed_read() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("newer.varlit");
    {
        let mut file = New::spec().create(&path)?;
        file.push(&Counter { value: 1 })?;
        file.push(&new_user(7))?;
        file.push(&Counter { value: 2 })?;
        file.flush()?;
    }
    let (users, _) = offsets(New::spec(), &path)?;
    let bytes = std::fs::read(&path)?;

    for (name, open) in opens() {
        let file = open(Old::spec(), &path)?;
        for (read, result) in old_user_reads(&file, users[0]) {
            match result {
                Err(error) if mismatch(&error, 1, 2) => {}
                other => panic!("{name}: {read}: {other:?}"),
            }
        }
        // The block both declarations agree on is unaffected.
        assert_eq!(counters(&file)?, [1, 2], "{name}");
        drop(file);
        assert!(std::fs::read(&path)? == bytes, "{name} changed the file");
    }

    // The declaration the file was written with reads all of it.
    let file = VarlitFile::open_readonly(New::spec(), &path)?;
    assert_eq!(
        crate::pages::all_blocks!(file, UserV2)?.0,
        vec![new_user(7)]
    );
    Ok(())
}

#[test]
fn an_older_version_of_a_block_is_refused_on_every_typed_read() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("older.varlit");
    {
        let mut file = Old::spec().create(&path)?;
        file.push(&old_user(7))?;
        file.flush()?;
    }
    let (users, _) = offsets(Old::spec(), &path)?;
    for (name, open) in opens() {
        let file = open(New::spec(), &path)?;
        let page = crate::pages::all_blocks!(file, UserV2);
        assert!(
            matches!(&page, Err(error) if mismatch(error, 2, 1)),
            "{name}: blocks: {page:?}"
        );
        let mut out = UserV2::empty();
        let read = file.read_block_at::<UserV2>(users[0], &mut Vec::new(), &mut out);
        assert!(
            matches!(&read, Err(error) if mismatch(error, 2, 1)),
            "{name}: read_block_at: {read:?}"
        );
        let keyed = file.keyed_blocks::<UserV2>().map(drop);
        assert!(
            matches!(&keyed, Err(error) if mismatch(error, 2, 1)),
            "{name}: keyed_blocks: {keyed:?}"
        );
    }
    Ok(())
}

#[test]
fn a_file_holding_two_versions_reads_up_to_the_first_record_of_the_other() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("mixed.varlit");
    {
        let mut file = Old::spec().create(&path)?;
        file.push(&old_user(1))?;
        file.push(&old_user(2))?;
        file.flush()?;
    }
    {
        // A newer writer continues the same file.
        let mut file = VarlitFile::open(New::spec(), &path)?;
        file.push(&new_user(3))?;
        file.flush()?;
    }
    let (users, _) = offsets(Old::spec(), &path)?;
    assert_eq!(users.len(), 3);

    for (name, open) in opens() {
        let file = open(Old::spec(), &path)?;

        // The fill keeps what it decoded before the record it refused.
        let mut out = vec![UserV1::empty(); 5];
        let result = file.decode_blocks_into::<UserV1>(&mut out);
        assert!(
            matches!(&result, Err(error) if mismatch(error, 1, 2)),
            "{name}: decode_blocks_into: {result:?}"
        );
        assert_eq!(out, vec![old_user(1), old_user(2)], "{name}");

        // A page that ends before the newer record is served; the next is not.
        let mut page = vec![UserV1::empty(); 2];
        let mut payload = Vec::new();
        let first = file.blocks::<UserV1>(&mut payload, &mut page)?;
        assert_eq!(first.filled, 2, "{name}");
        assert_eq!(page, vec![old_user(1), old_user(2)], "{name}");
        let next = first.next.expect("a third record follows");
        let second = file.blocks_from::<UserV1>(next, &mut payload, &mut page);
        assert!(
            matches!(&second, Err(error) if mismatch(error, 1, 2)),
            "{name}: blocks_from: {:?}",
            second.map(|page| page.filled)
        );

        // By offset, each record answers for its own version.
        let mut one = UserV1::empty();
        file.read_block_at::<UserV1>(users[1], &mut Vec::new(), &mut one)?;
        assert_eq!(one, old_user(2), "{name}");
        let third = file.read_block_at::<UserV1>(users[2], &mut Vec::new(), &mut one);
        assert!(
            matches!(&third, Err(error) if mismatch(error, 1, 2)),
            "{name}: read_block_at: {third:?}"
        );

        let keyed = file.keyed_blocks::<UserV1>().map(drop);
        assert!(
            matches!(&keyed, Err(error) if mismatch(error, 1, 2)),
            "{name}: keyed_blocks: {keyed:?}"
        );
    }
    Ok(())
}

#[test]
fn an_offset_of_another_block_is_refused_by_the_reads_that_take_one() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("foreign.varlit");
    {
        let mut file = Old::spec().create(&path)?;
        file.push(&Counter { value: 1 })?;
        file.push(&old_user(7))?;
        file.flush()?;
    }
    let (users, counters) = offsets(Old::spec(), &path)?;
    for (name, open) in opens() {
        let file = open(Old::spec(), &path)?;

        let mut user = UserV1::empty();
        let read = file.read_block_at::<UserV1>(counters[0], &mut Vec::new(), &mut user);
        assert!(
            matches!(read, Err(Error::UnregisteredBlock(3))),
            "{name}: a counter read as a user: {read:?}"
        );
        let mut counter = Counter::empty();
        let read = file.read_block_at::<Counter>(users[0], &mut Vec::new(), &mut counter);
        assert!(
            matches!(read, Err(Error::UnregisteredBlock(2))),
            "{name}: a user read as a counter: {read:?}"
        );

        // An entry the caller already holds is checked the same way.
        let mut buffer = Vec::new();
        let mut map = file.record_map(&mut buffer)?;
        map.fill()?;
        let counter_entry = map
            .entries()
            .iter()
            .find(|entry| entry.block_id() == Counter::ID)
            .expect("a counter")
            .clone();
        drop(map);
        let decoded = file.decode_block_into(&counter_entry, &mut Vec::new(), &mut user);
        assert!(
            decoded.is_err(),
            "{name}: a counter entry decoded as a user"
        );
        file.decode_block_into(&counter_entry, &mut Vec::new(), &mut counter)?;
        assert_eq!(counter, Counter { value: 1 }, "{name}");

        // The right offsets read.
        file.read_block_at::<UserV1>(users[0], &mut Vec::new(), &mut user)?;
        assert_eq!(user, old_user(7), "{name}");

        // An offset that is not the start of a record is an error, not a
        // value: here, one byte into the user record.
        assert!(
            file.read_block_at::<UserV1>(users[0] + 1, &mut Vec::new(), &mut user)
                .is_err(),
            "{name}"
        );
        assert!(
            file.read_block_at::<UserV1>(u64::MAX - 8, &mut Vec::new(), &mut user)
                .is_err(),
            "{name}"
        );
    }
    Ok(())
}
