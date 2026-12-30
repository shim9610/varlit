//! A commit marker names what it commits by offset, count and checksum. A
//! rewritten generation has other offsets and other bytes, so its markers are
//! built again: the file opens on every route, a writer goes on committing in
//! it, and a transaction torn after the rewrite is cut like any other.

use std::path::Path;

use varlit::{Error, FormatSpec, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    tag: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "fixed")]
struct Total {
    value: u64,
}

varlit_format! {
    struct Single {
        magic: b"MARKRWR1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        index: [scan_on_open, block_offset_chain];
        liveness: footer_flags;
        commit: transaction_marker(explicit, single_barrier);
        blocks: [Note, Total];
    }
}

varlit_format! {
    struct Plain {
        magic: b"MARKRWR2";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        index: [scan_on_open, block_offset_chain];
        liveness: footer_flags;
        commit: transaction_marker(explicit);
        blocks: [Note, Total];
    }
}

fn note(tag: u64, len: usize) -> Note {
    Note {
        tag,
        body: vec![tag as u8; len],
    }
}

/// The payload lengths of the notes a file has, by tag, oldest first.
fn notes(file: &VarlitFile) -> varlit::Result<Vec<(u64, usize)>> {
    file.verify_all()?;
    let (mut scratch, mut out, mut notes) = (Vec::new(), note(0, 0), Vec::new());
    for entry in file.block_chain(Note::ID)? {
        file.decode_block_into(&entry?, &mut scratch, &mut out)?;
        notes.push((out.tag, out.body.len()));
    }
    notes.reverse();
    Ok(notes)
}

fn rewritten(spec: FormatSpec) -> varlit::Result<()> {
    // Shorter and longer than the record replaced, so a marker kept as it was
    // names an end past the file or inside a record.
    for (name, len, pending) in [
        ("shorter", 10, false),
        ("longer", 9000, false),
        ("shorter-pending", 10, true),
        ("longer-pending", 9000, true),
    ] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(name);
        let mut file = VarlitFile::create(spec, &path)?;
        for tag in 0..3 {
            file.push(&note(tag, 3000))?;
            file.push(&Total { value: tag })?;
            file.commit_durable()?;
        }
        let mut expected = vec![(0, 3000), (1, len), (2, 3000)];
        if pending {
            file.push(&note(3, 3000))?;
            expected.push((3, 3000));
        }
        file.replace_block(1, &note(1, len))?;
        assert_eq!(notes(&file)?, expected, "{name}: the writer itself");
        if !pending {
            let reader = VarlitFile::open_readonly(spec, &path)?;
            assert_eq!(notes(&reader)?, expected, "{name}: a reader");
        }
        // The writer commits on, what was pending included.
        file.push(&note(4, 100))?;
        file.commit_durable()?;
        expected.push((4, 100));
        assert_eq!(
            notes(&VarlitFile::open_readonly(spec, &path)?)?,
            expected,
            "{name}: after the next commit"
        );
        let oldest = file.block_chain(Note::ID)?.last().expect("a note")?;
        file.mark_record_dead(oldest.record_offset())?;
        file.defragment()?;
        expected.remove(0);
        assert_eq!(
            notes(&VarlitFile::open_readonly(spec, &path)?)?,
            expected,
            "{name}: after a defragment"
        );
        // A transaction no barrier covered, torn: nothing but it goes.
        let torn = file.push_info(&note(5, 3000))?.payload_offset;
        file.commit()?;
        drop(file);
        damage(&path, torn + 100)?;
        assert_eq!(
            notes(&VarlitFile::open(spec, &path)?)?,
            expected,
            "{name}: a torn transaction"
        );
    }
    Ok(())
}

#[test]
fn a_rewrite_keeps_single_barrier_commits() -> varlit::Result<()> {
    rewritten(Single::spec())
}

#[test]
fn a_rewrite_keeps_plain_commits() -> varlit::Result<()> {
    rewritten(Plain::spec())
}

fn damage(path: &Path, at: u64) -> varlit::Result<()> {
    let mut bytes = std::fs::read(path)?;
    let at = usize::try_from(at).expect("fits");
    bytes[at..at + 64].iter_mut().for_each(|byte| *byte ^= 0xFF);
    std::fs::write(path, bytes)?;
    Ok(())
}

/// A single-barrier marker checks the records it commits, so one of them
/// written again in place would take the transaction back.
#[test]
fn a_single_barrier_file_is_not_written_in_place() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("in-place");
    let mut file = VarlitFile::create(Single::spec(), &path)?;
    file.push(&Total { value: 1 })?;
    file.commit_durable()?;
    let before = std::fs::read(&path)?;
    assert!(matches!(
        file.replace_fixed(0, &Total { value: 2 }),
        Err(Error::InvalidFormatSpec(_))
    ));
    assert_eq!(std::fs::read(&path)?, before);
    // `replace` takes the route the format has.
    file.replace(0, &Total { value: 2 })?;
    drop(file);
    let file = VarlitFile::open_readonly(Single::spec(), &path)?;
    file.verify_all()?;
    assert_eq!(file.block_chain(Total::ID)?.count(), 1);
    Ok(())
}
