//! Formats and records shared by the 0.13.7 fixture generator and the test
//! that reads its files with the current build.
//!
//! This file compiles against varlit 0.13.7 and against the current crate:
//! the generator (see `tests/fixtures/v0.13.7/README.md`) includes it to
//! write the files, and `tests/compat_0_13_7.rs` includes it to read them.
//! A change here that 0.13.7 cannot compile breaks regenerating the
//! fixtures, and a change to a declaration or to the records needs them
//! regenerated.

#![allow(dead_code)]

/// A matrix of cells in tiles, published through the write-ahead ring.
pub mod matrix {
    pub const ROWS: u64 = 40;
    pub const COLS: u64 = 6;

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0137MAT";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            dims { row: u32, col: u32, }
            commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
            blocks {
                matrix Cell(id = 1, dims = [row, col], category = data, tile = [4, 8]) {
                    value: u64,
                }
                fixed Note(id = 2) {
                    at: u64,
                }
            }
        }
    }

    pub const NAME: &str = "matrix";

    pub fn value(row: u64, col: u64, round: u64) -> u64 {
        row * 1000 + col * 10 + round
    }

    /// The cells of rows divisible by three are never written.
    pub fn written(row: u64) -> bool {
        !row.is_multiple_of(3)
    }

    /// Writes the fixture: every written cell twice (the second value
    /// replaces the first), a note appended to the log per row, published
    /// every eight rows.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let dims = ::varlit::MatrixDimensions::from_pairs([("row", ROWS), ("col", COLS)]);
        let mut writer = Compat::spec().create_writer_with_dims(path, dims)?;
        for round in 0..2 {
            for row in (0..ROWS).filter(|row| written(*row)) {
                for col in 0..COLS {
                    let key = ::varlit::MatrixKey::new(row, col);
                    writer.write_matrix_cell(
                        key,
                        &Cell {
                            value: value(row, col, round),
                        },
                    )?;
                    writer.commit_matrix_cell::<Cell>(key)?;
                }
                writer.push(&Note {
                    at: round * 100 + row,
                })?;
                if row % 8 == 7 {
                    writer.sync()?;
                }
            }
        }
        writer.sync()?;
        Ok(())
    }
}

/// A `single_barrier` transaction log: its markers name an anchor and the
/// records after it.
pub mod barrier {
    pub const TRANSACTIONS: u64 = 30;
    pub const PER_TRANSACTION: u64 = 4;

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0137BAR";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(on_flush, single_barrier);
            blocks {
                variable Entry(id = 1) {
                    step: u64,
                    text: String,
                }
            }
        }
    }

    pub const NAME: &str = "barrier";

    pub fn entry(step: u64) -> Entry {
        Entry {
            step,
            text: "x".repeat((step * 7 % 50) as usize),
        }
    }

    /// Writes the fixture: transactions ended by `commit_durable`, by
    /// `flush` then `sync`, and by `flush` alone, in turn.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let mut writer = Compat::create_writer(path)?;
        for transaction in 0..TRANSACTIONS {
            for n in 0..PER_TRANSACTION {
                writer.push_entry(&entry(transaction * PER_TRANSACTION + n))?;
            }
            match transaction % 3 {
                0 => {
                    writer.commit_durable()?;
                }
                1 => {
                    writer.flush()?;
                    writer.sync()?;
                }
                _ => {
                    writer.flush()?;
                }
            }
        }
        writer.sync()?;
        Ok(())
    }
}

/// A plain `transaction_marker` log: the bare markers of 0.13.
pub mod marker {
    pub const TRANSACTIONS: u64 = 30;
    pub const PER_TRANSACTION: u64 = 4;

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0137MRK";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(explicit);
            blocks {
                variable Entry(id = 1) {
                    step: u64,
                    text: String,
                }
            }
        }
    }

    pub const NAME: &str = "marker";

    pub fn entry(step: u64) -> Entry {
        Entry {
            step,
            text: "y".repeat((step * 11 % 60) as usize),
        }
    }

    /// Writes the fixture: transactions ended by `commit_durable` and by
    /// `commit`, in turn.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let mut writer = Compat::create_writer(path)?;
        for transaction in 0..TRANSACTIONS {
            for n in 0..PER_TRANSACTION {
                writer.push_entry(&entry(transaction * PER_TRANSACTION + n))?;
            }
            if transaction % 2 == 0 {
                writer.commit_durable()?;
            } else {
                writer.commit()?;
            }
        }
        writer.sync()?;
        Ok(())
    }
}
