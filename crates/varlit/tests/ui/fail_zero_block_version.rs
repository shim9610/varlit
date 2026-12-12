use varlit::VarlitBlock;

#[derive(Clone, VarlitBlock)]
#[varlit(id = 420, version = 0, kind = "fixed")]
struct ZeroVersion {
    value: u32,
}

fn main() {}
