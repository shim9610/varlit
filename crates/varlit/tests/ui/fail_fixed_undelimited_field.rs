use varlit::VarlitBlock;

// A variable-kind block has no length of its own and its decode reads to the
// end of its input, so a fixed block may hold one only as its last field
// (#196). The check reads the codec's flag, not the spelling: an alias and a
// container that holds one are refused as well.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Item {
    #[varlit(field_id = 1)]
    a: u64,
    #[varlit(field_id = 2)]
    name: String,
}

type Payload = Item;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "fixed")]
struct Aliased {
    inner: Payload,
    tail: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "fixed")]
struct Wrapped {
    inner: Option<Item>,
    tail: u32,
}

// Last is fine.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "fixed")]
struct Last {
    tail: u32,
    inner: Item,
}

fn main() {}
