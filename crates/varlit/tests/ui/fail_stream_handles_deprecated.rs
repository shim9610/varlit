#![deny(deprecated)]

use varlit::{StreamOptions, varlit_format};

varlit_format! {
    pub format Old {
        magic: b"OLDS";
        version: 1;
        blocks {
            fixed Tick(id = 1) {
                at: u64,
            }
        }
    }
}

fn main() {
    let _ = Old::create_stream_writer("old.varlit", StreamOptions::default());
    let _ = varlit::VarlitStreamReader::open(Old::spec(), "old.varlit", StreamOptions::default());
}
