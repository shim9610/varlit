//! A read-only handle polling a file that shrank or was created again under
//! it: neither is adopted, and what the handle holds stays what it was.

use varlit::{
    Error, FormatSpec, KeyedStorage, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 10, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    pub struct Log {
        magic: b"GCFOLLW1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        blocks: [Reading];
    }
}

/// The values the handle's own view holds, in order.
fn held(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut entries = Vec::new();
    file.index_entries_into(&mut entries)?;
    let mut values = Vec::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.block_id() == Reading::ID)
    {
        let mut reading = Reading::empty();
        file.decode_block_into(entry, &mut Vec::new(), &mut reading)?;
        values.push(reading.value);
    }
    Ok(values)
}

varlit_format! {
    pub struct Unmarked {
        magic: b"GCFOLLW3";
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

/// Writes ten records in two halves, opens a reader on all of them, cuts the
/// file back to the first half in the same file object, and checks that the
/// reader neither reports itself current nor adopts anything; then puts the
/// bytes back and checks the reader carries on.
fn shrink_under_a_follower(spec: FormatSpec, marked: bool) -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let publish = |writer: &mut varlit::VarlitWriter| -> varlit::Result<()> {
        if marked {
            writer.commit()?;
        } else {
            writer.flush()?;
        }
        Ok(())
    };
    let mut writer = varlit::VarlitWriter::create(spec, &path)?;
    for value in 0..5 {
        writer.push(&Reading { value })?;
    }
    publish(&mut writer)?;
    let first_half = std::fs::metadata(&path)?.len();
    for value in 5..10 {
        writer.push(&Reading { value })?;
    }
    publish(&mut writer)?;
    writer.sync()?;
    drop(writer);
    let whole = std::fs::read(&path)?;
    assert!(first_half < whole.len() as u64);

    let mut reader = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(held(&reader)?, (0..10).collect::<Vec<_>>());
    assert_eq!(reader.follow()?, 0);
    let end = reader.snapshot_status()?.committed_len;

    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(first_half)?;

    let status = reader.snapshot_status();
    assert!(
        status.is_err(),
        "a file shorter than the handle's end is not a clean status: {status:?}"
    );
    let followed = reader.follow();
    assert!(
        followed.is_err(),
        "a file shorter than the handle's end is not followed: {followed:?}"
    );
    assert!(
        !matches!(followed, Err(Error::FileRecreated)),
        "the file was cut, not created again"
    );

    // Put the bytes back: the handle carries on from where it was, and
    // adopts what is appended after.
    std::fs::write(&path, &whole)?;
    assert_eq!(reader.follow()?, 0);
    assert_eq!(reader.snapshot_status()?.committed_len, end);
    assert_eq!(held(&reader)?, (0..10).collect::<Vec<_>>());

    let mut writer = varlit::VarlitWriter::open(spec, &path)?;
    writer.push(&Reading { value: 10 })?;
    publish(&mut writer)?;
    writer.sync()?;
    drop(writer);
    let status = reader.snapshot_status()?;
    assert_eq!(status.records_behind, 1);
    assert!(status.bytes_behind > 0);
    assert!(reader.follow()? >= status.bytes_behind);
    assert_eq!(held(&reader)?, (0..11).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn an_unmarked_file_that_shrank_under_a_follower_is_refused_and_not_adopted() -> varlit::Result<()>
{
    shrink_under_a_follower(Unmarked::spec(), false)
}

/// A reader bound by a published end reads only that end on an idle poll, so
/// a file cut below it from outside is not reported by a status query or a
/// follow. Nothing wrong is returned: reads of the records that are gone
/// fail, and a new open reads the file as it is. `docs/durability-model.md`
/// states this limit.
#[test]
fn a_marked_file_cut_under_a_follower_fails_its_reads_and_its_status_does_not_say_so()
-> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let mut writer = varlit::VarlitWriter::create(Log::spec(), &path)?;
    for value in 0..5 {
        writer.push(&Reading { value })?;
    }
    writer.commit()?;
    let first_half = std::fs::metadata(&path)?.len();
    for value in 5..10 {
        writer.push(&Reading { value })?;
    }
    writer.commit()?;
    writer.sync()?;
    drop(writer);

    let mut reader = VarlitFile::open_readonly(Log::spec(), &path)?;
    assert_eq!(held(&reader)?, (0..10).collect::<Vec<_>>());
    let end = reader.snapshot_status()?.committed_len;

    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(first_half)?;

    let status = reader.snapshot_status()?;
    assert_eq!(
        (
            status.committed_len,
            status.records_behind,
            status.bytes_behind
        ),
        (end, 0, 0)
    );
    assert_eq!(reader.follow()?, 0);
    assert!(
        matches!(held(&reader), Err(Error::UnexpectedEof)),
        "a read past the cut must fail"
    );
    let fresh = VarlitFile::open_readonly(Log::spec(), &path)?;
    assert_eq!(held(&fresh)?, (0..5).collect::<Vec<_>>());
    Ok(())
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "id")]
struct Account {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    bytes: Vec<u8>,
}

varlit_format! {
    pub struct Store {
        magic: b"GCFOLLW2";
        version: 1;
        endian: little;
        integrity: crc32;
        blocks: [Account];
    }
}

fn store() -> FormatSpec {
    Store::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_ring_bytes(1 << 20)
}

fn account(id: u64, fill: u8) -> Account {
    Account {
        id,
        bytes: vec![fill; 48],
    }
}

fn get(file: &VarlitFile, id: u64) -> varlit::Result<Option<Account>> {
    let mut out = Account::empty();
    Ok(file.get_keyed::<Account>(&id, &mut out)?.then_some(out))
}

#[test]
fn a_status_query_on_a_file_created_again_in_place_says_so() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("store.varlit");
    {
        let mut file = VarlitFile::create(store(), &path)?;
        for id in 0..50 {
            file.put_keyed(&account(id, 1))?;
        }
        file.sync()?;
    }
    let mut reader = VarlitFile::open_readonly(store(), &path)?;
    assert_eq!(get(&reader, 7)?, Some(account(7, 1)));
    let status = reader.snapshot_status()?;
    assert_eq!((status.records_behind, status.bytes_behind), (0, 0));

    // The same writer going on is the same file: a status, not a refusal.
    {
        let mut file = VarlitFile::open(store(), &path)?;
        file.put_keyed(&account(7, 2))?;
        file.sync()?;
    }
    reader.snapshot_status()?;

    let mut file = VarlitFile::create(store(), &path)?;
    for id in 0..50 {
        file.put_keyed(&account(id, 9))?;
    }
    file.sync()?;
    drop(file);

    assert!(matches!(
        reader.snapshot_status(),
        Err(Error::FileRecreated)
    ));
    // Asking again gives the same answer, and so does the follow.
    assert!(matches!(
        reader.snapshot_status(),
        Err(Error::FileRecreated)
    ));
    assert!(matches!(reader.follow(), Err(Error::FileRecreated)));

    let mut reopened = reader.reopen_readonly()?;
    assert_eq!(get(&reopened, 7)?, Some(account(7, 9)));
    let status = reopened.snapshot_status()?;
    assert_eq!((status.records_behind, status.bytes_behind), (0, 0));
    Ok(())
}
