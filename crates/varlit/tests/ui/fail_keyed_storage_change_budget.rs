use varlit::varlit_format;

varlit_format! {
    pub format TinyBudget {
        magic: b"TINYBUDG";
        version: 1;
        keyed_storage: in_place(change_budget = 4096);
        blocks {
            variable Item(id = 1, key = [id]) { id: u64 }
        }
    }
}

fn main() {}
