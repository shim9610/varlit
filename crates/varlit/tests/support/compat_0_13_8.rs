//! Formats and records shared by the fixture generators of the 0.13 line and
//! the test that reads their files with the current build.
//!
//! This file compiles against every release from varlit 0.13.1 to 0.13.8 and
//! against the current crate: the generator (see
//! `tests/fixtures/v0.13.8/README.md`) includes it to write the files, and
//! `tests/compat_0_13_8.rs` includes it to read them. A change here that
//! those releases cannot compile breaks regenerating the fixtures, and a
//! change to a declaration or to the records needs them regenerated.

#![allow(dead_code)]

/// `len` bytes that neither repeat nor compress.
pub fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

/// `bytes` without their long runs of zeros: `HOLES001`, the length of the
/// file, and the offset, length and bytes of each part between runs. A file
/// with a matrix is mostly zeros, a megabyte of them in an overflow region.
pub fn without_holes(bytes: &[u8]) -> Vec<u8> {
    const RUN: usize = 16;
    let mut out = b"HOLES001".to_vec();
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == 0 {
            at += 1;
            continue;
        }
        let (start, mut end) = (at, at + 1);
        while at < bytes.len() && at < end + RUN {
            at += 1;
            if bytes[at - 1] != 0 {
                end = at;
            }
        }
        out.extend_from_slice(&(start as u32).to_le_bytes());
        out.extend_from_slice(&((end - start) as u32).to_le_bytes());
        out.extend_from_slice(&bytes[start..end]);
    }
    out
}

/// The file [`without_holes`] was given.
pub fn with_holes(packed: &[u8]) -> Vec<u8> {
    let word = |at: usize| u32::from_le_bytes(packed[at..at + 4].try_into().unwrap()) as usize;
    assert_eq!(&packed[..8], b"HOLES001");
    let mut out = vec![0; u64::from_le_bytes(packed[8..16].try_into().unwrap()) as usize];
    let mut at = 16;
    while at < packed.len() {
        let (start, len) = (word(at), word(at + 4));
        out[start..start + len].copy_from_slice(&packed[at + 8..at + 8 + len]);
        at += 8 + len;
    }
    out
}

/// A stream file with an anchor every 8 KiB: keyed records, notes, deletes, a
/// sync marker after every tenth record, and a record after the last one.
pub mod stream {
    use ::varlit::{AnchorPolicy, FormatSpec, StreamOptions, VarlitStreamWriter};

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0138STR";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: record_footer;
            blocks {
                variable User(id = 1, key = [id]) {
                    id: u64,
                    name: Vec<u8>,
                }
                fixed Note(id = 2) {
                    after: u64,
                }
            }
        }
    }

    pub const NAME: &str = "stream";
    pub const USERS: u64 = 120;
    pub const DELETED: [u64; 2] = [3, 77];

    pub fn spec() -> FormatSpec {
        Compat::spec().with_anchors(AnchorPolicy::every(13, true))
    }

    pub fn user(id: u64) -> User {
        User {
            id,
            name: super::noise((id * 37 % 200) as usize, id),
        }
    }

    /// Writes the fixture. The user pushed after the last sync is `USERS`.
    #[allow(deprecated)]
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let mut writer = VarlitStreamWriter::create(spec(), path, StreamOptions::default())?;
        for id in 0..USERS {
            writer.push_info(&user(id))?;
            if id % 10 == 9 {
                writer.push_info(&Note { after: id })?;
                writer.sync()?;
            }
        }
        for id in DELETED {
            writer.delete_with_prev_key_info::<User>(&id, None)?;
        }
        writer.sync()?;
        writer.push_info(&user(USERS))?;
        writer.flush()?;
        Ok(())
    }
}

