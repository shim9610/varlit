//! What an open holds a log region's chunk offsets to (`log_storage:
//! region`, experimental): a chunk may not share a byte with the storage
//! the handle knows the place of when it attaches the region. The metadata
//! record was checked before; the write-ahead ring's records, a matrix
//! block's tiles and the keyed storage block in use are checked here.
//!
//! The files are created by this build and one word is edited: chunk 0's
//! offset, which is in place in the metadata record from create on.

use varlit::{Error, varlit_format};

#[path = "support/log_region_fixture.rs"]
mod fixture;
use fixture::RegionFixture;

varlit_format! {
    pub format KeyedLedger {
        magic: b"LOGRGBND";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        log_storage: region;
        blocks {
            variable Balance(id = 1, key = [account]) {
                account: u64,
                note: Vec<u8>,
            }
            variable Event(id = 2) {
                step: u64,
                what: Vec<u8>,
            }
        }
    }
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

fn find(bytes: &[u8], magic: &[u8; 4]) -> usize {
    bytes
        .windows(4)
        .position(|window| window == magic)
        .unwrap_or_else(|| panic!("no {magic:?} in the file"))
}

/// Where chunk 0's offset is kept: 80 bytes into the log region area.
fn chunk0_at(bytes: &[u8]) -> usize {
    find(bytes, b"VLGR") + 80
}

fn overlap<T>(result: varlit::Result<T>) -> bool {
    matches!(
        result,
        Err(Error::InvalidCanonicalEncoding(
            "log region chunk overlaps other storage"
        ))
    )
}

/// Writes `bytes` with chunk 0's offset set to `chunk0`.
fn with_chunk0(path: &std::path::Path, bytes: &[u8], chunk0: u64) -> varlit::Result<()> {
    let mut edited = bytes.to_vec();
    let at = chunk0_at(bytes);
    edited[at..at + 8].copy_from_slice(&chunk0.to_le_bytes());
    Ok(std::fs::write(path, edited)?)
}

/// A chunk offset that points into the ring's record, or into a matrix
/// block's tiles, is refused by a reader and by a writer.
#[test]
fn a_chunk_inside_the_ring_or_a_tile_region_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("matrix");
    let spec = RegionFixture::spec();
    drop(spec.create_writer_with_dims(&path, fixture::dims())?);
    let pristine = std::fs::read(&path)?;
    let chunk0 = word(&pristine, chunk0_at(&pristine));
    let ring = find(&pristine, b"VRNG") as u64;
    assert!(ring < chunk0);

    // The ring's header slots, its frames, and its last bytes.
    for inside in [ring, ring + 4096, chunk0 - 4096] {
        with_chunk0(&path, &pristine, inside)?;
        assert!(overlap(spec.open_reader(&path)), "chunk 0 at {inside}");
        assert!(overlap(spec.open_writer(&path)), "chunk 0 at {inside}");
    }

    // The first block's tiles: the payload offset its region entry names.
    let meta = find(&pristine, b"VMTA");
    let tiles = word(&pristine, meta + 80 + (24 + 16 * 16 + 8) + 32);
    assert!(tiles > ring && tiles != chunk0);
    with_chunk0(&path, &pristine, tiles)?;
    assert!(overlap(spec.open_reader(&path)));
    assert!(overlap(spec.open_writer(&path)));

    // The file as it was created opens.
    std::fs::write(&path, &pristine)?;
    spec.open_reader(&path)?;
    spec.open_writer(&path)?;
    Ok(())
}

/// The same for a file whose region is published through keyed storage's
/// ring, and for the keyed storage block pages are carved from.
#[test]
fn a_chunk_inside_keyed_storage_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("keyed");
    let spec = KeyedLedger::spec();
    {
        let mut writer = spec.create_writer(&path)?;
        // A key, so that keyed storage holds a block of pages.
        writer.put_keyed(&Balance {
            account: 1,
            note: vec![7; 100],
        })?;
        writer.sync()?;
    }
    let pristine = std::fs::read(&path)?;
    let chunk0 = word(&pristine, chunk0_at(&pristine));
    let ring = find(&pristine, b"VRNG") as u64;
    assert!(ring < chunk0);
    for inside in [ring, ring + 4096] {
        with_chunk0(&path, &pristine, inside)?;
        assert!(overlap(spec.open_reader(&path)), "chunk 0 at {inside}");
        assert!(overlap(spec.open_writer(&path)), "chunk 0 at {inside}");
    }

    // The block pages are carved from is the last record of the file: 16
    // pages from the first page boundary in a payload that is 4095 bytes
    // longer. Its place is in the ring, not yet in the metadata record, so
    // it is the handle's own state that names it.
    let block = (pristine.len() as u64 - (16 * 4096 + 4095)).next_multiple_of(4096);
    assert!(block > chunk0 + 65_536);
    for inside in [block, block - 4096, block + 16] {
        with_chunk0(&path, &pristine, inside)?;
        assert!(overlap(spec.open_reader(&path)), "chunk 0 at {inside}");
        assert!(overlap(spec.open_writer(&path)), "chunk 0 at {inside}");
    }

    std::fs::write(&path, &pristine)?;
    spec.open_reader(&path)?;
    spec.open_writer(&path)?;
    Ok(())
}
