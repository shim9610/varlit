use varlit::varlit_format;

varlit_format! {
    pub format NotDocAttr {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            variable Bad(id = 1) {
                #[serde(skip)]
                value: u32,
            }
        }
    }
}

fn main() {}
