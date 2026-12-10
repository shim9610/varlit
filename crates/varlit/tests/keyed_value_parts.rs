//! A keyed value read in parts through the caller's buffer
//! (`read_keyed_value_parts`): a value of any length through a buffer of
//! any size, from any offset, on readers and writers, with a damaged
//! overflow chain refused.
// The test formats declare `integrity: crc32`.
#![cfg(feature = "integrity")]

use varlit::{
    Error, FormatSpec, KeyedValuePart, ReadLimits, ReadValidation, VarlitEmpty, VarlitFile,
    varlit_format,
};

varlit_format! {
    pub format Blobs {
        magic: b"KVPARTS1"; version: 1; endian: little; integrity: crc32;
        keyed_storage: in_place;
        ring_bytes: 1_048_576;
        blocks {
            variable Blob(id = 1, key = [id]) { id: u64, tag: u32, bytes: Vec<u8>, }
            fixed Mark(id = 2, key = [id]) { id: u64, }
            variable Unused(id = 3, key = [id]) { id: u64, bytes: Vec<u8>, }
        }
    }
}

/// Bytes an overflow page holds: a 4 KiB page less its 36-byte header.
const PAGE_DATA: usize = 4096 - 36;

fn blob(id: u64, len: usize) -> Blob {
    Blob {
        id,
        tag: id as u32 ^ 0xa5a5_0000,
        bytes: (0..len)
            .map(|index| {
                (index as u64)
                    .wrapping_mul(id | 1)
                    .wrapping_add(index as u64 >> 8) as u8
            })
            .collect(),
    }
}

/// What a part visit is.
type Visit<'a> = dyn FnMut(KeyedValuePart<'_>) -> varlit::Result<bool> + 'a;

/// A handle's part read of a `Blob`'s value.
trait Parts {
    fn parts(
        &self,
        id: u64,
        offset: u64,
        buf: &mut [u8],
        visit: &mut Visit<'_>,
    ) -> varlit::Result<Option<u64>>;
}

impl Parts for BlobsReader {
    fn parts(
        &self,
        id: u64,
        offset: u64,
        buf: &mut [u8],
        visit: &mut Visit<'_>,
    ) -> varlit::Result<Option<u64>> {
        self.read_blob_value_parts(&id, offset, buf, visit)
    }
}

impl Parts for BlobsWriter {
    fn parts(
        &self,
        id: u64,
        offset: u64,
        buf: &mut [u8],
        visit: &mut Visit<'_>,
    ) -> varlit::Result<Option<u64>> {
        self.read_blob_value_parts(&id, offset, buf, visit)
    }
}

/// The untyped call.
impl Parts for VarlitFile {
    fn parts(
        &self,
        id: u64,
        offset: u64,
        buf: &mut [u8],
        visit: &mut Visit<'_>,
    ) -> varlit::Result<Option<u64>> {
        self.read_keyed_value_parts::<Blob>(&id, offset, buf, visit)
    }
}

type Read<'a> = &'a dyn Parts;

/// The parts `read` gives from `offset` through a buffer of `buf` bytes,
/// joined, at most `parts` of them, and the length the call returned. Each
/// part is checked to start where the one before ended, to fill the buffer
/// unless it is the last, and to name the value's length.
fn joined(
    read: Read<'_>,
    id: u64,
    offset: u64,
    buf: usize,
    parts: usize,
) -> varlit::Result<(Option<u64>, Vec<u8>)> {
    let mut buf = vec![0u8; buf];
    let size = buf.len();
    let mut out = Vec::new();
    let mut taken = 0usize;
    let mut lens = Vec::new();
    let len = read.parts(id, offset, &mut buf, &mut |part| {
        assert_eq!(part.offset, offset + out.len() as u64, "parts follow on");
        assert!(!part.bytes.is_empty() && part.bytes.len() <= size);
        let end = part.offset + part.bytes.len() as u64;
        assert!(end <= part.value_len);
        assert!(
            part.bytes.len() == size || end == part.value_len,
            "only the last part is short"
        );
        lens.push(part.value_len);
        out.extend_from_slice(part.bytes);
        taken += 1;
        Ok(taken < parts)
    })?;
    assert!(
        lens.iter().all(|seen| Some(*seen) == len),
        "every part names the length the call returns"
    );
    Ok((len, out))
}

