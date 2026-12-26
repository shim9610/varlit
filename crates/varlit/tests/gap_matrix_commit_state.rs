//! Commit state of a tiled matrix: per-channel bits and their resume signal,
//! the resume signal of a matrix that grew, what a reader counts while a
//! writer has unpublished commits, and a commit of a damaged slot.

use std::path::Path;

use varlit::{
    Error, FormatSpec, MatrixCellStatus, MatrixDimensions, MatrixKey, MatrixResumeSignal,
    varlit_format,
};

varlit_format! {
    pub format Channels {
        magic: b"GAPMCHN1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { scan: u32, ch: u32, }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
            per_channel = [threshold];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis, tile = [2, 2]) {
                value: u64,
            }
        }
    }
}

fn dims(scans: u64, channels: u64) -> MatrixDimensions {
    MatrixDimensions::from_pairs([("scan", scans), ("ch", channels)])
}

fn partial(committed: u64, total: u64) -> MatrixResumeSignal {
    MatrixResumeSignal::Partial { committed, total }
}

/// Sets `channels` and checks the signal on the writer before and after a
/// sync, and on a reader of the published file.
fn channels_give(
    spec: FormatSpec,
    path: &Path,
    count: u64,
    channels: &[u64],
    expected: MatrixResumeSignal,
) -> varlit::Result<()> {
    let mut writer = spec.create_writer_with_dims(path, dims(1, count))?;
    assert_eq!(
        writer.matrix_resume_signal("threshold")?,
        MatrixResumeSignal::Clean
    );
    for &channel in channels {
        writer.set_matrix_channel_committed("threshold", channel, true)?;
    }
    assert_eq!(writer.matrix_resume_signal("threshold")?, expected);
    writer.sync()?;
    assert_eq!(writer.matrix_resume_signal("threshold")?, expected);
    let reader = spec.open_reader(path)?;
    assert_eq!(reader.matrix_resume_signal("threshold")?, expected);
    for channel in 0..count {
        assert_eq!(
            reader.is_matrix_channel_committed("threshold", channel)?,
            channels.contains(&channel),
            "channel {channel}"
        );
    }
    Ok(())
}

#[test]
fn a_per_channel_category_reports_exactly_the_channels_set() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let spec = Channels::spec();
    // A channel count that is not a whole number of bytes.
    channels_give(
        spec,
        &dir.path().join("some13"),
        13,
        &[0, 5, 12],
        partial(3, 13),
    )?;
    let all: Vec<u64> = (0..13).collect();
    channels_give(
        spec,
        &dir.path().join("all13"),
        13,
        &all,
        MatrixResumeSignal::Clean,
    )?;
    channels_give(
        spec,
        &dir.path().join("all16"),
        16,
        &(0..16).collect::<Vec<_>>(),
        MatrixResumeSignal::Clean,
    )?;
    channels_give(spec, &dir.path().join("last16"), 16, &[15], partial(1, 16))?;
    Ok(())
}

/// More channels than one page of bits holds, the count not a whole number
/// of bytes: the bits of every page count, and the last byte's unused bits
/// do not.
#[test]
fn a_per_channel_category_wider_than_a_page_of_bits_counts_every_page() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let spec = Channels::spec();
    let count = 2051u64;
    let some: Vec<u64> = [0, 7, 8, 2047, 2048, 2049, 2050]
        .into_iter()
        .chain((100..1900).step_by(13))
        .collect();
    channels_give(
        spec,
        &dir.path().join("some"),
        count,
        &some,
        partial(some.len() as u64, count),
    )?;
    channels_give(
        spec,
        &dir.path().join("all"),
        count,
        &(0..count).collect::<Vec<_>>(),
        MatrixResumeSignal::Clean,
    )?;
    channels_give(
        spec,
        &dir.path().join("all_but_last"),
        count,
        &(0..count - 1).collect::<Vec<_>>(),
        partial(count - 1, count),
    )?;
    Ok(())
}

