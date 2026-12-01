use varlit::varlit_format;

varlit_format! {
    pub format NoRingGrowth {
        magic: b"NOGROW";
        version: 1;
        ring_growth: 25;
        blocks {
            fixed Item(id = 1) { id: u64 }
        }
    }
}

fn main() {}