/// The whole value, read as one part.
fn whole(read: Read<'_>, id: u64) -> varlit::Result<Option<Vec<u8>>> {
    let mut len = 0u64;
    if read
        .parts(id, 0, &mut [], &mut |_| {
            panic!("an empty buffer reads no part")
        })?
        .map(|value| len = value)
        .is_none()
    {
        return Ok(None);
    }
    let (again, bytes) = joined(read, id, 0, len as usize + 1, usize::MAX)?;
    assert_eq!(again, Some(len));
    assert_eq!(bytes.len() as u64, len);
    Ok(Some(bytes))
}

/// Bytes of a `Blob`'s value beside the bytes of its vector.
const ENVELOPE: usize = 16 + 4 + 16 + 8;

/// What keyed storage keeps for `blob`: its fields but the key, each as a
/// variable block stores a field (field id and type as `u32`, length as
/// `u64`, then the field), little endian as the format declares; a vector
/// is its `u64` length and its bytes.
fn encoded(blob: &Blob) -> Vec<u8> {
    let mut bytes = Vec::new();
    for word in [2u32, 6] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.extend_from_slice(&4u64.to_le_bytes());
    bytes.extend_from_slice(&blob.tag.to_le_bytes());
    for word in [3u32, 14] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.extend_from_slice(&(blob.bytes.len() as u64 + 8).to_le_bytes());
    bytes.extend_from_slice(&(blob.bytes.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&blob.bytes);
    assert_eq!(bytes.len(), ENVELOPE + blob.bytes.len());
    bytes
}

/// Value sizes from one that fits its leaf to several hundred overflow
/// pages, with ends on and beside page boundaries.
const SIZES: [usize; 9] = [
    0,
    1,
    200,
    1100,
    5000,
    3 * PAGE_DATA,
    10 * PAGE_DATA + 245,
    300_000,
    1_000_003,
];

fn fill(writer: &mut BlobsWriter) -> varlit::Result<()> {
    for (id, len) in SIZES.iter().enumerate() {
        writer.put_blob(&blob(id as u64, *len))?;
    }
    writer.put_mark(&Mark { id: 5 })
}

/// Every check of a handle that holds what [`fill`] stored.
fn check_handle(read: Read<'_>) -> varlit::Result<()> {
    for (id, len) in SIZES.iter().enumerate() {
        let id = id as u64;
        let expected = encoded(&blob(id, *len));
        assert_eq!(whole(read, id)?.as_deref(), Some(&expected[..]), "id {id}");
        let total = expected.len() as u64;
        // Through buffers smaller than, equal to and larger than a page
        // and the value. A byte at a time only for values of a few pages.
        for buf in [1, 7, 255, 4059, PAGE_DATA, 4061, 4096, 65_536, 2_000_000] {
            if buf == 1 && *len > 20_000 {
                continue;
            }
            let (seen, bytes) = joined(read, id, 0, buf, usize::MAX)?;
            assert_eq!(seen, Some(total));
            assert!(bytes == expected, "id {id} through {buf} bytes");
        }
        // From offsets around the bytes the leaf keeps, page boundaries
        // and the end: the first part alone, and the rest.
        let mut offsets = vec![0, 1, 43, 44, 45, 255, 256, 257, 1023, 1024, 1025];
        for page in [1, 2, 3, 10, 73, 246] {
            for around in [-37i64, -9, -1, 0, 1, 8, 36] {
                offsets.push((page * PAGE_DATA) as i64 + around);
                // Chain pages start where the leaf's bytes end.
                offsets.push((page * PAGE_DATA + 256) as i64 + around);
                offsets.push((page * PAGE_DATA + 1024) as i64 + around);
            }
        }
        for back in 0..3 {
            offsets.push(total as i64 - back);
        }
        for offset in offsets {
            let offset = offset as u64;
            if offset > total {
                continue;
            }
            let from = offset as usize;
            for buf in [1, 100, PAGE_DATA, 5000] {
                let (seen, bytes) = joined(read, id, offset, buf, 1)?;
                assert_eq!(seen, Some(total));
                let end = expected.len().min(from + buf);
                assert!(
                    bytes == expected[from..end],
                    "id {id} offset {offset} buf {buf}"
                );
            }
            let (_, rest) = joined(read, id, offset, 9000, usize::MAX)?;
            assert!(rest == expected[from..], "id {id} from {offset}");
        }
        // At and past the end: the length, and no part.
        for offset in [total, total + 1, u64::MAX] {
            let mut buf = [0u8; 64];
            let seen = read.parts(id, offset, &mut buf, &mut |_| {
                panic!("no part past the end")
            })?;
            assert_eq!(seen, Some(total));
        }
    }
    // A key with no record, in a tree with records.
    let mut buf = [0u8; 64];
    assert_eq!(
        read.parts(999, 0, &mut buf, &mut |_| panic!("no record, no part"))?,
        None
    );
    Ok(())
}

/// A value read in parts is the value read whole, whatever the buffer and
/// the offset, on the writer that staged it, the writer after it published,
/// a reader, and a writer that opened the file again.
#[test]
fn parts_join_to_the_whole_value_on_writers_and_readers() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("parts.varlit");
    let mut writer = Blobs::create_writer(&path)?;
    fill(&mut writer)?;
    check_handle(&writer)?;
    writer.sync()?;
    check_handle(&writer)?;
    let reader = Blobs::open_reader(&path)?;
    check_handle(&reader)?;
    // The decoded record agrees with the bytes read in parts.
    let mut out = Blob::empty();
    assert!(reader.get_blob(&6, &mut out)?);
    assert_eq!(whole(&reader, 6)?, Some(encoded(&out)));
    drop(reader);
    drop(writer);
    let writer = Blobs::open_writer(&path)?;
    check_handle(&writer)?;
    Ok(())
}

