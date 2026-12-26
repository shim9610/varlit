//! `transaction_marker(_, linked)`: what a writer open keeps and what it cuts
//! when the bytes past the published end are not a clean run of commits.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use varlit::{Error, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    tag: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

varlit_format! {
    struct Linked {
        magic: b"LINKGAP1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        recovery: truncate_tail;
        index: [scan_on_open];
        commit: transaction_marker(explicit, linked);
        blocks: [Sample];
    }
}

const HEADER: usize = 1024;
const MARKER_LEN: u64 = 32;

fn sample(tag: u64) -> Sample {
    Sample {
        tag,
        body: vec![tag as u8; 3000],
    }
}

fn tags(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out: Vec<Sample> = Vec::new();
    file.decode_blocks_into(&mut out)?;
    Ok(out.iter().map(|sample| sample.tag).collect())
}

fn reader_tags(path: &Path) -> varlit::Result<Vec<u64>> {
    tags(&VarlitFile::open_readonly(Linked::spec(), path)?)
}

fn len(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

fn read_at(path: &Path, offset: u64, bytes: &mut [u8]) {
    let mut file = std::fs::File::open(path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.read_exact(bytes).unwrap();
}

fn write_at(path: &Path, offset: u64, bytes: &[u8]) {
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(bytes).unwrap();
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

/// Flips bytes inside a record's payload, as a lost page would.
fn tear(path: &Path, payload_offset: u64) {
    let mut bytes = [0u8; 64];
    read_at(path, payload_offset + 100, &mut bytes);
    for byte in &mut bytes {
        *byte = !*byte;
    }
    write_at(path, payload_offset + 100, &bytes);
}

/// The payload of the marker that ends at `end`: the marker of the commit
/// that had just returned when the file was `end` bytes long.
fn marker_at(path: &Path, end: u64) -> [u8; 32] {
    let mut payload = [0u8; 32];
    read_at(path, end - MARKER_LEN, &mut payload);
    assert_eq!(&payload[0..4], b"VCM3", "the commit ends in its marker");
    payload
}

/// Rewrites a marker with `edit` applied and its own check word recomputed,
/// so the payload still decodes and only the edited field is wrong.
fn rewrite_marker(path: &Path, end: u64, edit: impl FnOnce(&mut [u8; 32])) {
    let mut payload = marker_at(path, end);
    edit(&mut payload);
    let check = crc32(&payload[..28]);
    payload[28..32].copy_from_slice(&check.to_le_bytes());
    write_at(path, end - MARKER_LEN, &payload);
}

/// Opens a writer, returns what it holds, and requires a second open and a
/// reader to agree and the file not to change again.
fn open_twice(path: &Path) -> varlit::Result<Vec<u64>> {
    let first = tags(&VarlitFile::open(Linked::spec(), path)?)?;
    let bytes = std::fs::read(path).unwrap();
    let second = tags(&VarlitFile::open(Linked::spec(), path)?)?;
    assert_eq!(first, second, "a second open keeps the same prefix");
    assert_eq!(std::fs::read(path).unwrap(), bytes, "and writes nothing");
    assert_eq!(reader_tags(path)?, first);
    Ok(first)
}

#[test]
fn a_torn_flush_only_commit_ends_the_kept_prefix_even_with_a_later_commit() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flush-only.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let durable_end = len(&path);
    // Two commits without a barrier: neither was acknowledged as durable, so
    // a page lost from the first is a torn tail, not damage.
    let torn = file.push_info(&sample(1))?.payload_offset;
    file.commit()?;
    file.push(&sample(2))?;
    file.commit()?;
    drop(file);
    tear(&path, torn);

    assert_eq!(open_twice(&path)?, [0]);
    assert_eq!(len(&path), durable_end);
    Ok(())
}

#[test]
fn a_whole_flush_only_commit_before_a_torn_one_is_kept() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keep-one.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    file.push(&sample(1))?;
    file.commit()?;
    let kept_end = len(&path);
    let torn = file.push_info(&sample(2))?.payload_offset;
    file.commit()?;
    drop(file);
    tear(&path, torn);

    assert_eq!(open_twice(&path)?, [0, 1]);
    assert_eq!(len(&path), kept_end);
    Ok(())
}

#[test]
fn bytes_that_do_not_frame_after_the_last_commit_are_cut() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("garbage.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    file.push(&sample(1))?;
    file.commit()?;
    drop(file);
    let committed = std::fs::read(&path).unwrap();
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&[0xA5; 300]).unwrap();
    drop(file);

    assert_eq!(open_twice(&path)?, [0, 1]);
    // The open publishes the commit it kept, so only the header may differ.
    let after = std::fs::read(&path).unwrap();
    assert_eq!(after.len(), committed.len());
    assert!(after[HEADER..] == committed[HEADER..]);
    Ok(())
}

