use varlit::VarlitBlock;

#[derive(Clone, VarlitBlock)]
#[varlit(id = 424, kind = fixed, durability = eventually)]
struct BareDurability {
    value: u32,
}

fn main() {}
