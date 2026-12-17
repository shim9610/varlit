use varlit::varlit_format;

// A reference has no width fixed by its wire type, so it cannot be a matrix
// field; it is refused as `PackedBitmap` is.
varlit_format! {
    pub format RefMatrixFormat {
        magic: b"RFMX";
        version: 1;
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
        };
        blocks {
            fixed Event(id = 2) {
                step: u64,
            }
            matrix BadCell(id = 1, dims = [scan, ch], category = analysis) {
                value: varlit::RecordRef<Event>,
            }
        }
    }
}

fn main() {}