/// A transaction log with an anchor every 4 KiB, an open digest and an index
/// segment at every commit, block and keyed chains with deletes, an editable
/// header region and records marked dead.
pub mod digest {
    use ::varlit::{AnchorPolicy, FormatSpec};

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0138DIG";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            index: [scan_on_open, block_offset_chain, keyed_offset_chain];
            commit: transaction_marker(explicit);
            recovery: truncate_tail;
            liveness: footer_flags;
            header_slots {
                capacity: 256;
                integrity: rolling;
                blocks: [Watermark];
            }
            blocks {
                fixed Tick(id = 1) {
                    at: u64,
                }
                variable Entry(id = 2, key = [key]) {
                    key: u64,
                    text: String,
                }
                variable Watermark(id = 3) {
                    label: String,
                    at: u64,
                }
            }
        }
    }

    pub const NAME: &str = "digest";
    pub const TRANSACTIONS: u64 = 16;
    pub const PER_TRANSACTION: u64 = 5;
    /// Entries take these keys in turn.
    pub const KEYS: u64 = 17;
    pub const DELETED: u64 = 4;
    /// The ticks whose records are marked dead.
    pub const DEAD: [u64; 2] = [2, 61];

    pub fn spec() -> FormatSpec {
        let spec = Compat::spec();
        spec.with_index_policy(
            spec.index_policy()
                .with_open_digest_on_flush(true)
                .with_segment_on_flush(true),
        )
        .with_anchors(AnchorPolicy::every(12, true))
        .with_computed_schema_hash()
    }

    pub fn entry(n: u64) -> Entry {
        Entry {
            key: n % KEYS,
            text: format!("{n}-").repeat((n * 7 % 30) as usize),
        }
    }

    pub fn watermark(transaction: u64) -> Watermark {
        Watermark {
            label: "t".repeat((transaction % 9) as usize),
            at: transaction,
        }
    }

    /// Writes the fixture: transactions of ticks and entries, ended by
    /// `commit` and by `commit_durable` in turn, the last one a delete.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let mut writer = spec().create_writer(path)?;
        let mut dead = Vec::new();
        for transaction in 0..TRANSACTIONS {
            for n in 0..PER_TRANSACTION {
                let n = transaction * PER_TRANSACTION + n;
                let tick = writer.push_info(&Tick { at: n })?;
                if DEAD.contains(&n) {
                    dead.push(tick.record_offset);
                }
                writer.push_keyed(&entry(n))?;
            }
            if transaction % 2 == 0 {
                writer.commit()?;
            } else {
                writer.commit_durable()?;
            }
            writer.write_header_block(&watermark(transaction))?;
        }
        writer.delete::<Entry>(&DELETED)?;
        writer.commit_durable()?;
        for offset in dead {
            writer.mark_record_dead(offset)?;
        }
        writer.sync()?;
        writer.close()
    }
}

/// A big-endian log with segments and the table of tails in its header, a
/// sealed header region, and a record long enough to be stored in chunks.
pub mod chunked {
    use ::varlit::FormatSpec;

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0138CHU";
            version: 1;
            endian: big;
            schema_hash: computed;
            integrity: crc32;
            index: [scan_on_open, block_offset_chain, header_tails];
            commit: transaction_marker(explicit);
            recovery: truncate_tail;
            header_slots {
                capacity: 128;
                integrity: sealed;
                blocks: [Origin];
            }
            blocks {
                variable Blob(id = 1) {
                    n: u64,
                    bytes: Vec<u8>,
                }
                fixed Origin(id = 2) {
                    station: u32,
                }
            }
        }
    }

    pub const NAME: &str = "chunked";
    pub const BLOBS: u64 = 12;
    /// The blob longer than one 64 KiB chunk.
    pub const LONG: u64 = 7;
    pub const STATION: u32 = 0x0102_0304;

    pub fn spec() -> FormatSpec {
        let spec = Compat::spec();
        spec.with_index_policy(spec.index_policy().with_segment_on_flush(true))
            .with_computed_schema_hash()
    }

    pub fn blob(n: u64) -> Blob {
        let len = if n == LONG { 65_700 } else { 11 * n as usize };
        Blob {
            n,
            bytes: super::noise(len, n),
        }
    }

    /// Writes the fixture: two blobs a transaction.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let mut writer = spec().create_writer(path)?;
        writer.write_header_block(&Origin { station: STATION })?;
        writer.seal_header_slots()?;
        for n in 0..BLOBS {
            writer.push(&blob(n))?;
            if n % 2 == 1 {
                writer.commit_durable()?;
            }
        }
        writer.close()
    }
}

