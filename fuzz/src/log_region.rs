//! A file with a shared log region (`log_storage: region`, experimental)
//! read back from damaged bytes: the region area, its tail entry, its chunk
//! offsets, the records in the region and everything around them.
//!
//! The valid file is the fixture format of the library's tests
//! (`crates/varlit/tests/support/log_region_fixture.rs`), grown past what the
//! committed fixture holds: records in three chunks, and a ring that was
//! checkpointed after the last of them, so the tail entry and the chunk
//! offsets a reader goes by are in their place in the metadata record, where
//! nothing but their own checks guards them. An input damages a copy of it.
//! An input can also be a whole file, which is how the committed fixture and
//! its mutations are seeds: there the tail entry is in the ring, under the
//! checksum of the frame that published it.
//!
//! With bit 6 of the first input byte set, the valid file is instead one of
//! the same format with `Event` in a log region of its own (#153): its
//! records are in region 1, whose area follows the shared one, and the
//! damage that aims at the area aims at that one.
//!
//! Every call must end. A record a read returns is one that was written: the
//! format checksums each record with its header and its position, so damage
//! may hide records or fail a read, never invent one.

use varlit::{MatrixKey, RecordIndexEntry, VarlitEmpty};

#[path = "../../crates/varlit/tests/support/log_region_fixture.rs"]
pub mod fixture;

use fixture::{CELLS, Event, Field, RegionFixture};

/// Events the valid file publishes. One more is written and never
/// published.
const PUBLISHED: u64 = 30;
/// The event a recovering writer appends.
const APPENDED: u64 = 40;
/// No walk of a file this size frames more records than this.
const WALK_LIMIT: usize = 1 << 16;

// Offsets inside the log region area (`docs/design/log-as-matrix.md`).
const AREA_CRC: usize = 32;
const AREA_TAIL_RECORDS: usize = 56;
const AREA_CHUNKS: usize = 80;
const AREA_LEN: usize = 592;
/// Bytes from one log region area to the next.
const AREA_STRIDE: usize = 624;
/// The control bit that picks the file with `Event` in a region of its own.
const OWN: u8 = 0x40;

/// The fixture's blocks with `Event` in a log region of its own.
const OWN_EVENT: &[varlit::BlockIdentity] = &[
    <Field as varlit::VarlitBlock>::IDENTITY,
    <Event as varlit::VarlitBlock>::IDENTITY.with_own_log_region(true),
];

fn spec(own: bool) -> varlit::FormatSpec {
    if own {
        RegionFixture::spec()
            .with_block_identities(OWN_EVENT)
            .with_computed_schema_hash()
    } else {
        RegionFixture::spec()
    }
}

/// Where the area of the region that holds the events starts: the shared
/// one, or the next in a file with `Event` in a region of its own.
fn events_area(bytes: &[u8], own: bool) -> Option<usize> {
    Some(area_at(bytes)? + if own { AREA_STRIDE } else { 0 })
}

fn word(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// Where the log region area starts in `bytes`.
fn area_at(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"VLGR")
}

/// CRC-32 (IEEE) of `bytes`.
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

/// Makes the checksum of the area's fixed part match its bytes: bytes 0 to
/// 32, and in area version 2 bytes 36 to 40 too.
fn reseal(bytes: &mut [u8], area: usize) {
    // A whole file given as input may end inside its area.
    if bytes.len() >= area + AREA_CRC + 8 {
        let mut fixed = [0u8; AREA_CRC + 4];
        fixed[..AREA_CRC].copy_from_slice(&bytes[area..area + AREA_CRC]);
        let covered = if bytes[area + 4..area + 6] == [2, 0] {
            fixed[AREA_CRC..].copy_from_slice(&bytes[area + 36..area + 40]);
            AREA_CRC + 4
        } else {
            AREA_CRC
        };
        let crc = crc32(&fixed[..covered]);
        bytes[area + AREA_CRC..area + AREA_CRC + 4].copy_from_slice(&crc.to_le_bytes());
    } else if bytes.len() >= area + AREA_CRC + 4 {
        let crc = crc32(&bytes[area..area + AREA_CRC]);
        bytes[area + AREA_CRC..area + AREA_CRC + 4].copy_from_slice(&crc.to_le_bytes());
    }
}

