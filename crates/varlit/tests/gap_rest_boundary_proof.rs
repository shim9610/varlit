//! `mark_record_dead` on a writer that keeps no record list (a block that is
//! not resident): the writer proves an offset is a record boundary by
//! framing from the start of the log, and trusts its own appends without a
//! scan. These tests mix the two in the orders that make the proof start
//! late or hold a gap, and require real records to be accepted and interior
//! offsets to be refused without a byte written.

use varlit::{
    BlockResidencyDescriptor, FormatSpec, IndexPolicy, VarlitBlock, VarlitEmpty, VarlitFile,
    varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 11, version = 1, kind = "variable")]
struct Note {
    bytes: Vec<u8>,
}

varlit_format! {
    struct Notes {
        magic: b"BOUNDGAP";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Note];
    }
}

fn spec() -> FormatSpec {
    Notes::spec()
        .with_index_policy(IndexPolicy::BlockOffsetChain.with_open_digest_on_flush(true))
        .with_block_residency(const { &[BlockResidencyDescriptor::new(11, false)] })
}

fn note(n: usize) -> Note {
    Note {
        bytes: vec![n as u8; 5 + n * 37 % 211],
    }
}

/// Writes `count` records of irregular lengths and returns their offsets.
fn write(path: &std::path::Path, count: usize) -> varlit::Result<Vec<u64>> {
    let mut writer = spec().create(path)?;
    let mut offsets = Vec::new();
    for n in 0..count {
        offsets.push(writer.push_info(&note(n))?.record_offset);
    }
    writer.flush()?;
    Ok(offsets)
}

fn open(path: &std::path::Path, lazy: bool) -> varlit::Result<VarlitFile> {
    if lazy {
        VarlitFile::open_lazy(spec(), path)
    } else {
        spec().open(path)
    }
}

/// Offsets inside a record are refused and the file's bytes do not change.
fn refuse_interior(writer: &mut VarlitFile, path: &std::path::Path, record: u64) {
    let before = std::fs::read(path).unwrap();
    for inside in [record + 1, record + 31, record + 33] {
        assert!(
            writer.mark_record_dead(inside).is_err(),
            "offset {inside} inside the record at {record} was accepted"
        );
    }
    assert_eq!(std::fs::read(path).unwrap(), before);
}

/// After a flush and a reopen: exactly `dead` are dead, and every record
/// still decodes to what was written.
fn check(path: &std::path::Path, offsets: &[u64], dead: &[usize]) -> varlit::Result<()> {
    let reader = spec().open_readonly(path)?;
    reader.verify_all()?;
    for (n, &offset) in offsets.iter().enumerate() {
        assert_eq!(reader.record_is_dead(offset)?, dead.contains(&n), "{n}");
        let mut out = Note::empty();
        reader.read_block_at::<Note>(offset, &mut Vec::new(), &mut out)?;
        assert_eq!(out, note(n), "record {n}");
    }
    Ok(())
}

#[test]
fn a_record_older_than_the_writers_first_append_can_still_be_marked() -> varlit::Result<()> {
    for lazy in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("late-start.varlit");
        let mut offsets = write(&path, 64)?;
        let mut writer = open(&path, lazy)?;
        // The writer's first act is an append: what it knows about record
        // boundaries starts there.
        offsets.push(writer.push_info(&note(64))?.record_offset);
        writer.mark_record_dead(offsets[64])?;
        writer.flush()?;

        // An older record, then offsets inside older records.
        writer.mark_record_dead(offsets[20])?;
        refuse_interior(&mut writer, &path, offsets[20]);
        refuse_interior(&mut writer, &path, offsets[40]);
        refuse_interior(&mut writer, &path, offsets[64]);
        // The first record of the log, and the writer's own append again.
        writer.mark_record_dead(offsets[0])?;
        writer.mark_record_dead(offsets[64])?;
        offsets.push(writer.push_info(&note(65))?.record_offset);
        writer.mark_record_dead(offsets[65])?;
        writer.mark_record_dead(offsets[63])?;
        for n in [0, 20, 63, 64, 65] {
            assert!(writer.record_is_dead(offsets[n])?, "{n}");
        }
        assert!(!writer.record_is_dead(offsets[40])?);
        writer.flush()?;
        drop(writer);
        check(&path, &offsets, &[0, 20, 63, 64, 65])?;
    }
    Ok(())
}

#[test]
fn a_record_between_a_proved_prefix_and_the_writers_append_can_still_be_marked()
-> varlit::Result<()> {
    for lazy in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("gap.varlit");
        let mut offsets = write(&path, 64)?;
        let mut writer = open(&path, lazy)?;
        // Prove a short prefix, then append: the append is known to be a
        // record, the records between the prefix and it are not yet.
        writer.mark_record_dead(offsets[10])?;
        offsets.push(writer.push_info(&note(64))?.record_offset);
        writer.mark_record_dead(offsets[64])?;
        writer.flush()?;

        refuse_interior(&mut writer, &path, offsets[30]);
        writer.mark_record_dead(offsets[30])?;
        refuse_interior(&mut writer, &path, offsets[64]);
        writer.mark_record_dead(offsets[64])?;
        // A second append after the gap closed, and a record before it.
        offsets.push(writer.push_info(&note(65))?.record_offset);
        writer.mark_record_dead(offsets[50])?;
        refuse_interior(&mut writer, &path, offsets[65]);
        writer.mark_record_dead(offsets[65])?;
        for n in [10, 30, 50, 64, 65] {
            assert!(writer.record_is_dead(offsets[n])?, "{n}");
        }
        assert!(!writer.record_is_dead(offsets[31])?);
        writer.flush()?;
        drop(writer);
        check(&path, &offsets, &[10, 30, 50, 64, 65])?;
    }
    Ok(())
}
