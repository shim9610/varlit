use varlit::varlit_format;

varlit_format! {
    pub format ZeroVersion {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            fixed Bad(id = 1, version = 0) {
                value: u32,
            }
        }
    }
}

fn main() {}
