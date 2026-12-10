use varlit::varlit_format;

varlit_format! {
    pub format TwiceDefault {
        magic: b"PARITY";
        version: 1;
        endian: little;
        blocks {
            variable Bad(id = 1) {
                #[varlit(default)]
                value: u32 = default,
            }
        }
    }
}

fn main() {}
