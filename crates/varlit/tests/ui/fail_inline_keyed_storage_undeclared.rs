use varlit::varlit_format;

// A block cannot be placed in keyed storage the format does not declare.
varlit_format! {
    pub format NoStorage {
        magic: b"NOSTORE";
        version: 1;
        blocks {
            variable Item(id = 1, key = [id], keyed_storage = in_place) { id: u64 }
        }
    }
}

fn main() {}