/// A record whose fields are all key fields has an empty value: its length
/// is 0 and no part is read. A block type with no record at all has no
/// value for any key.
#[test]
fn an_empty_value_and_an_absent_key_read_no_part() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("empty.varlit");
    let mut writer = Blobs::create_writer(&path)?;
    let mut buf = [0u8; 16];
    let mut none = |_: KeyedValuePart<'_>| -> varlit::Result<bool> { panic!("no part") };
    assert_eq!(
        writer.read_blob_value_parts(&1, 0, &mut buf, &mut none)?,
        None
    );
    fill(&mut writer)?;
    writer.sync()?;
    let reader = Blobs::open_reader(&path)?;
    assert_eq!(
        reader.read_mark_value_parts(&5, 0, &mut buf, &mut none)?,
        Some(0)
    );
    assert_eq!(
        writer.read_mark_value_parts(&5, 0, &mut buf, &mut none)?,
        Some(0)
    );
    assert_eq!(
        reader.read_mark_value_parts(&6, 0, &mut buf, &mut none)?,
        None
    );
    assert_eq!(
        reader.read_unused_value_parts(&5, 0, &mut buf, &mut none)?,
        None
    );
    assert_eq!(
        writer.read_unused_value_parts(&5, 0, &mut buf, &mut none)?,
        None
    );
    // The untyped call on the handles the wrappers hold.
    let seen = reader
        .inner()
        .read_keyed_value_parts::<Blob>(&2, 0, &mut buf, &mut |_| Ok(false))?;
    assert_eq!(seen, Some(200 + ENVELOPE as u64));
    let seen = writer
        .inner()
        .read_keyed_value_parts::<Blob>(&2, 0, &mut buf, &mut |_| Ok(false))?;
    assert_eq!(seen, Some(200 + ENVELOPE as u64));
    Ok(())
}

/// What `visit` returns ends the read: `false` after the part it took, an
/// error as the call's error. A visit that reads the same handle's keyed
/// storage is refused, and the handle reads again afterwards.
#[test]
fn the_visit_stops_the_read_or_fails_it() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("visit.varlit");
    let mut writer = Blobs::create_writer(&path)?;
    fill(&mut writer)?;
    writer.sync()?;
    let reader = Blobs::open_reader(&path)?;
    for read in [&reader as Read<'_>, &writer] {
        let mut buf = [0u8; 512];
        let mut visits = 0;
        let stopped = read.parts(7, 0, &mut buf, &mut |_| {
            visits += 1;
            Ok(visits < 3)
        })?;
        assert_eq!((stopped, visits), (Some(300_000 + ENVELOPE as u64), 3));
        let failed = read.parts(7, 0, &mut buf, &mut |_| Err(Error::UnexpectedEof));
        assert!(matches!(failed, Err(Error::UnexpectedEof)));
    }
    let mut buf = [0u8; 512];
    let mut out = Blob::empty();
    let refused = reader.read_blob_value_parts(&7, 0, &mut buf, &mut |_| {
        reader.get_blob(&1, &mut out).map(|_| true)
    });
    assert!(matches!(refused, Err(Error::KeyedStorageBusy)));
    let refused = reader.read_blob_value_parts(&7, 0, &mut buf, &mut |_| {
        let mut inner = [0u8; 8];
        reader
            .read_blob_value_parts(&1, 0, &mut inner, &mut |_| Ok(true))
            .map(|_| true)
    });
    assert!(matches!(refused, Err(Error::KeyedStorageBusy)));
    assert!(reader.get_blob(&1, &mut out)?);
    Ok(())
}

