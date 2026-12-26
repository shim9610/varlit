//! Paged record reads outside the chunked layout.
//!
//! A fixed record longer than 64 KiB is not chunked: it has one checksum, so
//! a paged read streams the whole record through it before handing out any
//! part. And a cursor names a record by offset, so one kept across a
//! replacement can point past the end of what is stored there now.

use std::io::{Seek, SeekFrom, Write};

use varlit::{
    Endian, Error, FormatSpec, ReadValidation, RecordCursor, RecordPage, VarlitBlock, VarlitEmpty,
    encode_to_vec, varlit_format,
};

const SLAB_BYTES: usize = 100_000;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 20, version = 1, kind = "fixed")]
struct Slab {
    seq: u64,
    bytes: [u8; SLAB_BYTES],
}

macro_rules! slab_format {
    ($name:ident, $magic:literal, $integrity:ident) => {
        varlit_format! {
            pub struct $name {
                magic: $magic;
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: $integrity;
                index: block_offset_chain;
                blocks: [Slab];
            }
        }
    };
}

slab_format!(SlabCrc, b"GCRDSLC1", crc32);
slab_format!(SlabCrcHeader, b"GCRDSLH1", crc32_with_header);
slab_format!(SlabNone, b"GCRDSLN1", none);

fn unchecked(spec: FormatSpec) -> FormatSpec {
    spec.with_read_limits(
        spec.read_limits()
            .with_read_validation(ReadValidation::STRUCTURE_ONLY),
    )
}

fn slab(seq: u64) -> Box<Slab> {
    let mut slab = Box::new(Slab::empty());
    slab.seq = seq;
    for (i, byte) in slab.bytes.iter_mut().enumerate() {
        *byte = ((i as u64)
            .wrapping_mul(2_654_435_761)
            .wrapping_add(seq * 97)
            >> 5) as u8;
    }
    slab
}

fn payload(seq: u64) -> Vec<u8> {
    encode_to_vec(&*slab(seq), Endian::Little).expect("encode")
}

fn build_slabs(spec: FormatSpec, path: &std::path::Path) {
    let mut writer = spec.create_writer(path).expect("create");
    for seq in 1..=3 {
        writer.push(&*slab(seq)).expect("push");
    }
    writer.sync().expect("sync");
}

fn read_paged(
    read_into: &dyn Fn(&mut [u8]) -> varlit::Result<RecordPage>,
    read_from: &dyn Fn(RecordCursor, &mut [u8]) -> varlit::Result<RecordPage>,
    buffer: usize,
) -> varlit::Result<Vec<u8>> {
    let mut out = vec![0u8; buffer];
    let mut all = Vec::new();
    let mut page = read_into(&mut out)?;
    loop {
        all.extend_from_slice(&out[..page.filled]);
        let Some(next) = page.next else { break };
        assert_eq!(
            page.filled, buffer,
            "a page ended before its buffer was full"
        );
        page = read_from(next, &mut out)?;
    }
    assert_eq!(all.len() as u64, page.end);
    Ok(all)
}

/// The three records' payloads read in pages of `buffer`.
fn paged_slabs(
    spec: FormatSpec,
    path: &std::path::Path,
    buffer: usize,
) -> Vec<varlit::Result<Vec<u8>>> {
    let reader = spec.open_reader(path).expect("open");
    let mut entries = Vec::new();
    reader
        .block_entries_into::<Slab>(&mut entries)
        .expect("entries");
    assert_eq!(entries.len(), 3);
    entries
        .iter()
        .map(|entry| {
            assert!(!entry.is_chunked(), "a fixed record is never chunked");
            read_paged(
                &|out| reader.read_record_into(entry, out),
                &|cursor, out| reader.read_record_from(cursor, out),
                buffer,
            )
        })
        .collect()
}

fn offsets(spec: FormatSpec, path: &std::path::Path) -> Vec<(u64, u64, u64)> {
    let reader = spec.open_reader(path).expect("open");
    let mut entries = Vec::new();
    reader
        .block_entries_into::<Slab>(&mut entries)
        .expect("entries");
    entries
        .iter()
        .map(|entry| {
            (
                entry.record_offset(),
                entry.payload_offset(),
                entry.payload_len(),
            )
        })
        .collect()
}

fn overwrite(path: &std::path::Path, at: u64, bytes: &[u8]) {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open for damage");
    file.seek(SeekFrom::Start(at)).expect("seek");
    file.write_all(bytes).expect("write");
}

