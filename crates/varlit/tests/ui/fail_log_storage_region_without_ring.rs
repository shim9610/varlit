use varlit::varlit_format;

// A log region is published through the write-ahead ring; a format without
// matrix blocks or keyed storage has none.
varlit_format! {
    pub format NoRing {
        magic: b"NORINGLG";
        version: 1;
        schema_hash: computed;
        log_storage: region;
        blocks {
            fixed Tick(id = 1) { at: u64 }
        }
    }
}

fn main() {}
