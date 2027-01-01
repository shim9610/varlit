//! A writer open that is refused after it marked the file as open: the
//! handle it drops marks a clean release, and the crash of the writer before
//! it is no longer on record.

use varlit::{VarlitBlock, VarlitFile, varlit_format};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    struct Watched {
        magic: b"FZFOUND3";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: linear;
        commit: transaction_marker(explicit);
        liveness: footer_flags;
        blocks: [Reading];
    }
}

/// The file of a writer that died after a commit, and where the version of
/// its published end block is.
fn crashed(dir: &tempfile::TempDir) -> varlit::Result<(Vec<u8>, usize)> {
    let path = dir.path().join("live.varlit");
    let mut file = VarlitFile::create(Watched::spec(), &path)?;
    file.push(&Reading { value: 1 })?;
    file.commit_durable()?;
    let bytes = std::fs::read(&path)?;
    let block = bytes
        .windows(4)
        .position(|window| window == b"VPUB")
        .expect("a marker policy publishes its end");
    Ok((bytes, block + 8))
}

#[test]
fn a_refused_writer_open_keeps_the_record_of_a_crash() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (mut bytes, version) = crashed(&dir)?;
    let path = dir.path().join("crashed.varlit");

    // The undamaged file tells of the crash.
    std::fs::write(&path, &bytes)?;
    assert!(VarlitFile::open(Watched::spec(), &path)?.opened_after_crash());

    // A published end block of another version refuses the writer.
    let written = std::mem::replace(&mut bytes[version], 0xff);
    std::fs::write(&path, &bytes)?;
    assert!(VarlitFile::open(Watched::spec(), &path).is_err());

    // With that byte put right, the crash is still the last thing that
    // happened to the file.
    let mut left = std::fs::read(&path)?;
    left[version] = written;
    std::fs::write(&path, &left)?;
    assert!(
        VarlitFile::open(Watched::spec(), &path)?.opened_after_crash(),
        "the refused open cleared the mark of the crash"
    );
    Ok(())
}

/// The other way round: a refused open of a file its writer closed does not
/// make the file look crashed.
#[test]
fn a_refused_writer_open_of_a_closed_file_leaves_it_closed() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (bytes, version) = crashed(&dir)?;
    let path = dir.path().join("closed.varlit");
    std::fs::write(&path, &bytes)?;
    VarlitFile::open(Watched::spec(), &path)?.close()?;

    let closed = std::fs::read(&path)?;
    let mut damaged = closed.clone();
    damaged[version] = 0xff;
    std::fs::write(&path, &damaged)?;
    assert!(VarlitFile::open(Watched::spec(), &path).is_err());
    assert!(std::fs::read(&path)? == damaged, "the refused open wrote");

    std::fs::write(&path, &closed)?;
    assert!(!VarlitFile::open(Watched::spec(), &path)?.opened_after_crash());
    Ok(())
}