fn all_specs() -> [(&'static str, FormatSpec, bool); 5] {
    [
        ("crc32", SlabCrc::spec(), true),
        ("crc32_with_header", SlabCrcHeader::spec(), true),
        ("none", SlabNone::spec(), false),
        ("crc32, unchecked", unchecked(SlabCrc::spec()), false),
        (
            "crc32_with_header, unchecked",
            unchecked(SlabCrcHeader::spec()),
            false,
        ),
    ]
}

#[test]
fn a_long_fixed_record_reads_the_same_in_pages_of_any_size() {
    for (name, spec, _) in all_specs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("slabs.varlit");
        build_slabs(spec, &path);
        for buffer in [777usize, 65_536, 65_537, 1 << 20] {
            let pages = paged_slabs(spec, &path, buffer);
            for (seq, page) in (1..=3u64).zip(pages) {
                let page = page.unwrap_or_else(|e| panic!("{name} buffer {buffer}: {e}"));
                assert!(page == payload(seq), "{name} buffer {buffer} record {seq}");
            }
        }
    }
}

#[test]
fn a_damaged_long_fixed_record_hands_out_no_page() {
    for (name, spec, verified) in all_specs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("slabs.varlit");
        build_slabs(spec, &path);
        let (_, payload_offset, payload_len) = offsets(spec, &path)[1];
        assert_eq!(payload_len, SLAB_BYTES as u64 + 8);
        // Past the first 64 KiB, so a page-at-a-time check would miss it on
        // the first page.
        let at = payload_offset + 90_000;
        let old = std::fs::read(&path).expect("read")[at as usize];
        overwrite(&path, at, &[old ^ 0x40]);

        let pages = paged_slabs(spec, &path, 4_096);
        assert!(
            *pages[0].as_ref().expect("first record") == payload(1),
            "{name}"
        );
        assert!(
            *pages[2].as_ref().expect("third record") == payload(3),
            "{name}"
        );
        if verified {
            assert!(
                matches!(pages[1], Err(Error::ChecksumMismatch { .. })),
                "{name}: {:?}",
                pages[1].as_ref().map(Vec::len)
            );
            // The refusal comes on the first page, before any byte is
            // reported as filled, and again on a retry.
            let reader = spec.open_reader(&path).expect("open");
            let mut entries = Vec::new();
            reader
                .block_entries_into::<Slab>(&mut entries)
                .expect("entries");
            let mut out = vec![0u8; 16];
            for _ in 0..2 {
                assert!(matches!(
                    reader.read_record_into(&entries[1], &mut out),
                    Err(Error::ChecksumMismatch { .. })
                ));
            }
            // A good record read in between does not make the bad one pass.
            reader
                .read_record_into(&entries[0], &mut out)
                .expect("good record");
            assert!(matches!(
                reader.read_record_into(&entries[1], &mut out),
                Err(Error::ChecksumMismatch { .. })
            ));
        } else {
            // No verification was asked for: the stored bytes come back.
            let mut expected = payload(2);
            expected[90_000] ^= 0x40;
            assert!(
                *pages[1].as_ref().expect("second record") == expected,
                "{name}"
            );
        }
    }
}

#[test]
fn the_checksum_of_a_long_fixed_record_covers_its_footer() {
    for (name, spec) in [
        ("crc32", SlabCrc::spec()),
        ("crc32_with_header", SlabCrcHeader::spec()),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("slabs.varlit");
        build_slabs(spec, &path);
        let records = offsets(spec, &path);
        let (first, second) = (records[0].0, records[1].0);
        let (_, third_payload, third_len) = records[2];

        // The third record's footer names the second as its predecessor.
        // Make it name the first instead: still a well-formed link.
        let bytes = std::fs::read(&path).expect("read");
        let footer = (third_payload + third_len) as usize;
        let stored: Vec<usize> = bytes[footer..]
            .windows(8)
            .enumerate()
            .filter(|(_, window)| *window == second.to_le_bytes())
            .map(|(at, _)| footer + at)
            .collect();
        assert_eq!(
            stored.len(),
            1,
            "{name}: the footer stores its predecessor once"
        );
        overwrite(&path, stored[0] as u64, &first.to_le_bytes());

        // The open frames records without checking payloads, so the damage
        // is found by the read.
        let reader = spec.open_reader(&path).expect("open");
        let mut entries = Vec::new();
        reader
            .block_entries_into::<Slab>(&mut entries)
            .expect("entries");
        assert_eq!(entries[2].prev_same_block_offset(), Some(first));
        let mut out = vec![0u8; 4_096];
        assert!(
            matches!(
                reader.read_record_into(&entries[2], &mut out),
                Err(Error::ChecksumMismatch { .. })
            ),
            "{name}: a changed footer must fail the record's checksum"
        );
        reader
            .read_record_into(&entries[1], &mut out)
            .expect("the record before it still reads");
    }
}

