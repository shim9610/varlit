use varlit::varlit_format;

// A placement in or out of keyed storage is a setting of a keyed block.
varlit_format! {
    pub format Unkeyed {
        magic: b"UNKEYED";
        version: 1;
        keyed_storage: in_place;
        blocks {
            variable Item(id = 1, key = [id]) { id: u64 }
            fixed Visit(id = 2, keyed_storage = log) { at: u64 }
        }
    }
}

fn main() {}