/// A reader reads the generation it shows: a value the writer replaced and
/// published is read as it was, whole, until the reader follows.
#[test]
fn a_reader_reads_its_generation_until_it_follows() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("follow.varlit");
    let mut writer = Blobs::create_writer(&path)?;
    writer.put_blob(&blob(1, 50_000))?;
    writer.sync()?;
    let mut reader = Blobs::open_reader(&path)?;
    let old = encoded(&blob(1, 50_000));
    assert_eq!(whole(&reader, 1)?, Some(old.clone()));
    let mut replaced = blob(1, 70_000);
    replaced.tag = 9;
    writer.put_blob(&replaced)?;
    // Staged: the writer reads its own change.
    assert_eq!(whole(&writer, 1)?, Some(encoded(&replaced)));
    writer.sync()?;
    let (len, bytes) = joined(&reader, 1, 0, 1000, usize::MAX)?;
    assert_eq!(len, Some(old.len() as u64));
    assert!(bytes == old);
    reader.follow()?;
    assert_eq!(whole(&reader, 1)?, Some(encoded(&replaced)));
    Ok(())
}

/// What a part read costs in tree and overflow pages (taken from the page
/// buffers or read from the file), by the handle's own counters: a part at
/// the start of a long value costs the path to its leaf and the pages that
/// hold the part, not the value; the last part costs the path and one read
/// of each page of the chain, which is followed page to page; the whole
/// value through a buffer smaller than a page costs the same.
#[test]
fn a_part_costs_its_pages_and_the_chain_before_it() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cost.varlit");
    let mut writer = Blobs::create_writer(&path)?;
    fill(&mut writer)?;
    writer.sync()?;
    let reader = Blobs::open_reader(&path)?;
    let total = 1_000_003 + ENVELOPE as u64;
    let chain = (total + 8 - 256).div_ceil(PAGE_DATA as u64);
    let pages = |file: &VarlitFile| -> varlit::Result<u64> {
        let stats = file.keyed_storage_stats()?;
        Ok(stats.page_hits + stats.page_loads)
    };
    for (file, read) in [
        (reader.inner().file(), &reader as Read<'_>),
        (writer.inner().file(), &writer),
    ] {
        let height = file.keyed_storage_stats()?.height;
        let before = pages(file)?;
        let (_, first) = joined(read, 8, 0, 4096, 1)?;
        assert_eq!(first.len(), 4096);
        let first_cost = pages(file)? - before;
        assert!(
            first_cost <= height + 2,
            "the first part read {first_cost} pages of a tree {height} high"
        );
        let before = pages(file)?;
        let (_, last) = joined(read, 8, total - 100, 4096, 1)?;
        assert_eq!(last.len(), 100);
        let last_cost = pages(file)? - before;
        assert!(
            (chain..=chain + height).contains(&last_cost),
            "the last part read {last_cost} pages of a chain of {chain}"
        );
        // The whole value through a small buffer walks the chain once: a
        // page a part ends inside is kept for the part that follows.
        let before = pages(file)?;
        let (_, all) = joined(read, 8, 0, 3000, usize::MAX)?;
        assert_eq!(all.len() as u64, total);
        let all_cost = pages(file)? - before;
        assert_eq!(
            (first_cost, last_cost, all_cost),
            (height + 1, height + chain, height + chain),
            "pages read for the first part, the last part and the whole value"
        );
    }
    Ok(())
}

fn damaged_copy(bytes: &[u8], at: usize, flip: u8, to: &std::path::Path) -> std::io::Result<()> {
    let mut bytes = bytes.to_vec();
    bytes[at] ^= flip;
    std::fs::write(to, bytes)
}

