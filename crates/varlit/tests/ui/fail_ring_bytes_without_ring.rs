use varlit::varlit_format;

varlit_format! {
    pub format NoRing {
        magic: b"NORING";
        version: 1;
        ring_bytes: 8_388_608;
        blocks {
            fixed Item(id = 1) { id: u64 }
        }
    }
}

fn main() {}