/// Puts right the checksum of every log region area in `bytes`.
pub(crate) fn reseal_areas(bytes: &mut [u8]) {
    let areas: Vec<usize> = (0..bytes.len().saturating_sub(3))
        .filter(|at| &bytes[*at..at + 4] == b"VLGR")
        .collect();
    for area in areas {
        reseal(bytes, area);
    }
}

/// The valid file every input damages a copy of, built once per process:
/// with `Event` in the shared region, or in one of its own.
fn undamaged(own: bool) -> &'static Vec<u8> {
    static SHARED: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    static OWN_FILE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let file = if own { &OWN_FILE } else { &SHARED };
    file.get_or_init(|| {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let path = dir.path().join("region.varlit");
        let mut writer = spec(own)
            .create_writer_with_dims(&path, fixture::dims())
            .expect("create");
        let cell = |writer: &mut varlit::VarlitWriter, cell: u64| {
            writer
                .put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: cell as f64 })
                .expect("write a cell");
        };
        for at in 0..CELLS {
            cell(&mut writer, at);
        }
        // Publications of a few records each: the region grows to three
        // chunks.
        for step in 0..PUBLISHED {
            writer.push(&fixture::event(step)).expect("push");
            if step % 4 == 3 {
                writer.sync().expect("sync");
            }
        }
        writer.sync().expect("sync");
        // Publications of one cell until the ring is checkpointed: the tail
        // entry is then in place.
        let area = events_area(&std::fs::read(&path).expect("read"), own).expect("the area");
        let mut rounds = 0u64;
        loop {
            let bytes = std::fs::read(&path).expect("read");
            if word(&bytes, area + AREA_TAIL_RECORDS) == Some(PUBLISHED) {
                break;
            }
            rounds += 1;
            assert!(rounds < 50_000, "the ring was never checkpointed");
            cell(&mut writer, rounds % CELLS);
            writer.sync().expect("sync");
        }
        // A record that is never published.
        writer.push(&fixture::event(PUBLISHED)).expect("push");
        writer.flush().expect("flush");
        // The file as a crash here leaves it, with the writer still open.
        let image = std::fs::read(&path).expect("read the file back");
        drop(writer);
        image
    })
}

/// Holds `event` to be one a writer of the fixture format wrote.
fn written(event: &Event) {
    assert!(
        event.step <= APPENDED && *event == fixture::event(event.step),
        "a read returned an event of step {} and {} bytes, never written",
        event.step,
        event.what.len()
    );
}

