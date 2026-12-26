use varlit::VarlitBlock;

#[derive(Clone, VarlitBlock)]
#[varlit(id = 421, kind = "fixed")]
#[varlit(kind = "variable")]
struct TwiceKind {
    value: u32,
}

fn main() {}
