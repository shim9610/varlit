use varlit::VarlitBlock;

// A placement in or out of keyed storage is a setting of a keyed block.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, kind = "fixed", keyed_storage = "log")]
pub struct Visit {
    pub at: u64,
}

fn main() {}