/// Where `needle` lies in `bytes`; it must lie there once.
fn only_position(bytes: &[u8], needle: &[u8]) -> usize {
    let mut found = bytes
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(at, _)| at);
    let at = found.next().expect("the bytes are in the file");
    assert!(found.next().is_none(), "the bytes are in the file twice");
    at
}

/// A bit set past the last channel (damage: the library never sets one) is
/// not counted as a channel.
#[test]
fn a_bit_past_the_last_channel_is_not_counted() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stray");
    let spec = Channels::spec();
    // 45 channels: five whole bytes and five bits of a sixth.
    let pattern = [0xA5u8, 0x3C, 0x96, 0x5A, 0xC3, 0x15];
    let set: Vec<u64> = (0..45u64)
        .filter(|channel| pattern[(channel / 8) as usize] & (1 << (channel % 8)) != 0)
        .collect();
    {
        let mut writer = spec.create_writer_with_dims(&path, dims(1, 45))?;
        for &channel in &set {
            writer.set_matrix_channel_committed("threshold", channel, true)?;
        }
        writer.sync()?;
        writer.checkpoint()?;
    }
    let mut bytes = std::fs::read(&path)?;
    let mut needle = pattern.to_vec();
    needle.extend_from_slice(&[0; 8]);
    // The page in place, and the copy the emptied ring still holds.
    let places: Vec<usize> = bytes
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle.as_slice())
        .map(|(at, _)| at)
        .collect();
    assert!(!places.is_empty(), "the bitmap is not in the file");
    for at in places {
        bytes[at + 5] |= 0b1110_0000;
    }
    std::fs::write(&path, &bytes)?;

    let expected = partial(set.len() as u64, 45);
    let reader = spec.open_reader(&path)?;
    assert_eq!(reader.matrix_resume_signal("threshold")?, expected);
    drop(reader);
    let mut writer = spec.open_writer(&path)?;
    assert_eq!(writer.matrix_resume_signal("threshold")?, expected);
    // With every channel set the category is complete, stray bits or not.
    for channel in 0..45 {
        writer.set_matrix_channel_committed("threshold", channel, true)?;
    }
    assert_eq!(
        writer.matrix_resume_signal("threshold")?,
        MatrixResumeSignal::Clean
    );
    Ok(())
}

#[test]
fn clearing_a_channel_clears_that_channel_only() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("clear");
    let spec = Channels::spec();
    let shows = |read: &dyn Fn(u64) -> varlit::Result<bool>, set: &[u64]| -> varlit::Result<()> {
        for channel in 0..20 {
            assert_eq!(read(channel)?, set.contains(&channel), "channel {channel}");
        }
        Ok(())
    };
    {
        let mut writer = spec.create_writer_with_dims(&path, dims(1, 20))?;
        for channel in [3, 4, 5, 8, 15, 16] {
            writer.set_matrix_channel_committed("threshold", channel, true)?;
        }
        // Cleared in the transaction that set it.
        writer.set_matrix_channel_committed("threshold", 4, false)?;
        // Clearing a channel that is not set changes nothing.
        writer.set_matrix_channel_committed("threshold", 9, false)?;
        shows(
            &|channel| writer.is_matrix_channel_committed("threshold", channel),
            &[3, 5, 8, 15, 16],
        )?;
        writer.sync()?;
        // Cleared after it was published.
        writer.set_matrix_channel_committed("threshold", 15, false)?;
        let reader = spec.open_reader(&path)?;
        shows(
            &|channel| reader.is_matrix_channel_committed("threshold", channel),
            &[3, 5, 8, 15, 16],
        )?;
        writer.sync()?;
        assert_eq!(writer.matrix_resume_signal("threshold")?, partial(4, 20));
    }
    let reader = spec.open_reader(&path)?;
    shows(
        &|channel| reader.is_matrix_channel_committed("threshold", channel),
        &[3, 5, 8, 16],
    )?;
    assert_eq!(reader.matrix_resume_signal("threshold")?, partial(4, 20));
    drop(reader);
    let mut writer = spec.open_writer(&path)?;
    for channel in [3, 5, 8, 16] {
        writer.set_matrix_channel_committed("threshold", channel, false)?;
    }
    writer.sync()?;
    assert_eq!(
        writer.matrix_resume_signal("threshold")?,
        MatrixResumeSignal::Clean
    );
    shows(
        &|channel| writer.is_matrix_channel_committed("threshold", channel),
        &[],
    )?;
    assert!(matches!(
        writer.set_matrix_channel_committed("threshold", 20, false),
        Err(Error::MatrixCommitMissing(_))
    ));
    Ok(())
}

