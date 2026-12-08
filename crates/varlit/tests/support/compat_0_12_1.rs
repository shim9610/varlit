//! Formats and records shared by the 0.12.1 fixture generator and the test
//! that reads its files with the current build.
//!
//! This file compiles against varlit 0.12.1 and against the current crate:
//! the generator (see `tests/fixtures/v0.12.1/README.md`) includes it to
//! write the files, and `tests/compat_0_12_1.rs` includes it to read them.
//! A change here that 0.12.1 cannot compile breaks regenerating the
//! fixtures, and a change to a declaration or to `records` needs them
//! regenerated.

#![allow(dead_code)]

/// Records written per fixture, flushed every `FLUSH_EVERY`.
pub const RECORDS: u32 = 96;
pub const FLUSH_EVERY: u32 = 8;
pub const SENSORS: u32 = 5;
/// Length of the one long name in the `txn` fixture: a variable record
/// larger than the 64 KiB above which 0.13.0 writes per-chunk CRCs and
/// 0.12.1 wrote one.
pub const LONG_NAME: usize = 70_000;

macro_rules! compat_format {
    ($module:ident, $magic:literal, { $($option:tt)* }) => {
        pub mod $module {
            ::varlit::varlit_format! {
                pub format Compat {
                    magic: $magic;
                    version: 1;
                    $($option)*
                    blocks {
                        fixed Point(id = 1) {
                            x: u32,
                            y: u32,
                        }
                        variable Reading(id = 2, key = [sensor]) {
                            sensor: u32,
                            name: String,
                            samples: Vec<u16>,
                        }
                    }
                }
            }

            pub const NAME: &str = stringify!($module);

            pub fn point(i: u32) -> Point {
                Point { x: i, y: i.wrapping_mul(i) ^ 0x5a5a }
            }

            pub fn reading(i: u32, long: bool) -> Reading {
                let name = if long && i == super::RECORDS / 2 {
                    "v".repeat(super::LONG_NAME)
                } else {
                    format!("reading-{i}")
                };
                Reading {
                    sensor: i % super::SENSORS,
                    name,
                    samples: (0..i % 17).map(|n| (i * 31 + n) as u16).collect(),
                }
            }

            /// Writes the fixture: a point and a reading per step, flushed
            /// every `FLUSH_EVERY` steps and at the end.
            pub fn write(path: &std::path::Path, long: bool) -> ::varlit::Result<()> {
                let mut writer = Compat::create_writer(path)?;
                for i in 0..super::RECORDS {
                    writer.push_point(&point(i))?;
                    writer.push_reading(&reading(i, long))?;
                    if (i + 1) % super::FLUSH_EVERY == 0 {
                        writer.flush()?;
                    }
                }
                writer.flush()?;
                Ok(())
            }
        }
    };
}

compat_format!(plain, b"C012PLN", {});
// CRC formats need the `integrity` feature, in the generator and here.
#[cfg(feature = "integrity")]
compat_format!(txn, b"C012TXN", {
    endian: little;
    schema_hash: computed;
    commit: transaction_marker(on_flush);
    integrity: crc32;
    index: [scan_on_open, block_offset_chain, keyed_offset_chain];
});
#[cfg(feature = "integrity")]
compat_format!(header, b"C012HDR", {
    endian: big;
    schema_hash: computed;
    commit: transaction_marker(on_flush);
    integrity: crc32_with_header;
    manifest: embedded;
    index: [keyed_offset_chain, header_tails];
});
compat_format!(checkpoint, b"C012CKP", {
    endian: little;
    index: [scan_on_open, checkpoint_on_flush, block_offset_chain, keyed_offset_chain];
});
compat_format!(footer, b"C012FTR", {
    endian: little;
    commit: record_footer;
    liveness: footer_flags;
    recovery: truncate_tail;
});