/// A log of zstd-compressed variable records: one below the threshold, one
/// that does not shrink, and one compressed chunk by chunk.
#[cfg(feature = "compression-zstd")]
pub mod packed {
    use ::varlit::FormatSpec;

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0138ZST";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(explicit);
            recovery: truncate_tail;
            manifest: embedded;
            compression: variable_blocks(
                zstd,
                level = default,
                header = record_explicit,
                min_len = 64,
                only_if_smaller = true,
                max_len = 1048576,
            );
            blocks {
                variable Text(id = 1) {
                    n: u64,
                    bytes: Vec<u8>,
                }
                fixed Mark(id = 2) {
                    n: u64,
                }
            }
        }
    }

    pub const NAME: &str = "packed";
    pub const TEXTS: u64 = 20;
    /// The text shorter than `min_len`, the one that does not compress and
    /// the one longer than a 64 KiB chunk.
    pub const SHORT: u64 = 2;
    pub const NOISE: u64 = 5;
    pub const LONG: u64 = 11;

    pub fn spec() -> FormatSpec {
        Compat::spec()
    }

    pub fn text(n: u64) -> Text {
        let bytes = match n {
            SHORT => vec![b's'; 10],
            NOISE => super::noise(700, n),
            LONG => (0..150_000u32).map(|i| (i / 1000) as u8).collect(),
            _ => format!("text {n} ").repeat(20 + n as usize).into_bytes(),
        };
        Text { n, bytes }
    }

    /// Writes the fixture: a text and a mark a transaction.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let mut writer = spec().create_writer(path)?;
        for n in 0..TEXTS {
            writer.push(&text(n))?;
            writer.push(&Mark { n })?;
            writer.commit_durable()?;
        }
        writer.close()
    }
}

/// A matrix whose rows grew past their declared extent, with a single and a
/// per-channel commit, aux bytes and log records. The last publication is
/// too large for the ring, so an index in overflow space holds the rest.
pub mod grown {
    use ::varlit::{FormatSpec, MatrixDimensions, MatrixKey};

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0138GRO";
            version: 1;
            endian: little;
            schema_hash: computed;
            limits {
                record_payload: 1_048_576;
            }
            integrity: crc32_with_header;
            ring_bytes: 69_632;
            dims { scan: u32, ch: u32, }
            commit: cell_bitmap {
                keyspace = [scan, ch];
                categories = [data];
                singles = [finished];
                per_channel = [threshold];
            };
            aux { note: 32, }
            blocks {
                matrix Cell(id = 1, dims = [scan, ch], category = data, tile = [4, 8]) {
                    value: u64,
                }
                fixed Event(id = 2) {
                    scan: u64,
                }
            }
        }
    }

    pub const NAME: &str = "grown";
    /// Rows declared at create, and per chunk after it.
    pub const DECLARED: u64 = 8;
    pub const ROWS: u64 = 104;
    pub const COLS: u64 = 6;
    /// A row far past the others, whose chunk stands alone.
    pub const FAR: u64 = 1_000;
    pub const CHANNELS: [u64; 2] = [1, 4];
    pub const AUX: [u8; 5] = [9, 8, 7, 6, 5];

    pub fn spec() -> FormatSpec {
        Compat::spec()
            .with_growing_matrix_dimension("scan", DECLARED)
            .with_computed_schema_hash()
    }

    pub fn value(row: u64, col: u64, round: u64) -> u64 {
        row * 1_000 + col * 10 + round
    }

    /// Every fifth row is never written.
    pub fn written(row: u64) -> bool {
        row == FAR || (row < ROWS && !row.is_multiple_of(5))
    }

    /// Writes the fixture: every written row in rounds 0, 1 and 2, each over
    /// the one before. The far row is written in round 0 alone, with the
    /// values of round 2.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let dims = MatrixDimensions::from_pairs([("scan", DECLARED), ("ch", COLS)]);
        let mut writer = spec().create_writer_with_dims(path, dims)?;
        // The single first: until 0.13.3 a single set after a per-channel flag
        // or an aux write lost them.
        writer.set_matrix_single_committed("finished", true)?;
        for channel in CHANNELS {
            writer.set_matrix_channel_committed("threshold", channel, true)?;
        }
        writer.write_matrix_aux("note", 3, &AUX)?;
        for round in 0..3 {
            for row in (0..ROWS).filter(|row| written(*row)) {
                for col in 0..COLS {
                    writer.put_matrix_cell(
                        MatrixKey::new(row, col),
                        &Cell {
                            value: value(row, col, round),
                        },
                    )?;
                }
                if round == 0 {
                    writer.push(&Event { scan: row })?;
                    if row % 32 == 9 {
                        writer.sync()?;
                    }
                }
            }
            if round == 0 {
                for col in 0..COLS {
                    writer.put_matrix_cell(
                        MatrixKey::new(FAR, col),
                        &Cell {
                            value: value(FAR, col, 2),
                        },
                    )?;
                }
            }
            writer.sync()?;
        }
        writer.close()
    }
}

