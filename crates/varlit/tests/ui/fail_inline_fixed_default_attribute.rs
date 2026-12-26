use varlit::varlit_format;

varlit_format! {
    pub format FixedDefault {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            fixed Bad(id = 1) {
                #[varlit(default)]
                value: u32,
            }
        }
    }
}

fn main() {}