fn put(writer: &mut varlit::VarlitWriter, key: MatrixKey, value: u64) -> varlit::Result<()> {
    writer.write_matrix_cell(key, &Cell { value })?;
    writer.commit_matrix_cell::<Cell>(key)
}

/// The total of a grown matrix counts the rows it grew to: a grown matrix
/// whose first rows are all committed is not reported complete.
#[test]
fn the_resume_signal_of_a_grown_matrix_counts_the_rows_added() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grown");
    let spec = Channels::spec().with_growing_matrix_dimension("scan", 4);
    let cols = 6u64;
    let mut writer = spec.create_writer_with_dims(&path, dims(4, cols))?;
    for row in 0..4 {
        for col in 0..cols {
            put(&mut writer, MatrixKey::new(row, col), row * 10 + col)?;
        }
    }
    writer.sync()?;
    assert_eq!(
        writer.matrix_resume_signal("analysis")?,
        MatrixResumeSignal::Clean,
        "every cell of the declared extent is committed"
    );

    // Three cells of row 9: rows 4..10 exist now, most of them empty.
    for col in 0..3 {
        put(&mut writer, MatrixKey::new(9, col), 90 + col)?;
    }
    let grown = writer.matrix_resume_signal("analysis")?;
    let MatrixResumeSignal::Partial { committed, total } = grown else {
        panic!("a partly committed grown matrix reads {grown:?}");
    };
    assert_eq!(committed, 4 * cols + 3);
    // Row 9 lies in the tile of rows 8 and 9.
    assert_eq!(total, 10 * cols);
    writer.sync()?;
    assert_eq!(writer.matrix_resume_signal("analysis")?, grown);
    let reader = spec.open_reader(&path)?;
    assert_eq!(reader.matrix_resume_signal("analysis")?, grown);
    drop(reader);

    // Every row up to the last one written, committed: complete again.
    for row in 4..10 {
        for col in 0..cols {
            put(&mut writer, MatrixKey::new(row, col), row * 10 + col)?;
        }
    }
    writer.sync()?;
    assert_eq!(
        writer.matrix_resume_signal("analysis")?,
        MatrixResumeSignal::Clean
    );
    drop(writer);
    let reader = spec.open_reader(&path)?;
    assert_eq!(
        reader.matrix_resume_signal("analysis")?,
        MatrixResumeSignal::Clean
    );
    let mut cell = Cell { value: 0 };
    reader.read_matrix_cell(MatrixKey::new(9, 2), &mut cell)?;
    assert_eq!(cell.value, 92);
    Ok(())
}