// ---------------------------------------------------------------------------
// A cursor that outlived the record it was taken from.

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 21, version = 1, kind = "variable")]
struct Blob {
    #[varlit(field_id = 1)]
    bytes: Vec<u8>,
}

varlit_format! {
    pub struct Rewritable {
        magic: b"GCRDRWR1";
        version: 1;
        endian: little;
        schema_hash: computed;
        log_storage: linear;
        integrity: crc32_with_header;
        index: scan_on_open;
        commit: none;
        blocks: [Blob];
    }
}

#[cfg(feature = "compression-zstd")]
varlit_format! {
    pub struct RewritablePacked {
        magic: b"GCRDRWZ1";
        version: 1;
        endian: little;
        schema_hash: computed;
        log_storage: linear;
        integrity: crc32_with_header;
        index: scan_on_open;
        commit: none;
        compression: variable_blocks(
            zstd,
            level = default,
            header = record_explicit,
            min_len = 1,
            only_if_smaller = false,
            max_len = 67108864,
        );
        blocks: [Blob];
    }
}

fn blob(len: usize, seed: u64) -> Blob {
    Blob {
        bytes: (0..len as u64)
            .map(|i| ((i * 2_654_435_761 + seed) >> 7) as u8)
            .collect(),
    }
}

/// Takes a cursor into the first record at `before` bytes long, replaces
/// that record with one `after` bytes long, and reads from the old cursor
/// through a fresh handle.
fn stale_cursor_read(spec: FormatSpec, before: usize, after: usize) -> varlit::Result<RecordPage> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("stale.varlit");
    let mut writer = spec.create_writer(&path).expect("create");
    writer.push(&blob(before, 1)).expect("push");
    writer.push(&blob(10, 2)).expect("push");
    writer.sync().expect("sync");

    let cursor = {
        let reader = spec.open_reader(&path).expect("open");
        let mut entries = Vec::new();
        reader
            .block_entries_into::<Blob>(&mut entries)
            .expect("entries");
        // Most of the record, so the cursor sits well past the replacement.
        let mut out = vec![0u8; before - before / 8];
        let page = reader
            .read_record_into(&entries[0], &mut out)
            .expect("first page");
        let cursor = page.next.expect("the record goes on");
        assert_eq!(cursor.record_offset(), entries[0].record_offset());
        cursor
    };

    writer
        .replace_rewrite(0, &blob(after, 3))
        .expect("replace with a shorter record");
    writer.sync().expect("sync");
    drop(writer);

    let reader = spec.open_reader(&path).expect("reopen");
    let mut entries = Vec::new();
    reader
        .block_entries_into::<Blob>(&mut entries)
        .expect("entries");
    assert_eq!(
        entries[0].record_offset(),
        cursor.record_offset(),
        "the replacement sits where the old record was"
    );
    assert!(cursor.offset() > after as u64 + 64);
    let mut out = vec![0u8; 4_096];
    let result = reader.read_record_from(cursor, &mut out);

    // The handle is still good for the record as it is now.
    let mut whole = Vec::new();
    reader
        .read_logical_payload_into(&entries[0], &mut whole)
        .expect("read the replacement");
    assert!(whole == encode_to_vec(&blob(after, 3), Endian::Little).expect("encode"));
    result
}

fn assert_past_end(result: varlit::Result<RecordPage>, what: &str) {
    match result {
        Err(Error::InvalidCanonicalEncoding(message)) => assert_eq!(
            message, "record read starts past the record's end",
            "{what}"
        ),
        other => panic!("{what}: expected a past-the-end refusal, got {other:?}"),
    }
}

#[test]
fn a_cursor_past_the_end_of_a_replaced_plain_record_is_refused() {
    assert_past_end(stale_cursor_read(Rewritable::spec(), 50_000, 100), "plain");
}

#[test]
fn a_cursor_past_the_end_of_a_replaced_chunked_record_is_refused() {
    // Chunked before and after.
    assert_past_end(
        stale_cursor_read(Rewritable::spec(), 400_000, 100_000),
        "chunked",
    );
    // Chunked before, plain after.
    assert_past_end(
        stale_cursor_read(Rewritable::spec(), 400_000, 100),
        "chunked to plain",
    );
}

#[cfg(feature = "compression-zstd")]
#[test]
fn a_cursor_past_the_end_of_a_replaced_compressed_record_is_refused() {
    assert_past_end(
        stale_cursor_read(RewritablePacked::spec(), 50_000, 100),
        "compressed",
    );
    assert_past_end(
        stale_cursor_read(RewritablePacked::spec(), 400_000, 100_000),
        "compressed, chunked",
    );
}
