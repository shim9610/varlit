//! Issue #89: a block declared inline in `varlit_format!` and the same block
//! declared with `#[derive(VarlitBlock)]` take the same settings, in either
//! spelling of a value, and come out as the same block.
use varlit::{Endian, FieldPresence, KeyedPlacement, VarlitBlock};

fn hot<T>(_: &T) -> bool {
    true
}

mod inline {
    varlit::varlit_format! {
        pub format InlineFormat {
            magic: b"PARITYIN";
            version: 1;
            endian: little;
            schema_hash: computed;
            keyed_storage: in_place;
            blocks {
                /// A point, stored big-endian whatever the format says.
                fixed Point(id = 1, version = 3, endian = big) {
                    /// Horizontal position.
                    x: u32,
                    y: u32,
                }

                variable User(
                    id = 2,
                    key = [id, shard],
                    durability = immediate,
                    keyed_storage = log,
                ) {
                    #[varlit(field_id = 1)]
                    id: u64,
                    #[varlit(field_id = 2)]
                    shard: u16,
                    // Field id 3 was retired; the next field keeps its id.
                    #[varlit(field_id = 4)]
                    name: String,
                    #[varlit(field_id = 7, default)]
                    flags: u32,
                    #[varlit(field_id = 9)]
                    tags: Vec<String> = default,
                }

                fixed Event(id = 3, immediate_if = super::hot) {
                    value: u64,
                }

                // The string spellings the derive has always taken.
                variable Quoted(
                    id = 4,
                    key = "id",
                    keyed_storage = "in_place",
                    endian = "little",
                    durability = "deferred",
                    immediate_if = "super::hot",
                ) {
                    id: u64,
                }
            }
        }
    }
}

mod derived {
    use varlit::VarlitBlock;

    /// A point, stored big-endian whatever the format says.
    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 1, version = 3, kind = "fixed", endian = "big")]
    pub struct Point {
        /// Horizontal position.
        pub x: u32,
        pub y: u32,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(
        id = 2,
        kind = "variable",
        key = "id, shard",
        durability = "immediate",
        keyed_storage = "log"
    )]
    pub struct User {
        #[varlit(field_id = 1)]
        pub id: u64,
        #[varlit(field_id = 2)]
        pub shard: u16,
        #[varlit(field_id = 4)]
        pub name: String,
        #[varlit(field_id = 7, default)]
        pub flags: u32,
        #[varlit(field_id = 9, default)]
        pub tags: Vec<String>,
    }

    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(id = 3, kind = "fixed", immediate_if = "super::hot")]
    pub struct Event {
        pub value: u64,
    }

    // The bare spellings an inline block has always taken.
    #[derive(Clone, Debug, PartialEq, VarlitBlock)]
    #[varlit(
        id = 4,
        kind = variable,
        key = [id],
        keyed_storage = in_place,
        endian = little,
        durability = deferred,
        immediate_if = super::hot
    )]
    pub struct Quoted {
        pub id: u64,
    }

    varlit::varlit_format! {
        pub struct DerivedFormat {
            magic: b"PARITYDE";
            version: 1;
            endian: little;
            schema_hash: computed;
            keyed_storage: in_place;
            blocks: [Point, User, Event, Quoted];
        }
    }
}

fn same_block<A: VarlitBlock, B: VarlitBlock>() {
    assert_eq!(A::ID, B::ID);
    assert_eq!(A::VERSION, B::VERSION);
    assert_eq!(A::KIND, B::KIND);
    assert_eq!(A::ENDIAN, B::ENDIAN);
    assert_eq!(A::IMMEDIATE, B::IMMEDIATE);
    assert_eq!(A::IS_KEYED, B::IS_KEYED);
    assert_eq!(A::KEYED_PLACEMENT, B::KEYED_PLACEMENT);
    assert_eq!(A::SCHEMA_FINGERPRINT, B::SCHEMA_FINGERPRINT);
    assert_eq!(A::FIELDS.len(), B::FIELDS.len());
    for (a, b) in A::FIELDS.iter().zip(B::FIELDS) {
        assert_eq!(a.id, b.id);
        assert_eq!(a.name, b.name);
        assert_eq!(a.wire_type, b.wire_type);
        assert_eq!(a.presence, b.presence);
    }
}

fn main() {
    same_block::<inline::Point, derived::Point>();
    same_block::<inline::User, derived::User>();
    same_block::<inline::Event, derived::Event>();
    same_block::<inline::Quoted, derived::Quoted>();

    assert_eq!(<inline::Point as VarlitBlock>::VERSION, 3);
    assert_eq!(<inline::Point as VarlitBlock>::ENDIAN, Some(Endian::Big));
    assert_eq!(<inline::Quoted as VarlitBlock>::ENDIAN, Some(Endian::Little));
    assert!(<inline::User as VarlitBlock>::IMMEDIATE);
    assert!(!<inline::Quoted as VarlitBlock>::IMMEDIATE);
    assert_eq!(
        <inline::Point as VarlitBlock>::KEYED_PLACEMENT,
        KeyedPlacement::Format
    );
    assert_eq!(
        <inline::User as VarlitBlock>::KEYED_PLACEMENT,
        KeyedPlacement::Log
    );
    assert_eq!(
        <inline::Quoted as VarlitBlock>::KEYED_PLACEMENT,
        KeyedPlacement::InPlace
    );
    assert!(!inline::InlineFormat::spec().keyed_block_in_place(2));
    assert!(derived::DerivedFormat::spec().keyed_block_in_place(4));
    assert!(inline::Event { value: 1 }.immediate_if());
    assert!(derived::Quoted { id: 1 }.immediate_if());

    let ids: Vec<u32> = <inline::User as VarlitBlock>::FIELDS
        .iter()
        .map(|field| field.id)
        .collect();
    assert_eq!(ids, [1, 2, 4, 7, 9]);
    let fields = <inline::User as VarlitBlock>::FIELDS;
    assert_eq!(fields[2].presence, FieldPresence::Required);
    assert_eq!(fields[3].presence, FieldPresence::Defaulted);
    assert_eq!(fields[4].presence, FieldPresence::Defaulted);

    // Both forms register: the format's schema hash covers the same blocks.
    assert_eq!(
        inline::InlineFormat::spec().block_identity(1),
        derived::DerivedFormat::spec().block_identity(1),
    );
    assert_eq!(
        inline::InlineFormat::spec().block_identity(2),
        derived::DerivedFormat::spec().block_identity(2),
    );
}
