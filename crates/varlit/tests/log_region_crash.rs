//! A publication of matrix cells, keyed values and log records in a file
//! with a shared log region (`log_storage: region`, experimental) is
//! recovered whole or not at all by the real open: after the writing
//! process is killed, and after a write of the publication fails part way.
//!
//! The harnesses are the ones `matrix_with_keyed.rs` and `keyed_batch.rs`
//! use for a matrix with keyed storage. Neither keeps an arbitrary subset
//! of the pending writes, as a power loss may; that is tested below the
//! file, on the ring (`matrix_tiles/log_io_tests.rs`).

use varlit::{FormatSpec, MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

varlit_format! {
    pub format Sim {
        magic: b"LOGRGCRS";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        log_storage: region;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) {
                rho: f64,
            }
            variable Particles(id = 2, key = [cell]) {
                cell: u64,
                xs: Vec<f32>,
            }
            variable Event(id = 3) {
                step: u64,
                what: Vec<u8>,
            }
            fixed Tick(id = 4) {
                step: u64,
                at: u64,
            }
        }
    }
}

include!("log_region_crash/body.rs");
