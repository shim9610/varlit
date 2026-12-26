use varlit::varlit_format;

varlit_format! {
    pub format ZeroField {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            variable Bad(id = 1) {
                #[varlit(field_id = 0)]
                value: u32,
            }
        }
    }
}

fn main() {}