#[test]
fn a_marker_that_names_another_start_does_not_commit_its_link() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("start.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let durable_end = len(&path);
    file.push(&sample(1))?;
    file.commit()?;
    let end = len(&path);
    drop(file);
    // The link's bytes and CRC are intact; only the start the marker names
    // is off by one.
    rewrite_marker(&path, end, |payload| payload[8] ^= 1);

    assert_eq!(open_twice(&path)?, [0]);
    assert_eq!(len(&path), durable_end);
    Ok(())
}

#[test]
fn a_marker_that_names_another_length_does_not_commit_its_link() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("len.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let durable_end = len(&path);
    file.push(&sample(1))?;
    file.commit()?;
    let end = len(&path);
    drop(file);
    rewrite_marker(&path, end, |payload| payload[16] ^= 1);

    assert_eq!(open_twice(&path)?, [0]);
    assert_eq!(len(&path), durable_end);
    Ok(())
}

#[test]
fn a_marker_without_a_link_crc_does_not_commit_its_link() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unchecked.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let durable_end = len(&path);
    file.push(&sample(1))?;
    file.commit()?;
    let end = len(&path);
    drop(file);
    // Clear the "carries a CRC" flag: a writer open adopts no link it
    // cannot check.
    rewrite_marker(&path, end, |payload| {
        assert_eq!(payload[4] & 0x2, 0x2, "a small link is checked");
        payload[4] &= !0x2;
    });

    assert_eq!(open_twice(&path)?, [0]);
    assert_eq!(len(&path), durable_end);
    Ok(())
}

#[test]
fn a_durable_marker_with_a_wrong_start_before_a_later_commit_is_damage() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("durable-start.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let mut header = vec![0u8; HEADER];
    read_at(&path, 0, &mut header);
    file.push(&sample(1))?;
    file.commit_durable()?;
    let end = len(&path);
    file.push(&sample(2))?;
    file.commit()?;
    drop(file);
    // The published end trails the second durable commit, whose marker now
    // names the wrong start; a later commit proves its barrier completed.
    write_at(&path, 0, &header);
    rewrite_marker(&path, end, |payload| payload[8] ^= 1);
    let before = std::fs::read(&path).unwrap();

    let error = VarlitFile::open(Linked::spec(), &path).unwrap_err();
    assert!(matches!(error, Error::ChecksumMismatch { .. }), "{error:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    Ok(())
}

#[test]
fn a_failed_durable_link_followed_only_by_an_unreadable_marker_is_a_torn_tail() -> varlit::Result<()>
{
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("torn-pair.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    let durable_end = len(&path);
    let mut header = vec![0u8; HEADER];
    read_at(&path, 0, &mut header);
    let torn = file.push_info(&sample(1))?.payload_offset;
    file.commit_durable()?;
    file.push(&sample(2))?;
    file.commit()?;
    let end = len(&path);
    drop(file);
    write_at(&path, 0, &header);
    tear(&path, torn);
    // The later commit record frames but its payload is no marker, so it
    // proves nothing about the durable commit's barrier.
    let mut payload = marker_at(&path, end);
    payload[30] ^= 0xFF;
    write_at(&path, end - MARKER_LEN, &payload);

    assert_eq!(open_twice(&path)?, [0]);
    assert_eq!(len(&path), durable_end);
    Ok(())
}
