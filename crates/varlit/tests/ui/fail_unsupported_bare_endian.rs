use varlit::VarlitBlock;

#[derive(Clone, VarlitBlock)]
#[varlit(id = 423, kind = fixed, endian = middle)]
struct BareEndian {
    value: u32,
}

fn main() {}