/// Reads everything `file` shows: the count, the checksums, the index, the
/// events, a scan and the cells. With `published`, the file is undamaged and
/// shows exactly that many events. Returns whether every read succeeded.
fn read_all(file: &varlit::VarlitFile, published: Option<u64>) -> bool {
    let mut whole = true;
    let pristine = published.is_some();
    let mut failed = |what: &str, error: &varlit::Error| {
        assert!(!pristine, "the undamaged file refused {what}: {error}");
        whole = false;
    };
    match file.record_count() {
        Ok(count) => {
            if let Some(published) = published {
                assert_eq!(count as u64, published);
            }
        }
        Err(error) => failed("its record count", &error),
    }
    match file.verify_all() {
        Ok(count) => {
            if let Some(published) = published {
                assert_eq!(count as u64, published);
            }
        }
        Err(error) => failed("verify_all", &error),
    }
    // The index, page by page.
    let mut entries = vec![RecordIndexEntry::EMPTY; 64];
    let (mut walked, mut from) = (0usize, None);
    loop {
        let page = match from {
            None => file.index_entries(&mut entries),
            Some(from) => file.index_entries_from(from, &mut entries),
        };
        match page {
            Ok(page) => {
                walked += page.filled;
                assert!(walked <= WALK_LIMIT, "the index walk does not end");
                match page.next {
                    Some(next) => from = Some(next),
                    None => break,
                }
            }
            Err(error) => {
                failed("its index", &error);
                break;
            }
        }
    }
    if let Some(published) = published {
        assert_eq!(walked as u64, published);
    }
    // The events, decoded.
    let mut events = vec![Event::empty(); 8];
    let mut payload = Vec::new();
    let (mut seen, mut from) = (0u64, None);
    loop {
        let page = match from {
            None => file.blocks::<Event>(&mut payload, &mut events),
            Some(from) => file.blocks_from::<Event>(from, &mut payload, &mut events),
        };
        match page {
            Ok(page) => {
                for event in &events[..page.filled] {
                    written(event);
                    if pristine {
                        // The published events in order, then the one a
                        // recovering writer appended.
                        let step = if seen < PUBLISHED { seen } else { APPENDED };
                        assert_eq!(event.step, step);
                    }
                    seen += 1;
                }
                assert!(seen <= WALK_LIMIT as u64, "the walk of events does not end");
                match page.next {
                    Some(next) => from = Some(next),
                    None => break,
                }
            }
            Err(error) => {
                failed("its events", &error);
                break;
            }
        }
    }
    if let Some(published) = published {
        assert_eq!(seen, published);
    }
    let mut scanned = 0usize;
    for event in file.scan() {
        match event {
            Ok(_) => {
                scanned += 1;
                assert!(scanned <= WALK_LIMIT, "the scan does not end");
            }
            Err(error) => {
                failed("a scan", &error);
                break;
            }
        }
    }
    let mut field = Field::empty();
    for cell in 0..CELLS {
        match file.read_matrix_cell(MatrixKey::new(cell, 0), &mut field) {
            // The value written, or the zero a read leaves for a cell it
            // does not return.
            Ok(()) => assert!(
                field.rho == cell as f64 || (!pristine && field.rho == 0.0),
                "cell {cell} reads {}, never written",
                field.rho
            ),
            Err(error) => failed("a cell", &error),
        }
    }
    whole
}

/// Opens the file at `path` as a reader (every read, a follow, every read
/// again), through `diagnose_file` and `check_file`, and as a writer
/// (recovery, every read, a record and a cell, a publication). With
/// `published`, the file is undamaged. Returns whether every call succeeded.
fn open_and_read(path: &std::path::Path, published: Option<u64>, own: bool) -> bool {
    let pristine = published.is_some();
    let spec = spec(own);
    let mut whole = true;
    match spec.open_reader(path) {
        Ok(mut reader) => {
            whole &= read_all(reader.file(), published);
            match reader.follow() {
                Ok(_) => whole &= read_all(reader.file(), published),
                Err(error) => {
                    assert!(!pristine, "the undamaged file refused a follow: {error}");
                    whole = false;
                }
            }
        }
        Err(error) => {
            assert!(!pristine, "the undamaged file did not open: {error}");
            whole = false;
        }
    }
    // A report, whatever the file holds; it passes on the undamaged file.
    let report = varlit::diagnose_file(spec, path);
    assert!(!pristine || report.passed(), "{report:#?}");
    whole &= report.passed();
    // The generated check takes the declared format, which keeps `Event`
    // in the shared region; `diagnose_file` above checks the other file.
    if !own && let Ok(check) = RegionFixture::check_file(path) {
        whole &= check.checks().iter().all(|check| check.error.is_none());
    }
    match spec.open_writer(path) {
        Ok(mut writer) => {
            whole &= read_all(writer.file(), published);
            let wrote = writer
                .push(&fixture::event(APPENDED))
                .and_then(|_| writer.put_matrix_cell(MatrixKey::new(1, 0), &Field { rho: 1.0 }))
                .and_then(|()| writer.sync());
            assert!(
                !pristine || wrote.is_ok(),
                "the undamaged file refused a write"
            );
            if wrote.is_ok() {
                whole &= read_all(writer.file(), published.map(|published| published + 1));
            } else {
                whole = false;
            }
        }
        Err(error) => {
            assert!(
                !pristine,
                "the undamaged file did not open for writing: {error}"
            );
            whole = false;
        }
    }
    whole
}

