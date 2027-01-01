//! The crash tests of `log_region_crash.rs` over a file whose log blocks
//! each have a log region of their own (`log_region = own`): a publication
//! of matrix cells, keyed values and records in three log regions is
//! recovered whole or not at all, after the writing process is killed and
//! after a write of the publication fails part way.

use varlit::{FormatSpec, MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

varlit_format! {
    pub format Sim {
        magic: b"LOGRGOCR";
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
            variable Event(id = 3, log_region = own) {
                step: u64,
                what: Vec<u8>,
            }
            fixed Tick(id = 4, log_region = own) {
                step: u64,
                at: u64,
            }
        }
    }
}

include!("log_region_crash/body.rs");
