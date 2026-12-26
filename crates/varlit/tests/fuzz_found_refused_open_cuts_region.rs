//! A file with a log region that lost its last byte, as a copy cut short
//! does. The last chunk of the region holds published records, so the file is
//! damaged and a writer is refused: but only after it cut the whole chunk off
//! as storage nothing published yet.

use varlit::{VarlitBlock, VarlitFile, varlit_format};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    struct Regioned {
        magic: b"FZFOUND5";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: region;
        blocks: [Reading];
    }
}

#[test]
#[ignore = "BUG: a refused writer open cuts a published chunk of the log region off the file"]
fn a_refused_writer_open_leaves_a_shortened_region_file_as_it_was() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("region.varlit");
    let mut file = VarlitFile::create(Regioned::spec(), &path)?;
    for value in 0..100 {
        file.push(&Reading { value })?;
    }
    file.sync()?;
    file.close()?;
    let whole = std::fs::read(&path)?;
    let short = &whole[..whole.len() - 1];
    std::fs::write(&path, short)?;

    let error = VarlitFile::open(Regioned::spec(), &path)
        .err()
        .expect("a chunk of the region is not whole");
    let left = std::fs::read(&path)?;
    assert_eq!(left.len(), short.len(), "the open refused with: {error}");
    assert!(left == short);

    // With the byte back the file is whole again.
    std::fs::write(&path, &whole)?;
    let mut readings = Vec::<Reading>::new();
    VarlitFile::open(Regioned::spec(), &path)?.decode_blocks_into(&mut readings)?;
    assert_eq!(readings.len(), 100);
    Ok(())
}
