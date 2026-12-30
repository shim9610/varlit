use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use varlit::varlit_format;

// The modules a target's binary includes by path name this crate.
#[cfg(test)]
extern crate self as varlit_fuzz;

#[cfg(test)]
mod append_log;
#[cfg(test)]
mod faulty_storage;

pub mod append_log_seeds;
pub mod digest;
pub mod feature_damage;
pub mod header_tails;
pub mod hostile;
pub mod keyed;
pub mod layout_write;
pub mod lock_marker;
pub mod log_region;
pub mod matrix_damage;
pub mod merge;
pub mod native_bytes;
pub mod published;
pub mod published_end;
pub mod replacement;
pub mod stream;

varlit_format! {
    pub format FuzzNativeFormat {
        magic: b"FZNV";
        version: 1;
        limits {
            file_len: 2_097_152;
            records: 4_096;
            index_bytes: 1_048_576;
            scan_bytes: 2_097_152;
            record_payload: 1_048_576;
            logical_payload: 2_097_152;
            materialized_bytes: 4_194_304;
            segments: 4_096;
            matrix_dimension: 1_024;
            matrix_cells: 65_536;
            matrix_bitmap: 1_048_576;
            matrix_crc: 1_048_576;
            matrix_metadata: 1_048_576;
            matrix_slot_region: 2_097_152;
            mmap: 2_097_152;
        }
        endian: little;
        schema_hash: computed;
        index: [scan_on_open, checkpoint_on_flush, block_offset_chain, keyed_offset_chain];
        commit: transaction_marker(on_flush);
        integrity: crc32_with_header;
        recovery: truncate_tail;
        manifest: embedded;
        compression: variable_blocks(
            zstd,
            level = fast,
            header = record_explicit,
            min_len = 0,
            only_if_smaller = false,
            max_len = 2_097_152,
        );
        blocks {
            fixed FuzzPoint(id = 1) {
                x: u32,
                y: i64,
            }

            variable FuzzRecord(id = 2, key = [id]) {
                id: u64,
                name: String,
                payload: Vec<u8>,
                values: Vec<i64> = default,
            }
        }
    }
}

varlit_format! {
    pub format FuzzStreamFormat {
        magic: b"FZSC";
        version: 1;
        limits {
            file_len: 2_097_152;
            records: 256;
            index_bytes: 1_048_576;
            scan_bytes: 2_097_152;
            record_payload: 65_536;
            logical_payload: 65_536;
            materialized_bytes: 1_048_576;
            segments: 256;
            matrix_dimension: 16;
            matrix_cells: 256;
            matrix_bitmap: 65_536;
            matrix_crc: 65_536;
            matrix_metadata: 65_536;
            matrix_slot_region: 1_048_576;
            mmap: 2_097_152;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;

        blocks {
            fixed StreamEvent(id = 20) {
                value: u64,
            }

            variable StreamItem(id = 21, key = [key]) {
                key: u64,
                value: u64,
                payload: Vec<u8>,
            }
        }
    }
}

varlit_format! {
    pub format FuzzLayoutFormat {
        magic: b"FZLY";
        version: 1;
        limits {
            file_len: 2_097_152;
            records: 4_096;
            index_bytes: 1_048_576;
            scan_bytes: 2_097_152;
            record_payload: 1_048_576;
            logical_payload: 2_097_152;
            materialized_bytes: 4_194_304;
            segments: 4_096;
            matrix_dimension: 1_024;
            matrix_cells: 65_536;
            matrix_bitmap: 1_048_576;
            matrix_crc: 1_048_576;
            matrix_metadata: 1_048_576;
            matrix_slot_region: 2_097_152;
            mmap: 2_097_152;
        }
        endian: little;
        schema_hash: computed;
        preset: none;

        layout {
            segment Data repeat until_eof {
                lead_in Lead {
                    bytes tag = b"FZSG";
                    u32 kind;
                    u64 next = finalize(target = segment_end, relative_to = after_lead_in);
                    u64 raw = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata Metadata;
                raw_region Raw;

                footer Footer {
                    bytes seal = b"FZDN";
                    u64 segment_len = finalize(target = segment_end, relative_to = segment_start);
                }
            }
        }
    }
}

varlit_format! {
    pub format FuzzMatrixFormat {
        magic: b"FZMX";
        version: 1;
        limits {
            file_len: 2_097_152;
            records: 4_096;
            index_bytes: 1_048_576;
            scan_bytes: 2_097_152;
            record_payload: 1_048_576;
            logical_payload: 2_097_152;
            materialized_bytes: 4_194_304;
            segments: 4_096;
            matrix_dimension: 1_024;
            matrix_cells: 65_536;
            matrix_bitmap: 1_048_576;
            matrix_crc: 1_048_576;
            matrix_metadata: 1_048_576;
            matrix_slot_region: 2_097_152;
            mmap: 2_097_152;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims {
            row: u32,
            column: u32,
        }
        commit: cell_bitmap {
            keyspace = [row, column];
            categories = [fuzz];
        };
        aux {
            scratch: 64,
        }
        blocks {
            matrix FuzzCell(id = 10, dims = [row, column], category = fuzz) {
                value: u64,
            }
        }
    }
}

pub struct FuzzFile {
    path: PathBuf,
}

impl Deref for FuzzFile {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl AsRef<Path> for FuzzFile {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for FuzzFile {
    fn drop(&mut self) {
        let mut lock_name = self.path.as_os_str().to_os_string();
        lock_name.push(".lock");
        let _ = fs::remove_file(PathBuf::from(lock_name));
        let _ = fs::remove_file(&self.path);
    }
}

pub fn write_fuzz_file(kind: &str, bytes: &[u8]) -> Option<FuzzFile> {
    let path = std::env::temp_dir().join(format!("varlit-{kind}-fuzz-{}.bin", std::process::id()));
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".lock");
    let _ = fs::remove_file(PathBuf::from(lock_name));
    fs::write(&path, bytes).ok()?;
    Some(FuzzFile { path })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_and_automatic_lazy_routes_retain_their_separate_oracles() {
        for input in [
            &[][..],
            &[0][..],
            &[1][..],
            &[2][..],
            &[3][..],
            &[10, 10, 8, 8][..],
            &[255, 255, 0, 7, 17][..],
        ] {
            digest::run_digest(input);
            header_tails::run_header_tails(input);
        }
    }

    #[test]
    fn fuzz_file_removes_input_and_lock_marker_on_drop() {
        let file = write_fuzz_file("scratch-cleanup", b"input").expect("scratch file");
        let path = file.path.clone();
        let mut lock_name = path.as_os_str().to_os_string();
        lock_name.push(".lock");
        let lock = PathBuf::from(lock_name);
        fs::write(&lock, b"lock").unwrap();

        drop(file);

        assert!(!path.exists());
        assert!(!lock.exists());
    }
}
