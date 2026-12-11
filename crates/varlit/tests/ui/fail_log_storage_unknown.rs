use varlit::varlit_format;

// `log_storage` is `linear` or `region`.
varlit_format! {
    pub format Unknown {
        magic: b"UNKNOWNL";
        version: 1;
        schema_hash: computed;
        keyed_storage: in_place;
        log_storage: heap;
        blocks {
            variable Entry(id = 1, key = [id]) { id: u64 }
        }
    }
}

fn main() {}
