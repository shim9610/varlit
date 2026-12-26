use varlit::VarlitBlock;

#[derive(Clone, VarlitBlock)]
#[varlit(id = 422, kind = "variable", key = [])]
struct EmptyKeyList {
    id: u64,
}

fn main() {}
