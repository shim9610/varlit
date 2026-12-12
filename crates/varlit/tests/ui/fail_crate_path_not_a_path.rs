use varlit::{VarlitBlock, varlit_format};

#[derive(VarlitBlock)]
#[varlit(id = 1, crate = "varlit")]
struct Quoted {
    value: u32,
}

#[derive(VarlitBlock)]
#[varlit(id = 2, crate = 7)]
struct Number {
    value: u32,
}

varlit_format! {
    pub format QuotedFormat {
        crate: "varlit";
        magic: b"QUOT";
        version: 1;
        blocks {
            fixed Item(id = 1) {
                value: u32,
            }
        }
    }
}

fn main() {}
