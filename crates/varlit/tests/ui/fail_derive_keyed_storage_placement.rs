use varlit::VarlitBlock;

// A keyed block is placed in keyed storage or in the log.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, kind = "variable", key = "id", keyed_storage = "sidecar")]
pub struct Item {
    pub id: u64,
}

fn main() {}
