use varlit::varlit_format;

varlit_format! {
    pub format BadEndian {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            fixed Bad(id = 1, endian = middle) {
                value: u32,
            }
        }
    }
}

fn main() {}