/// Reads every damage-test value whole in parts and by its last part
/// alone: `(errors, wrong)`, the reads that failed and those that gave
/// bytes other than the value's.
fn read_back(read: Read<'_>, ids: std::ops::Range<u64>, len: usize) -> (u64, u64) {
    let (mut errors, mut wrong) = (0, 0);
    for id in ids {
        let expected = encoded(&blob(id, len));
        let total = expected.len() as u64;
        match joined(read, id, 0, 1000, usize::MAX) {
            Ok((Some(seen), bytes)) if seen == total && bytes == expected => {}
            Ok(_) => wrong += 1,
            Err(_) => errors += 1,
        }
        match joined(read, id, total - 50, 1000, usize::MAX) {
            Ok((Some(seen), bytes))
                if seen == total && bytes == expected[expected.len() - 50..] => {}
            Ok(_) => wrong += 1,
            Err(_) => errors += 1,
        }
    }
    (errors, wrong)
}

/// One bit flipped in an overflow page in place, in its header (magic,
/// used bytes, the link to the next page, checksum) or its data: a part
/// read of a value whose chain holds the page fails, on a reader and on a
/// writer, whether the page holds the bytes asked for or only leads to
/// them, and no read gives other bytes than the value's. A trusted handle
/// (`ReadValidation::TRUSTED`) checks no page: it reads a flipped data
/// byte as it is.
#[test]
fn a_damaged_overflow_chain_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pages.varlit");
    let (ids, len) = (0..6u64, 9 * PAGE_DATA + 700);
    {
        let mut file = VarlitFile::create(Blobs::spec(), &path)?;
        for id in ids.clone() {
            file.put_keyed(&blob(id, len))?;
        }
        file.sync()?;
        // Rewrites of other keys fill the ring until checkpoints put the
        // checked values' pages in place.
        for _ in 0..400 {
            for id in 10_000..10_200 {
                file.put_keyed(&blob(id, 60))?;
            }
            file.sync()?;
        }
    }
    let bytes = std::fs::read(&path)?;
    let spec: FormatSpec = Blobs::spec();
    let trusted = spec
        .with_resource_limits(ReadLimits::STANDARD.with_read_validation(ReadValidation::TRUSTED));
    let damaged = dir.path().join("damaged.varlit");
    let overflow: Vec<usize> = (0..bytes.len() - 4096)
        .step_by(4096)
        .filter(|page| &bytes[page + 16..page + 20] == b"VKOV")
        .collect();
    assert!(overflow.len() >= 50, "{} overflow pages", overflow.len());
    // Magic, used bytes, next page (low and high bytes), checksum, data.
    for offset in [17usize, 20, 24, 26, 30, 32, 36, 2048, 4095] {
        let (mut reader_reports, mut writer_reports) = (0, 0);
        for page in overflow.iter().step_by(7) {
            damaged_copy(&bytes, page + offset, 1, &damaged)?;
            {
                let file = VarlitFile::open_readonly(spec, &damaged)?;
                let (errors, wrong) = read_back(&file, ids.clone(), len);
                assert_eq!(wrong, 0, "reader, page {page} byte {offset}: a wrong value");
                reader_reports += u64::from(errors > 0);
            }
            let file = VarlitFile::open(spec, &damaged)?;
            let (errors, wrong) = read_back(&file, ids.clone(), len);
            assert_eq!(wrong, 0, "writer, page {page} byte {offset}: a wrong value");
            writer_reports += u64::from(errors > 0);
        }
        assert!(reader_reports > 0, "byte {offset}: no reader reported it");
        assert!(writer_reports > 0, "byte {offset}: no writer reported it");
    }
    // A flipped data byte: an error when checked, the flipped byte with no
    // error when trusted.
    let mut trusted_reads = 0;
    for page in &overflow {
        damaged_copy(&bytes, page + 2048, 1, &damaged)?;
        let file = VarlitFile::open_readonly(spec, &damaged)?;
        if read_back(&file, ids.clone(), len).0 == 0 {
            continue;
        }
        let file = VarlitFile::open_readonly(trusted, &damaged)?;
        assert_eq!(read_back(&file, ids.clone(), len), (0, 1));
        trusted_reads += 1;
        break;
    }
    assert_eq!(trusted_reads, 1, "no overflow page in place to damage");
    Ok(())
}
