//! The frames of a publication are chained, so frames two writers left
//! are never adopted as one publication (issue #111).
//!
//! A publication of several frames crashes at its barrier, and the crash
//! keeps its commit frame and loses an earlier frame: the writer that opens
//! the file finds no whole publication, and nothing is rejected or retired.
//! That writer starts the same generation again, writes frames of the same
//! lengths at the same ring offsets, and stops before its commit frame. A
//! ring whose frames are each checked alone (header versions 1 and 2) then
//! holds a first frame of one writer followed by the commit frame of the
//! other, and a recovery adopts them. In a ring this build creates (header
//! version 4) the first frame of a generation holds the session number of
//! its writer and each later frame's check covers the stored check of the
//! frame before it, and the recovery adopts nothing.
//!
//! These tests build those files on disk from the bytes real publications
//! wrote: a publication here stages every range through the ring and
//! writes nothing else, so the file a crash leaves is the file before it
//! with some of the publication's frames in the ring.

#[path = "support/ring_frames.rs"]
mod ring_frames;

use std::path::{Path, PathBuf};

use ring_frames::{FRAME_COMMIT, FRAME_INDEX, Frame, Ring, VERSION_DIGESTED};
use varlit::{FormatSpec, MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

/// The smallest ring: frames of at most 16 KiB, a publication of at most
/// 32 KiB in the ring.
const RING_BYTES: usize = 69_632;

/// 24 cells of 1000 bytes: a publication of all of them is a frame of 16
/// cells and a commit frame of 8.
mod wide {
    use super::*;
    varlit_format! {
        pub format Wide {
            magic: b"CHAINWID";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            ring_bytes: 69_632;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [4, 1]) {
                    bytes: [u8; 1000],
                }
            }
        }
    }
    pub const CELLS: u64 = 24;
    pub fn cell(value: u8) -> Field {
        Field {
            bytes: [value; 1000],
        }
    }
    pub fn value(field: &Field) -> u8 {
        assert!(field.bytes.iter().all(|byte| *byte == field.bytes[0]));
        field.bytes[0]
    }
}

/// 3 cells of 9000 bytes: a publication of all of them is three frames,
/// one cell each.
mod tall {
    use super::*;
    varlit_format! {
        pub format Tall {
            magic: b"CHAINTAL";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            ring_bytes: 69_632;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [1, 1]) {
                    bytes: [u8; 9000],
                }
            }
        }
    }
    pub const CELLS: u64 = 3;
    pub fn cell(value: u8) -> Field {
        Field {
            bytes: [value; 9000],
        }
    }
    pub fn value(field: &Field) -> u8 {
        assert!(field.bytes.iter().all(|byte| *byte == field.bytes[0]));
        field.bytes[0]
    }
}

/// One matrix format of these tests: how to write and read all its cells.
struct Grid<T> {
    spec: FormatSpec,
    cells: u64,
    cell: fn(u8) -> T,
    value: fn(&T) -> u8,
}

impl<T: varlit::VarlitMatrixBlock + VarlitEmpty> Grid<T> {
    fn dims(&self) -> MatrixDimensions {
        MatrixDimensions::from_pairs([("cell", self.cells), ("one", 1)])
    }

    /// Puts `value` in every cell and publishes.
    fn publish(&self, writer: &mut varlit::VarlitWriter, value: u8) -> varlit::Result<()> {
        for cell in 0..self.cells {
            writer.put_matrix_cell(MatrixKey::new(cell, 0), &(self.cell)(value))?;
        }
        writer.sync().map(|_| ())
    }

    /// What a reader of the file shows in every cell.
    fn read(&self, path: &Path) -> varlit::Result<Vec<u8>> {
        let reader = self.spec.open_reader(path)?;
        let mut out = T::empty();
        (0..self.cells)
            .map(|cell| {
                reader.read_matrix_cell(MatrixKey::new(cell, 0), &mut out)?;
                Ok((self.value)(&out))
            })
            .collect()
    }

    /// What the writer that opens the file shows in every cell.
    fn recovered(&self, path: &Path) -> varlit::Result<Vec<u8>> {
        let writer = self.spec.open_writer(path)?;
        let mut out = T::empty();
        (0..self.cells)
            .map(|cell| {
                writer.read_matrix_cell(MatrixKey::new(cell, 0), &mut out)?;
                Ok((self.value)(&out))
            })
            .collect()
    }
}

/// A file with one publication (every cell `1`), and the frames two writers
/// wrote when each published the next generation over a copy of it: `2` in
/// every cell and `3` in every cell.
struct Built {
    dir: tempfile::TempDir,
    before: Vec<u8>,
    ring: Ring,
    /// The file after each writer's publication, and its frames.
    wrote: [(Vec<u8>, Vec<Frame>); 2],
}

