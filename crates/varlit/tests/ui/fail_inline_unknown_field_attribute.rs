use varlit::varlit_format;

varlit_format! {
    pub format UnknownFieldAttr {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            variable Bad(id = 1) {
                #[varlit(rename = "v")]
                value: u32,
            }
        }
    }
}

fn main() {}
