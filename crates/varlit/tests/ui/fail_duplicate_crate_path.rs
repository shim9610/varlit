use varlit::{VarlitBlock, varlit_format};

#[derive(VarlitBlock)]
#[varlit(id = 1, crate = varlit)]
#[varlit(crate = varlit)]
struct Twice {
    value: u32,
}

varlit_format! {
    pub format TwiceFormat {
        crate: varlit;
        magic: b"TWCE";
        crate: varlit;
        version: 1;
        blocks {
            fixed Item(id = 1) {
                value: u32,
            }
        }
    }
}

fn main() {}