impl Built {
    fn new<T: varlit::VarlitMatrixBlock + VarlitEmpty>(grid: &Grid<T>) -> varlit::Result<Self> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("before");
        let mut writer = grid.spec.create_writer_with_dims(&first, grid.dims())?;
        grid.publish(&mut writer, 1)?;
        drop(writer);
        let before = std::fs::read(&first)?;
        let ring = Ring::find(&before, RING_BYTES);
        let header = ring.header(&before);
        let wrote = [2u8, 3].map(|value| {
            let path = dir.path().join(format!("writer-{value}"));
            std::fs::write(&path, &before).unwrap();
            let mut writer = grid.spec.open_writer(&path).unwrap();
            grid.publish(&mut writer, value).unwrap();
            let after = std::fs::read(&path).unwrap();
            drop(writer);
            // The publication staged every range through the ring: the
            // file a crash at its barrier leaves is `before` with some of
            // its frames.
            assert_eq!(after.len(), before.len());
            let ring_bytes = ring.base..ring.base + RING_BYTES;
            assert!(
                (0..after.len()).all(|at| ring_bytes.contains(&at) || after[at] == before[at]),
                "the publication wrote outside the ring"
            );
            assert_eq!(ring.header(&after).published, header.published + 1);
            let frames = ring.frames(&after, header.head, header.published + 1);
            assert!(frames.len() >= 2, "{frames:?}");
            assert_eq!(frames.last().unwrap().flags, FRAME_COMMIT);
            assert!(frames.iter().all(|frame| frame.flags & FRAME_INDEX == 0));
            (after, frames)
        });
        // Both writers wrote frames of the same lengths at the same places,
        // and each drew its own session number, which the first frame of
        // its generation holds in the four bytes before its CRC32. Cells
        // end in their own CRC32, which leaves a frame's CRC32 the same
        // whatever the cells hold: the session numbers are all that tells
        // the checksums of the two writers' frames apart.
        assert_eq!(wrote[0].1, wrote[1].1);
        let session = |(file, frames): &(Vec<u8>, Vec<Frame>)| {
            let first = frames[0].bytes(file);
            first[first.len() - 8..first.len() - 4].to_vec()
        };
        assert_ne!(session(&wrote[0]), session(&wrote[1]));
        for index in 0..wrote[0].1.len() {
            let stored = |(file, frames): &(Vec<u8>, Vec<Frame>)| frames[index].stored_crc(file);
            assert_ne!(stored(&wrote[0]), stored(&wrote[1]), "frame {index}");
        }
        Ok(Self {
            dir,
            before,
            ring,
            wrote,
        })
    }

    fn frames(&self) -> usize {
        self.wrote[0].1.len()
    }

    /// The file a crash leaves: the file before the publication, with
    /// frame `index` of the generation taken from writer `from[index]`
    /// (`0` or `1`), or lost (`None`).
    fn crashed(&self, name: &str, from: &[Option<usize>]) -> PathBuf {
        assert_eq!(from.len(), self.frames());
        let mut file = self.before.clone();
        for (index, writer) in from.iter().enumerate() {
            if let Some(writer) = writer {
                let (after, frames) = &self.wrote[*writer];
                let frame = &frames[index];
                file[frame.at..frame.at + frame.len].copy_from_slice(frame.bytes(after));
            }
        }
        let path = self.dir.path().join(name);
        std::fs::write(&path, file).unwrap();
        path
    }
}

fn wide() -> Grid<wide::Field> {
    Grid {
        spec: wide::Wide::spec(),
        cells: wide::CELLS,
        cell: wide::cell,
        value: wide::value,
    }
}

fn tall() -> Grid<tall::Field> {
    Grid {
        spec: tall::Tall::spec(),
        cells: tall::CELLS,
        cell: tall::cell,
        value: tall::value,
    }
}

/// Every header a ring created by this build has says version 4, which a
/// build that knows versions 1 and 2, or 1 to 3, does not believe, and the
/// frames of a publication are chained: the first stores the check of its
/// own bytes, each later one the check of the stored check before it and
/// its bytes. A check is the CRC32 of the link, the frame's header and the
/// XXH3-64 digest of the rest of its bytes, not a CRC32 of the bytes.
#[test]
fn a_new_ring_has_version_4_and_chained_frames() -> varlit::Result<()> {
    assert_eq!(
        ring_frames::xxh3_64(b"Nobody inspects the spammish repetition"),
        0x6cb0_0603_b5cc_47e9
    );
    // The published XXH3-64 of each length class, as the reference gives it.
    let data =
        |len: usize| -> Vec<u8> { (0..len).map(|i| ((i * 7 + i / 3) % 256) as u8).collect() };
    for (len, expected) in [
        (0, 0x2d06_8005_38d3_94c2_u64),
        (3, 0xc348_9259_e968_ad9e),
        (8, 0xc415_e61f_8160_03ba),
        (16, 0xf6e9_6501_281c_d404),
        (128, 0xb1c4_33b9_09dd_f6eb),
        (240, 0xabda_dace_7ba8_b767),
        (241, 0x6c7e_7a4e_2ec8_7edf),
        (1024, 0x9610_5219_1578_c2b5),
        (1025, 0x86b1_0c7d_1f78_d725),
        (65548, 0x7818_1914_5a52_e6a9),
    ] {
        assert_eq!(ring_frames::xxh3_64(&data(len)), expected, "{len} bytes");
    }
    for built in [Built::new(&wide())?, Built::new(&tall())?] {
        for file in [&built.before, &built.wrote[0].0, &built.wrote[1].0] {
            let slots = built.ring.slots(file);
            assert!(!slots.is_empty());
            assert!(slots.iter().all(|slot| slot.version == VERSION_DIGESTED));
            assert!(!built.ring.believed_by_0_13(file));
            assert!(!built.ring.believed_up_to(file, 3));
        }
        for (file, frames) in &built.wrote {
            assert_eq!(frames[0].stored_crc(file), frames[0].check_v4(file, None));
            assert_ne!(frames[0].stored_crc(file), frames[0].crc_alone(file));
            for pair in frames.windows(2) {
                let link = pair[0].stored_crc(file);
                assert_eq!(pair[1].stored_crc(file), pair[1].check_v4(file, Some(link)));
                assert_ne!(pair[1].stored_crc(file), pair[1].check_v4(file, None));
                assert_ne!(pair[1].stored_crc(file), pair[1].crc_after(file, link));
            }
        }
    }
    Ok(())
}