/// Commits a writer made in a tile it has not published yet are not counted
/// by a reader, whose signal stays that of its snapshot until it follows
/// the publication.
#[test]
fn a_reader_does_not_count_commits_of_an_unpublished_tile() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("unpublished");
    let spec = Channels::spec();
    let mut writer = spec.create_writer_with_dims(&path, dims(8, 8))?;
    put(&mut writer, MatrixKey::new(0, 0), 1)?;
    put(&mut writer, MatrixKey::new(0, 1), 2)?;
    writer.sync()?;
    let mut reader = spec.open_reader(&path)?;
    let before = partial(2, 64);
    assert_eq!(reader.matrix_resume_signal("analysis")?, before);

    // Tiles never written before, and one more cell of the published tile.
    for (row, col) in [(6, 6), (6, 7), (7, 6), (3, 4)] {
        put(&mut writer, MatrixKey::new(row, col), 100 + row * 8 + col)?;
    }
    put(&mut writer, MatrixKey::new(1, 0), 3)?;
    assert_eq!(writer.matrix_resume_signal("analysis")?, partial(7, 64));
    assert_eq!(reader.matrix_resume_signal("analysis")?, before);
    for (row, col) in [(6, 6), (3, 4), (1, 0)] {
        assert_eq!(
            reader.matrix_cell_status::<Cell>(MatrixKey::new(row, col))?,
            MatrixCellStatus::NotCommitted,
            "({row}, {col})"
        );
    }
    reader.verify_matrix_metadata()?;
    // A reader opened now sees the published generation, not the open one.
    let late = spec.open_reader(&path)?;
    assert_eq!(late.matrix_resume_signal("analysis")?, before);

    writer.sync()?;
    assert_eq!(reader.matrix_resume_signal("analysis")?, before);
    reader.follow()?;
    assert_eq!(reader.matrix_resume_signal("analysis")?, partial(7, 64));
    let mut cell = Cell { value: 0 };
    reader.read_matrix_cell(MatrixKey::new(7, 6), &mut cell)?;
    assert_eq!(cell.value, 100 + 7 * 8 + 6);
    Ok(())
}

/// A commit of a cell whose stored bytes no longer match their checksum is
/// refused as a checksum mismatch, the cell stays uncommitted and its bytes
/// stay what they were; a cell never written is told apart from it.
#[test]
fn a_commit_of_a_damaged_slot_is_a_checksum_mismatch_and_commits_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("damaged");
    let spec = Channels::spec();
    let key = MatrixKey::new(2, 3);
    let value = 0x5AC3_96A5_1122_7E0Du64;
    {
        let mut writer = spec.create_writer_with_dims(&path, dims(8, 8))?;
        writer.write_matrix_cell(key, &Cell { value })?;
        // A neighbour in the same tile, committed, to stay as it is.
        put(&mut writer, MatrixKey::new(2, 2), 22)?;
        writer.sync()?;
        writer.checkpoint()?;
    }
    let mut bytes = std::fs::read(&path)?;
    let at = only_position(&bytes, &value.to_le_bytes());
    bytes[at + 3] ^= 0x40;
    std::fs::write(&path, &bytes)?;
    let slot = bytes[at..at + 12].to_vec();

    let mut writer = spec.open_writer(&path)?;
    match writer.commit_matrix_cell::<Cell>(key) {
        Err(Error::MatrixChecksumMismatch {
            offset,
            expected,
            actual,
        }) => {
            assert_eq!(offset, at as u64);
            // The stored checksum is still the one of the value written.
            assert_eq!(expected.to_le_bytes(), slot[8..12]);
            assert_ne!(actual, expected);
        }
        other => panic!("a damaged slot was committed or misreported: {other:?}"),
    }
    // A cell of a written tile that was never written is not damage.
    assert!(matches!(
        writer.commit_matrix_cell::<Cell>(MatrixKey::new(3, 3)),
        Err(Error::MatrixCellNotWritten)
    ));
    // Nor is a cell of a tile that does not exist.
    assert!(matches!(
        writer.commit_matrix_cell::<Cell>(MatrixKey::new(7, 7)),
        Err(Error::MatrixCellNotWritten)
    ));
    assert_eq!(
        writer.matrix_cell_status::<Cell>(key)?,
        MatrixCellStatus::NotCommitted
    );
    assert_eq!(writer.matrix_resume_signal("analysis")?, partial(1, 64));
    writer.sync()?;
    writer.checkpoint()?;
    drop(writer);
    let after = std::fs::read(&path)?;
    assert_eq!(
        &after[at..at + 12],
        &slot[..],
        "the refusal changed the slot"
    );
    let reader = spec.open_reader(&path)?;
    assert_eq!(reader.matrix_resume_signal("analysis")?, partial(1, 64));
    let mut cell = Cell { value: 0 };
    reader.read_matrix_cell(MatrixKey::new(2, 2), &mut cell)?;
    assert_eq!(cell.value, 22);
    Ok(())
}
