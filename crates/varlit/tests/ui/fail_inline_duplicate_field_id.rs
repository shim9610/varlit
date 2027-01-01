use varlit::varlit_format;

varlit_format! {
    pub format BadFields {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            variable Bad(id = 1) {
                #[varlit(field_id = 2)]
                left: u32,
                right: u32,
            }
        }
    }
}

fn main() {}
