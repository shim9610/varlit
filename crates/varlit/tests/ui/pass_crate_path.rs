//! Issue #80: the macros accept the facade path given with
//! `#[varlit(crate = …)]` / `crate: …;` in its usual shapes — a re-export
//! module reached `crate`-relative, an `extern crate` alias written relative or
//! absolute — and the code they generate through it compiles, matrix blocks
//! declared inside a format included. (Here `::varlit` also resolves, so this
//! case pins acceptance and resolution; `tools/rename-fixture`, where it does
//! not, pins that the path is the one the generated code uses.)

// An `extern crate` alias: both `facade_alias` and `::facade_alias` name the
// facade.
extern crate varlit as facade_alias;

/// A re-export module, the way a crate that wraps varlit hands it on.
pub mod deps {
    pub use ::varlit as facade;
}

mod via_reexport {
    #[derive(Clone, Debug, PartialEq, crate::deps::facade::VarlitBlock)]
    #[varlit(id = 1, kind = "fixed", crate = crate::deps::facade)]
    pub struct Point {
        pub x: u32,
    }

    crate::deps::facade::varlit_format! {
        pub format ReexportFormat {
            crate: crate::deps::facade;
            magic: b"REXP";
            version: 1;
            endian: little;
            dims { row: u32, col: u32, }
            commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
            blocks {
                matrix Cell(id = 2, dims = [row, col], category = data) { value: u64, }
                variable Item(id = 3, key = [id]) { id: u64, name: String }
            }
        }
    }
}

mod via_extern_alias {
    #[derive(Clone, Debug, PartialEq, ::facade_alias::VarlitBlock)]
    #[varlit(id = 4, version = 2, kind = "variable", key = "id", crate = ::facade_alias)]
    pub struct Keyed {
        #[varlit(field_id = 1)]
        pub id: u64,
    }

    facade_alias::varlit_format! {
        pub struct AliasRegistry {
            crate: facade_alias;
            magic: b"ALIS";
            version: 1;
            blocks: [Keyed];
        }
    }
}

fn main() {
    use crate::deps::facade::{VarlitBlock, VarlitEmpty};
    assert_eq!(<via_reexport::Point as VarlitBlock>::ID, 1);
    assert_eq!(<via_reexport::Cell as VarlitBlock>::ID, 2);
    assert_eq!(<via_extern_alias::Keyed as VarlitBlock>::VERSION, 2);
    let _ = via_reexport::ReexportFormat::spec();
    let _ = via_extern_alias::AliasRegistry::spec();
    let _ = <via_reexport::Item as VarlitEmpty>::empty();
}