/// A fixed-size matrix and keyed storage in one file: both publish through
/// the matrix's ring.
pub mod mixed {
    use ::varlit::{FormatSpec, MatrixDimensions, MatrixKey};

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0131MIX";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            keyed_storage: in_place;
            ring_bytes: 69_632;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [16, 1]) {
                    rho: u64,
                }
                variable Particles(id = 2, key = [cell]) {
                    cell: u64,
                    xs: Vec<u8>,
                }
                fixed Step(id = 3) {
                    step: u64,
                }
            }
        }
    }

    pub const NAME: &str = "mixed";
    pub const CELLS: u64 = 48;
    pub const STEPS: u64 = 5;
    /// Its list is removed after the last step.
    pub const REMOVED: u64 = 13;

    pub fn spec() -> FormatSpec {
        Compat::spec()
    }

    pub fn rho(cell: u64, step: u64) -> u64 {
        cell * 100 + step
    }

    pub fn particles(cell: u64, step: u64) -> Particles {
        let len = (cell * 7 + step * 13) % 60;
        Particles {
            cell,
            xs: super::noise(len as usize, cell * 31 + step),
        }
    }

    /// Writes one step: every cell and its list, published together.
    pub fn step(writer: &mut ::varlit::VarlitWriter, step: u64) -> ::varlit::Result<()> {
        for cell in 0..CELLS {
            let key = MatrixKey::new(cell, 0);
            writer.put_matrix_cell(
                key,
                &Field {
                    rho: rho(cell, step),
                },
            )?;
            writer.put_keyed(&particles(cell, step))?;
        }
        writer.push(&Step { step })?;
        writer.sync()?;
        Ok(())
    }

    /// Writes the fixture.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let dims = MatrixDimensions::from_pairs([("cell", CELLS), ("one", 1)]);
        let mut writer = spec().create_writer_with_dims(path, dims)?;
        for at in 0..STEPS {
            step(&mut writer, at)?;
        }
        writer.remove_keyed::<Particles>(&REMOVED)?;
        writer.sync()?;
        writer.close()
    }
}

/// A transaction log committed to again after `replace_fixed`. The header
/// 0.13.1 and 0.13.2 leave names a published end older than those commits.
pub mod replaced {
    use ::varlit::FormatSpec;

    ::varlit::varlit_format! {
        pub format Compat {
            magic: b"C0131REP";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(explicit);
            recovery: truncate_tail;
            blocks {
                fixed Tick(id = 1) {
                    at: u64,
                }
            }
        }
    }

    pub const NAME: &str = "replaced";
    /// Ticks committed before and after the replacement.
    pub const BEFORE: u64 = 20;
    pub const AFTER: u64 = 6;
    /// The tick replaced, and what it says since.
    pub const REPLACED: u64 = 3;
    pub const VALUE: u64 = 9_999;

    pub fn spec() -> FormatSpec {
        Compat::spec()
    }

    /// Writes the fixture.
    pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
        let mut writer = spec().create_writer(path)?;
        for at in 0..BEFORE {
            writer.push(&Tick { at })?;
        }
        writer.commit_durable()?;
        writer.replace_fixed(REPLACED as usize, &Tick { at: VALUE })?;
        for at in BEFORE..BEFORE + AFTER {
            writer.push(&Tick { at })?;
            writer.commit_durable()?;
        }
        writer.close()
    }
}