/// Damages the valid file as `data` says and reads it. The first byte picks
/// the damage, by its low three bits:
///
/// - 0: bytes written over the file at a place scaled to its length;
/// - 1: bit flips anywhere in the file;
/// - 2: the file cut short;
/// - 3: bytes written over the log region area, from an offset inside it;
/// - 4: 8-byte words of the area set to values: each ten bytes are a word's
///   index and its value;
/// - 5: bit flips in the chunks of the region, where its records are;
/// - 6: bit flips in the first 4 KiB after the area's record, where the ring
///   starts;
/// - 7: the rest of the input is the whole file.
///
/// With the top bit set, the checksum of the area's fixed part is put right
/// afterwards. Bit 6 picks the file with `Event` in a region of its own,
/// whose area of that region the damage to the area aims at. An input of
/// the one byte reads the undamaged file. Returns whether every call
/// succeeded.
pub fn run(data: &[u8]) -> bool {
    let Some((&control, rest)) = data.split_first() else {
        return true;
    };
    let Ok(dir) = tempfile::tempdir() else {
        return true;
    };
    let path = dir.path().join("region.varlit");
    let pristine = rest.is_empty();
    let own = control & OWN != 0;
    let whole_file = !pristine && control & 7 == 7;
    let mut bytes = if whole_file {
        rest.to_vec()
    } else {
        undamaged(own).clone()
    };
    if !pristine && !whole_file {
        let len = bytes.len();
        let area = events_area(&bytes, own).expect("the area");
        let scaled = |pair: &[u8], over: usize| {
            usize::from(u16::from_le_bytes([
                pair[0],
                pair.get(1).copied().unwrap_or(0),
            ])) * over
                / 65_536
        };
        match control & 7 {
            0 => {
                let start = scaled(rest, len);
                let patch = rest.get(2..).unwrap_or_default();
                let end = (start + patch.len()).min(len);
                bytes[start..end].copy_from_slice(&patch[..end - start]);
            }
            1 => {
                for triple in rest.as_chunks::<3>().0 {
                    bytes[scaled(triple, len)] ^= 1 << (triple[2] % 8);
                }
            }
            2 => bytes.truncate(scaled(rest, len)),
            3 => {
                let start = area + scaled(rest, AREA_LEN);
                let patch = rest.get(2..).unwrap_or_default();
                let end = (start + patch.len()).min(area + AREA_LEN).min(len);
                bytes[start..end].copy_from_slice(&patch[..end - start]);
            }
            4 => {
                for choice in rest.as_chunks::<10>().0 {
                    let at = area + usize::from(choice[0]) % (AREA_LEN / 8) * 8;
                    // The second byte picks the value itself, or a value
                    // near one the file means something by.
                    let value = u64::from_le_bytes(choice[2..10].try_into().expect("eight"));
                    let value = match choice[1] % 4 {
                        0 => value,
                        1 => (len as u64).wrapping_sub(value % 4096),
                        2 => word(&bytes, at)
                            .unwrap_or(0)
                            .wrapping_add(value % 129)
                            .wrapping_sub(64),
                        _ => u64::MAX - (value % 64),
                    };
                    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
                }
            }
            5 => {
                // The chunks follow the ring; chunk 0's offset is in place.
                let from = word(&bytes, area + AREA_CHUNKS).unwrap_or(0) as usize;
                let from = from.min(len - 1);
                for triple in rest.as_chunks::<3>().0 {
                    bytes[from + scaled(triple, len - from)] ^= 1 << (triple[2] % 8);
                }
            }
            _ => {
                let from = (area + AREA_LEN).min(len - 1);
                let over = (len - from).min(4096);
                for triple in rest.as_chunks::<3>().0 {
                    bytes[from + scaled(triple, over)] ^= 1 << (triple[2] % 8);
                }
            }
        }
        if control & 0x80 != 0 {
            reseal(&mut bytes, area);
        }
    } else if whole_file
        && control & 0x80 != 0
        && let Some(area) = area_at(&bytes)
    {
        reseal(&mut bytes, area);
    }
    if std::fs::write(&path, &bytes).is_err() {
        return true;
    }
    open_and_read(&path, pristine.then_some(PUBLISHED), own)
}

