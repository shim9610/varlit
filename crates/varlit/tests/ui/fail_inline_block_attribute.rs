use varlit::varlit_format;

varlit_format! {
    pub format BlockAttr {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            #[varlit(endian = "big")]
            fixed Bad(id = 1) {
                value: u32,
            }
        }
    }
}

fn main() {}