/// What makes the files of these tests the files a crash leaves: with
/// every frame of one writer's publication in the ring and the header of
/// the publication before, a reader shows the publication before and the
/// writer that opens the file adopts the publication whole.
#[test]
fn a_publication_whose_frames_all_arrived_is_adopted() -> varlit::Result<()> {
    let grid = wide();
    let built = Built::new(&grid)?;
    for writer in [0usize, 1] {
        let path = built.crashed("whole", &[Some(writer), Some(writer)]);
        assert_eq!(grid.read(&path)?, vec![1; 24]);
        assert_eq!(grid.recovered(&path)?, vec![2 + writer as u8; 24]);
        assert_eq!(grid.read(&path)?, vec![2 + writer as u8; 24]);
    }
    let grid = tall();
    let built = Built::new(&grid)?;
    let path = built.crashed("whole", &[Some(0); 3]);
    assert_eq!(grid.recovered(&path)?, vec![2; 3]);
    Ok(())
}

/// Issue #111, through the public API. Writer 1's publication is two
/// frames; the crash keeps the commit frame and loses the first. Writer 2
/// opens the file (nothing to adopt, nothing to reject), starts the same
/// generation, writes its first frame, of the same length at the same ring
/// offset, and stops. The next open must show the publication before:
/// nobody published what writer 2's first frame and writer 1's commit
/// frame hold together.
#[test]
fn a_commit_frame_after_another_writers_first_frame_is_not_adopted() -> varlit::Result<()> {
    let grid = wide();
    let built = Built::new(&grid)?;
    // The first crash: the commit frame alone.
    let lost = built.crashed("first-lost", &[None, Some(0)]);
    assert_eq!(grid.recovered(&lost)?, vec![1; 24]);
    // The second: writer 2's first frame before writer 1's commit frame.
    let path = built.crashed("two-writers", &[Some(1), Some(0)]);
    assert_eq!(grid.read(&path)?, vec![1; 24], "a reader before any writer");
    assert_eq!(
        grid.recovered(&path)?,
        vec![1; 24],
        "frames of two writers were adopted as one publication"
    );
    assert_eq!(
        grid.read(&path)?,
        vec![1; 24],
        "a reader after the recovery"
    );
    // The other way round too.
    let other = built.crashed("two-writers-swapped", &[Some(0), Some(1)]);
    assert_eq!(grid.recovered(&other)?, vec![1; 24]);
    // The writer after publishes its own generation over those frames.
    let mut writer = grid.spec.open_writer(&path)?;
    grid.publish(&mut writer, 4)?;
    drop(writer);
    assert_eq!(grid.read(&path)?, vec![4; 24]);
    assert_eq!(grid.recovered(&path)?, vec![4; 24]);
    Ok(())
}

/// The same with three frames: whichever frames of the generation come
/// from which writer, or are lost, the generation is adopted only when all
/// three are one writer's.
#[test]
fn any_mix_of_two_writers_frames_is_adopted_only_when_one_wrote_them_all() -> varlit::Result<()> {
    let grid = tall();
    let built = Built::new(&grid)?;
    assert_eq!(built.frames(), 3);
    let sources = [None, Some(0usize), Some(1)];
    let mut adopted = 0;
    for first in sources {
        for middle in sources {
            for last in sources {
                let from = [first, middle, last];
                let name = format!("mix-{first:?}-{middle:?}-{last:?}");
                let path = built.crashed(&name, &from);
                let seen = grid.recovered(&path)?;
                let expected = match from {
                    [Some(0), Some(0), Some(0)] => 2,
                    [Some(1), Some(1), Some(1)] => 3,
                    _ => 1,
                };
                assert_eq!(seen, vec![expected; 3], "frames from {from:?}");
                assert_eq!(grid.read(&path)?, seen, "frames from {from:?}");
                adopted += usize::from(expected != 1);
            }
        }
    }
    assert_eq!(adopted, 2);
    Ok(())
}
