//! Native files written by varlit 0.12.1 are read by this build.
//!
//! `fixtures/v0.12.1/*.varlit` were written by the published 0.12.1 crate
//! from the declarations in `support/compat_0_12_1.rs` (the generator is in
//! `fixtures/v0.12.1/README.md`). Each test opens a copy with the same
//! declaration compiled by this build and reads back every record the
//! generator wrote, then appends with this build's writer and reads again.

#[path = "support/compat_0_12_1.rs"]
mod formats;
#[path = "support/pages.rs"]
mod pages;

use std::path::{Path, PathBuf};

use varlit::VarlitEmpty;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/v0.12.1")
        .join(format!("{name}.varlit"))
}

macro_rules! compat_test {
    ($test:ident, $module:ident, long = $long:expr, chained = $chained:expr) => {
        #[test]
        fn $test() -> varlit::Result<()> {
            use formats::$module::{Compat, NAME, Point, Reading, point, reading};
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("compat.varlit");
            std::fs::copy(fixture(NAME), &path).expect("copy the fixture");
            let points: Vec<Point> = (0..formats::RECORDS).map(point).collect();
            let readings: Vec<Reading> = (0..formats::RECORDS).map(|i| reading(i, $long)).collect();

            {
                let file = Compat::open_readonly(&path)?;
                assert_eq!(crate::pages::all_blocks!(file, Point)?.0, points);
                assert_eq!(crate::pages::all_blocks!(file, Reading)?.0, readings);
                if $chained {
                    // The newest record of every key, through the chain tails
                    // 0.12.1 wrote.
                    let tails: std::collections::HashMap<u32, u64> =
                        file.key_tail_offsets::<Reading>()?;
                    assert_eq!(tails.len(), formats::SENSORS as usize);
                    for (sensor, at) in tails {
                        let mut newest = Reading::empty();
                        file.read_block_at::<Reading>(at, &mut Vec::new(), &mut newest)?;
                        let want = readings
                            .iter()
                            .rev()
                            .find(|reading| reading.sensor == sensor)
                            .expect("every sensor was written");
                        assert_eq!(&newest, want);
                    }
                }
            }

            // This build's writer continues the 0.12.1 file.
            let extra = formats::RECORDS;
            {
                let mut writer = Compat::open_writer(&path)?;
                writer.push_point(&point(extra))?;
                writer.push_reading(&reading(extra, false))?;
                writer.flush()?;
            }
            let file = Compat::open_readonly(&path)?;
            let mut all_points = points;
            all_points.push(point(extra));
            let mut all_readings = readings;
            all_readings.push(reading(extra, false));
            assert_eq!(crate::pages::all_blocks!(file, Point)?.0, all_points);
            assert_eq!(crate::pages::all_blocks!(file, Reading)?.0, all_readings);
            Ok(())
        }
    };
}

compat_test!(a_plain_file_is_read, plain, long = false, chained = false);
#[cfg(feature = "integrity")]
compat_test!(
    a_transaction_file_with_crcs_is_read,
    txn,
    long = true,
    chained = true
);
#[cfg(feature = "integrity")]
compat_test!(
    a_big_endian_file_with_header_tails_is_read,
    header,
    long = false,
    chained = true
);
compat_test!(
    a_file_with_checkpoints_is_read,
    checkpoint,
    long = false,
    chained = true
);
compat_test!(
    a_record_footer_file_is_read,
    footer,
    long = false,
    chained = false
);

/// The fixtures are what they claim: the generator's checkpoint format left
/// index checkpoints in the file, which this build reads and never writes.
#[test]
fn the_checkpoint_fixture_holds_checkpoints() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("compat.varlit");
    std::fs::copy(fixture(formats::checkpoint::NAME), &path).expect("copy the fixture");
    let file = formats::checkpoint::Compat::open_readonly(&path)?;
    let checkpoints = crate::pages::all_entries!(file)
        .iter()
        .filter(|entry| entry.block_id() == varlit::__private::INDEX_BLOCK_ID)
        .count();
    assert!(checkpoints > 0, "no checkpoint record in the fixture");
    Ok(())
}
