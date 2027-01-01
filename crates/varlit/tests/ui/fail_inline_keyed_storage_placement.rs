use varlit::varlit_format;

// A keyed block is placed in keyed storage or in the log.
varlit_format! {
    pub format Elsewhere {
        magic: b"ELSEWHER";
        version: 1;
        keyed_storage: in_place;
        blocks {
            variable Item(id = 1, key = [id], keyed_storage = sidecar) { id: u64 }
        }
    }
}

fn main() {}
