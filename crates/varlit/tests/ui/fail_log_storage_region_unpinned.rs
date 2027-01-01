use varlit::varlit_format;

// The schema hash is what makes a build that reads only the append log
// refuse a region file, and it is compared only when pinned.
varlit_format! {
    pub format Unpinned {
        magic: b"UNPINNED";
        version: 1;
        keyed_storage: in_place;
        log_storage: region;
        blocks {
            variable Entry(id = 1, key = [id]) { id: u64 }
        }
    }
}

fn main() {}