/// The committed fixture file of the library's tests, and where its area is.
pub fn committed_fixture() -> std::io::Result<Vec<u8>> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/varlit/tests/fixtures/log-region/region.varlit"),
    )
}

/// Seeds for the target: one input per kind of damage, the committed
/// fixture as a whole file, and mutations of it. Each is a name and the
/// input's bytes.
pub fn seeds() -> std::io::Result<Vec<(&'static str, Vec<u8>)>> {
    let mut seeds: Vec<(&'static str, Vec<u8>)> = vec![
        ("undamaged", vec![0]),
        ("overwrite", vec![0, 0x00, 0x80, 0xff, 0x00, 0x13, 0x37]),
        ("flips", vec![1, 0x00, 0x40, 3, 0x00, 0xc0, 5]),
        ("cut", vec![2, 0x00, 0xa0]),
        // The tail entry's four words overwritten, from offset 48.
        ("area-tail", {
            let mut input = vec![3, 0xc1, 0x14];
            input.extend_from_slice(&[0x10; 32]);
            input
        }),
        // The magic, and the shape with the checksum put right.
        ("area-magic", vec![3, 0, 0, b'V', b'L', b'G', b'X']),
        ("area-shape-sealed", vec![0x83, 0xe7, 0x06, 0, 0, 0, 1]),
        // Words of the area: the end, the record count, chunk 0 and chunk 1.
        ("area-words", {
            let mut input = vec![4];
            for (index, kind, value) in
                [(6u8, 0u8, 1u64 << 40), (7, 2, 65), (10, 1, 100), (11, 0, 0)]
            {
                input.extend_from_slice(&[index, kind]);
                input.extend_from_slice(&value.to_le_bytes());
            }
            input
        }),
        (
            "record-flips",
            vec![5, 0x10, 0x00, 1, 0x00, 0x30, 7, 0x00, 0x90, 2],
        ),
        ("ring-flips", vec![6, 0x00, 0x08, 1, 0x00, 0x40, 4]),
        // The same file with `Event` in a region of its own.
        ("own-undamaged", vec![OWN]),
        ("own-area-tail", {
            let mut input = vec![OWN | 3, 0xc1, 0x14];
            input.extend_from_slice(&[0x10; 32]);
            input
        }),
        // The area's region index (byte 37) set to the shared one, sealed.
        ("own-area-index-sealed", vec![0x80 | OWN | 3, 0x00, 0x10, 0]),
        (
            "own-record-flips",
            vec![OWN | 5, 0x10, 0x00, 1, 0x00, 0x30, 7, 0x00, 0x90, 2],
        ),
    ];
    // The committed fixture as it is, and damaged in its area, in a record
    // and by a cut.
    let fixture = committed_fixture()?;
    let area = area_at(&fixture).ok_or(std::io::ErrorKind::InvalidData)?;
    let whole = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut input = vec![7];
        let mut file = fixture.clone();
        change(&mut file);
        input.extend_from_slice(&file);
        input
    };
    seeds.push(("fixture", whole(&|_| {})));
    seeds.push(("fixture-area-flag", whole(&|file| file[area + 6] ^= 1)));
    seeds.push((
        "fixture-chunk-offset",
        whole(&|file| file[area + AREA_CHUNKS + 1] ^= 0x40),
    ));
    seeds.push((
        "fixture-record",
        whole(&|file| {
            let at = word(file, area + AREA_CHUNKS).unwrap_or(0) as usize + 1200;
            file[at] ^= 0x20;
        }),
    ));
    seeds.push((
        "fixture-cut",
        whole(&|file| file.truncate(file.len() - 60_000)),
    ));
    // The same with the flag sealed: a file that says it has a hash chain.
    let mut sealed = whole(&|file| file[area + 6] ^= 1);
    sealed[0] = 0x87;
    seeds.push(("fixture-area-flag-sealed", sealed));
    Ok(seeds)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bytes of the area's fixed part.
    const AREA_FIXED: usize = 40;

    #[test]
    fn the_undamaged_region_file_reads_back() {
        for own in [false, true] {
            the_undamaged_file_reads_back(own);
        }
    }

    fn the_undamaged_file_reads_back(own: bool) {
        assert!(run(&[if own { OWN } else { 0 }]));
        let pristine = undamaged(own);
        let area = events_area(pristine, own).expect("the area");
        // The tail entry is in place.
        assert_eq!(word(pristine, area + AREA_TAIL_RECORDS), Some(PUBLISHED));
        // Three chunks, each offset in place.
        for chunk in 0..3 {
            assert_ne!(word(pristine, area + AREA_CHUNKS + 8 * chunk), Some(0));
        }
        assert_eq!(word(pristine, area + AREA_CHUNKS + 24), Some(0));
        // Sealing the undamaged area changes nothing.
        let mut sealed = pristine.clone();
        reseal(&mut sealed, area);
        assert!(sealed == *pristine);
    }

    #[test]
    fn every_seed_runs_and_the_committed_fixture_reads_back() {
        for (name, input) in seeds().expect("the committed fixture") {
            let whole = run(&input);
            match name {
                // A recovering writer appends to the fixture as it does to
                // any file; the oracle of the undamaged file is not held to
                // a file of other contents, so only the calls' success is.
                "undamaged" | "own-undamaged" | "fixture" => assert!(whole, "{name}"),
                "ring-flips" | "flips" | "overwrite" => {}
                _ => assert!(!whole, "{name} damaged nothing"),
            }
        }
    }

    /// Each word of the area set to values at the edges: every open and
    /// read comes back.
    #[test]
    fn area_words_at_the_edges_end() {
        let len = undamaged(false).len() as u64;
        let mut refused = 0;
        for index in 0..(AREA_LEN / 8) as u8 {
            // The fixed part is reached with its checksum put right, the
            // staged part as it is.
            let control = if usize::from(index) < AREA_FIXED / 8 {
                0x84
            } else {
                4u8
            };
            for value in [0, 4096, len, u64::MAX] {
                let mut input = vec![control, index, 0];
                input.extend_from_slice(&value.to_le_bytes());
                refused += u32::from(!run(&input));
            }
        }
        assert!(refused > 100, "{refused} refused");
    }

    /// A whole file that ends inside its area, with the area to be sealed:
    /// the harness seals nothing and the opens refuse the file. Found by the
    /// target's first run, in the harness.
    #[test]
    fn a_whole_file_that_ends_inside_its_area_is_refused() {
        let fixture = committed_fixture().expect("the committed fixture");
        let area = area_at(&fixture).expect("the area");
        for keep in [0, 4, AREA_CRC, AREA_CRC + 3, AREA_CRC + 4, AREA_LEN] {
            let mut input = vec![0x87];
            input.extend_from_slice(&fixture[..area + keep]);
            assert!(!run(&input), "{keep} bytes of the area");
        }
        // The input that found it: the magic with 30 bytes after it.
        let mut input = vec![0xFF; 1];
        input.extend_from_slice(&[20; 9]);
        input.extend_from_slice(b"VLGR");
        input.extend_from_slice(&[20; 28]);
        input.extend_from_slice(&[63, 41]);
        assert!(!run(&input));
    }

    #[test]
    fn damaged_region_files_are_refused_or_read_soundly() {
        let mut state = 0x0bad_5eed_u64;
        let controls = [
            0u8,
            1,
            2,
            3,
            4,
            5,
            6,
            0x83,
            0x84,
            OWN,
            OWN | 3,
            OWN | 4,
            OWN | 5,
            0x80 | OWN | 3,
        ];
        let mut refused = vec![0usize; controls.len()];
        for (mode, control) in controls.into_iter().enumerate() {
            for len in [2usize, 9, 40, 200] {
                for _ in 0..5 {
                    let mut data = vec![control];
                    for _ in 0..len {
                        state = state
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1);
                        data.push((state >> 56) as u8);
                    }
                    if !run(&data) {
                        refused[mode] += 1;
                    }
                }
            }
        }
        // Each kind of damage reaches something a read depends on.
        assert!(refused.iter().all(|count| *count > 0), "{refused:?}");
    }
}
