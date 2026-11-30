use varlit::varlit_format;

varlit_format! {
    pub format HugeRing {
        magic: b"HUGERING";
        version: 1;
        keyed_storage: in_place;
        ring_bytes: 134_217_728;
        blocks {
            variable Item(id = 1, key = [id]) { id: u64 }
        }
    }
}

fn main() {
    let _ = HugeRing::spec();
}
