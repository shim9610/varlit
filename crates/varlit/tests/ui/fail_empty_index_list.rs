use varlit::varlit_format;

varlit_format! {
    pub format EmptyIndexFormat {
        magic: b"NOIDX";
        version: 1;
        endian: little;
        index: [];
        blocks {
            fixed Item(id = 1) {
                value: u32,
            }
        }
    }
}

fn main() {}
