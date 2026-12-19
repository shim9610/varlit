use varlit::varlit_format;

varlit_format! {
    pub format TwiceId {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            fixed Bad(id = 1, id = 2) {
                value: u32,
            }
        }
    }
}

fn main() {}
