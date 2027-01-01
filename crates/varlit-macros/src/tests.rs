// Unit tests of the macro parsers and emitters.

// Included by `lib.rs`, whose module it shares.

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    fn parse_inline_test_block(block: TokenStream2) -> Result<InlineBlock> {
        let parser = |input: ParseStream<'_>| parse_inline_block(input);
        syn::parse::Parser::parse2(parser, block)
    }

    #[test]
    fn immediate_declarations_reject_invalid_or_ambiguous_policies() {
        for tokens in [
            quote! { fixed B(id = 1, durability = eventually) { value: u64 } },
            quote! { fixed B(id = 1, durability = immediate, durability = deferred) { value: u64 } },
            quote! { fixed B(id = 1, immediate_if = first, immediate_if = second) { value: u64 } },
        ] {
            assert!(parse_inline_test_block(tokens).is_err());
        }
        for tokens in [
            quote! { #[varlit(id = 1, durability = "eventually")] struct B { value: u64 } },
            quote! { #[varlit(id = 1, durability = "immediate", durability = "deferred")] struct B { value: u64 } },
            quote! { #[varlit(id = 1, kind = "matrix", durability = "immediate")] struct B { value: u64 } },
        ] {
            assert!(expand_varlit_block(syn::parse2(tokens).unwrap()).is_err());
        }
    }

    /// Issue #89: one parser reads a block setting for both macros, so each
    /// takes the other's spelling and refuses what the other refuses.
    #[test]
    fn inline_blocks_and_derives_take_the_same_settings() {
        let inline = parse_inline_test_block(quote! {
            /// Documented.
            variable B(id = 1, version = 2, key = "id", endian = big, durability = "immediate") {
                #[varlit(field_id = 4)]
                id: u64,
                /// Documented.
                #[varlit(field_id = 9, default)]
                flags: u32,
                tail: u8 = default,
            }
        })
        .expect("inline block parses");
        assert_eq!(inline.docs.len(), 1);
        assert_eq!(inline.version, 2);
        assert_eq!(inline.key_fields.len(), 1);
        assert!(matches!(inline.endian, Some(EndianDecl::Big)));
        assert_eq!(inline.durability, Some(true));
        let ids: Vec<u32> = inline.fields.iter().map(|field| field.field_id).collect();
        assert_eq!(ids, [4, 9, 3]);
        assert!(!inline.fields[0].default);
        assert!(inline.fields[1].default && inline.fields[2].default);
        assert_eq!(inline.fields[1].docs.len(), 1);

        expand_varlit_block(
            syn::parse2(quote! {
                #[varlit(id = 1, kind = variable, key = [id], endian = big)]
                #[varlit(durability = immediate, immediate_if = hot)]
                struct B { id: u64 }
            })
            .unwrap(),
        )
        .expect("bare values on a derive");

        // `log_region` in both spellings, on an inline block and a derive.
        for tokens in [
            quote! { variable B(id = 1, log_region = own) { a: u64 } },
            quote! { variable B(id = 1, log_region = "shared") { a: u64 } },
        ] {
            parse_inline_test_block(tokens.clone()).expect("log_region parses");
        }
        for (tokens, own) in [
            (
                quote! { #[varlit(id = 1, log_region = own)] struct B { a: u64 } },
                true,
            ),
            (
                quote! { #[varlit(id = 1, log_region = "own")] struct B { a: u64 } },
                true,
            ),
            (
                quote! { #[varlit(id = 1, log_region = shared)] struct B { a: u64 } },
                false,
            ),
        ] {
            let source = expand_block_derive_source(tokens);
            assert!(
                source.contains(&format!("const OWN_LOG_REGION : bool = {own}")),
                "{source}"
            );
        }

        for tokens in [
            quote! { fixed B(id = 1, id = 2) { value: u64 } },
            quote! { fixed B(id = 1, version = 0) { value: u64 } },
            quote! { fixed B(id = 1, endian = middle) { value: u64 } },
            quote! { fixed B(id = 1, endian = big, endian = big) { value: u64 } },
            quote! { variable B(id = 1, key = [id], key = [id]) { id: u64 } },
            quote! { variable B(id = 1) { #[varlit(field_id = 0)] value: u64 } },
            quote! { variable B(id = 1) { #[varlit(field_id = 2)] a: u64, b: u64 } },
            quote! { variable B(id = 1) { #[varlit(default)] a: u64 = default } },
            quote! { variable B(id = 1) { #[varlit(skip)] a: u64 } },
            quote! { variable B(id = 1) { #[serde(skip)] a: u64 } },
            quote! { fixed B(id = 1) { #[varlit(default)] a: u64 } },
            quote! { #[varlit(endian = "big")] fixed B(id = 1) { a: u64 } },
            quote! { variable B(id = 1, log_region = private) { a: u64 } },
            quote! { variable B(id = 1, log_region = own, log_region = own) { a: u64 } },
            quote! { #[derive(Hash)] fixed B(id = 1) { a: u64 } },
        ] {
            assert!(parse_inline_test_block(tokens.clone()).is_err(), "{tokens}");
        }
        for tokens in [
            quote! { #[varlit(id = 1, id = 2)] struct B { value: u64 } },
            quote! { #[varlit(id = 1, version = 0)] struct B { value: u64 } },
            quote! { #[varlit(id = 1, kind = stream)] struct B { value: u64 } },
            quote! { #[varlit(id = 1, kind = "fixed", kind = "fixed")] struct B { value: u64 } },
            quote! { #[varlit(id = 1, endian = middle)] struct B { value: u64 } },
            quote! { #[varlit(id = 1, key = [])] struct B { value: u64 } },
            quote! { #[varlit(id = 1, key = [value, value])] struct B { value: u64 } },
            quote! { #[varlit(id = 1, key = "value")] #[varlit(key = "value")] struct B { value: u64 } },
            quote! { #[varlit(id = 1, kind = variable)] struct B { #[varlit(field_id = 1, field_id = 2)] value: u64 } },
            quote! { #[varlit(id = 1, kind = variable)] struct B { #[varlit(default, default)] value: u64 } },
            quote! { #[varlit(id = 1, log_region = "private")] struct B { value: u64 } },
            quote! { #[varlit(id = 1, log_region = own, log_region = shared)] struct B { value: u64 } },
        ] {
            assert!(
                expand_varlit_block(syn::parse2(tokens.clone()).unwrap()).is_err(),
                "{tokens}"
            );
        }
    }

    fn expand_block_derive_source(tokens: TokenStream2) -> String {
        expand_varlit_block(syn::parse2(tokens).expect("derive input parses"))
            .expect("derive expands")
            .to_string()
    }

    fn expand_format_source(tokens: TokenStream2) -> String {
        let input: FormatInput = syn::parse2(tokens).expect("format input parses");
        expand_format(input).to_string()
    }

    /// F36: the reader, the writer and BOTH generated traits carry the
    /// visibility the format was declared with. Emitting `pub` unconditionally
    /// made a non-`pub` format's handles reachable from outside the module the
    /// author put them in.
    #[test]
    fn declared_visibility_reaches_the_generated_record_api() {
        let rendered = expand_format_source(quote! {
            pub(crate) format Scoped {
                magic: b"SCOP";
                version: 1;
                endian: little;
                blocks {
                    fixed Point(id = 1) {
                        x: u32,
                    }
                }
            }
        });

        for item in [
            "pub (crate) struct Scoped",
            "pub (crate) trait ScopedRead",
            "pub (crate) trait ScopedWrite",
            "pub (crate) struct ScopedReader",
            "pub (crate) struct ScopedWriter",
        ] {
            assert!(
                rendered.contains(item),
                "expected `{item}` in the expansion"
            );
        }
        // The two traits are the ones a partial fix leaves behind: relaxing the
        // structs alone still exports `ScopedRead`/`ScopedWrite`.
        for leaked in [
            "pub trait ScopedRead",
            "pub trait ScopedWrite",
            "pub struct ScopedReader",
            "pub struct ScopedWriter",
        ] {
            assert!(
                !rendered.contains(leaked),
                "`{leaked}` ignores the declared visibility"
            );
        }
    }

    /// F36, layout surface: the typed layout reader/writer, the per-segment
    /// info and write types, and the caller-field structs they expose.
    #[test]
    fn declared_visibility_reaches_the_generated_layout_api() {
        let rendered = expand_format_source(quote! {
            pub(crate) format ScopedLayout {
                magic: b"SCPL";
                version: 1;
                endian: little;
                preset: none;

                layout {
                    file_header ScopedHeader {
                        bytes signature = b"SCP!";
                        u16 header_version = 1;
                    }

                    segment Chunk repeat until_eof {
                        lead_in ChunkLeadIn {
                            bytes tag = b"CHNK";
                            u32 kind;
                            i64 next_segment_offset =
                                finalize(target = segment_end, relative_to = after_lead_in);
                            i64 raw_data_offset =
                                finalize(target = raw_region_start, relative_to = after_lead_in);
                        }

                        metadata ChunkMetadata;
                        raw_region ChunkRaw;
                    }
                }
            }
        });

        for item in [
            "pub (crate) struct ScopedLayoutLayoutReader",
            "pub (crate) struct ScopedLayoutLayoutWriter",
            "pub (crate) struct ScopedLayoutScopedHeaderLayoutInfo",
            "pub (crate) struct ScopedLayoutChunkLayoutInfo",
            "pub (crate) struct ScopedLayoutChunkLayoutWrite",
            "pub (crate) struct ScopedLayoutChunkLayoutFields",
        ] {
            assert!(
                rendered.contains(item),
                "expected `{item}` in the expansion"
            );
        }
        for leaked in [
            "pub struct ScopedLayoutLayoutReader",
            "pub struct ScopedLayoutLayoutWriter",
            "pub struct ScopedLayoutChunkLayoutInfo",
            "pub struct ScopedLayoutChunkLayoutWrite",
        ] {
            assert!(
                !rendered.contains(leaked),
                "`{leaked}` ignores the declared visibility"
            );
        }
    }

    /// F36 control: a format declared `pub` still generates `pub` items, so the
    /// substitution threads the declaration through rather than narrowing
    /// everything.
    #[test]
    fn public_format_still_generates_public_handles() {
        let rendered = expand_format_source(quote! {
            pub format Open {
                magic: b"OPEN";
                version: 1;
                endian: little;
                blocks {
                    fixed Point(id = 1) {
                        x: u32,
                    }
                }
            }
        });

        for item in [
            "pub trait OpenRead",
            "pub trait OpenWrite",
            "pub struct OpenReader",
            "pub struct OpenWriter",
        ] {
            assert!(
                rendered.contains(item),
                "expected `{item}` in the expansion"
            );
        }
    }

    /// One ring setting: `ring_bytes` reaches the spec once, through
    /// `FormatSpec::with_ring_bytes`, whatever uses the ring; `ring_growth`
    /// and keyed storage's `change_budget` reach their setters.
    #[test]
    fn ring_options_emit_their_setters() {
        let rendered = expand_format_source(quote! {
            pub format Shared {
                magic: b"SHAR";
                version: 1;
                keyed_storage: in_place(change_budget = 8_388_608, free_space = 2%);
                ring_bytes: 4_194_304;
                ring_growth: 25;
                checkpoint_bytes: 1_048_576;
                dims { cell: u32, one: u32, }
                commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
                blocks {
                    matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) { v: u64, }
                    variable Entry(id = 2, key = [key]) { key: u64, }
                }
            }
        });
        assert_eq!(rendered.matches(". with_ring_bytes (4_194_304)").count(), 1);
        assert!(rendered.contains(". with_ring_growth_percent (25)"));
        assert!(rendered.contains(". with_checkpoint_bytes (1_048_576)"));
        assert!(rendered.contains(". with_change_budget (8_388_608)"));
        assert!(rendered.contains(". with_free_space_percent (2u16)"));
        assert!(!rendered.contains("matrix_ring_bytes"));
    }

    /// `max_transaction_bytes` reaches `with_transaction_limit` as a byte
    /// count with its compile-time floor, or as `Unbounded` for `inf`; a
    /// format without transactions refuses it, and so does a bad word.
    #[test]
    fn the_transaction_limit_emits_its_setter_or_is_refused() {
        let bytes = expand_format_source(quote! {
            pub format Limited {
                magic: b"LIMT";
                version: 1;
                commit: transaction_marker(explicit);
                max_transaction_bytes: 1_048_576;
                blocks { fixed Item(id = 1) { id: u64 } }
            }
        });
        assert!(bytes.contains(
            ". with_transaction_limit (:: varlit :: __core :: TransactionLimit :: Bytes (1_048_576))"
        ));
        assert!(bytes.contains("TransactionLimit :: MIN_BYTES"));
        let unbounded = expand_format_source(quote! {
            pub format Whole {
                magic: b"WHOL";
                version: 1;
                commit: transaction_marker(on_flush, linked);
                max_transaction_bytes: inf;
                blocks { fixed Item(id = 1) { id: u64 } }
            }
        });
        assert!(unbounded.contains(
            ". with_transaction_limit (:: varlit :: __core :: TransactionLimit :: Unbounded)"
        ));
        let plain = expand_format_source(quote! {
            pub format Plain {
                magic: b"PLAN";
                version: 1;
                commit: transaction_marker(explicit);
                blocks { fixed Item(id = 1) { id: u64 } }
            }
        });
        assert!(!plain.contains("with_transaction_limit"));
        let refused = |tokens: TokenStream2, message: &str| {
            let error = match syn::parse2::<FormatInput>(tokens) {
                Ok(_) => panic!("expected {message:?}"),
                Err(error) => error.to_string(),
            };
            assert!(error.contains(message), "{error}");
        };
        refused(
            quote! {
                pub format Footer {
                    magic: b"FOOT";
                    version: 1;
                    commit: record_footer;
                    max_transaction_bytes: 65_536;
                    blocks { fixed Item(id = 1) { id: u64 } }
                }
            },
            "max_transaction_bytes limits transactions",
        );
        refused(
            quote! {
                pub format Word {
                    magic: b"WORD";
                    version: 1;
                    commit: transaction_marker(explicit);
                    max_transaction_bytes: forever;
                    blocks { fixed Item(id = 1) { id: u64 } }
                }
            },
            "expected a byte count or inf",
        );
    }

    /// Ring options without a ring, and options out of range, are refused
    /// when the format is parsed.
    #[test]
    fn ring_options_are_refused_where_they_make_no_sense() {
        let refused = |tokens: TokenStream2, message: &str| {
            let error = match syn::parse2::<FormatInput>(tokens) {
                Ok(_) => panic!("expected {message:?}"),
                Err(error) => error.to_string(),
            };
            assert!(error.contains(message), "{error}");
        };
        refused(
            quote! {
                pub format NoRing {
                    magic: b"NORI";
                    version: 1;
                    ring_growth: 20;
                    blocks { fixed Item(id = 1) { id: u64 } }
                }
            },
            "ring_growth bounds the write-ahead ring of matrix blocks, keyed_storage or a log region",
        );
        refused(
            quote! {
                pub format Over {
                    magic: b"OVER";
                    version: 1;
                    keyed_storage: in_place;
                    ring_growth: 101;
                    blocks { variable Item(id = 1, key = [id]) { id: u64 } }
                }
            },
            "ring_growth is a percent of the file, 0 to 100",
        );
        refused(
            quote! {
                pub format NoRing {
                    magic: b"NORI";
                    version: 1;
                    checkpoint_bytes: 4_194_304;
                    blocks { fixed Item(id = 1) { id: u64 } }
                }
            },
            "checkpoint_bytes bounds the checkpoints of matrix blocks, keyed_storage or a log region",
        );
        refused(
            quote! {
                pub format Zero {
                    magic: b"ZERO";
                    version: 1;
                    keyed_storage: in_place;
                    checkpoint_bytes: 0;
                    blocks { variable Item(id = 1, key = [id]) { id: u64 } }
                }
            },
            "checkpoint_bytes must be at least 1",
        );
        for budget in [quote!(1_048_575), quote!(1_099_511_627_777)] {
            refused(
                quote! {
                    pub format Budget {
                        magic: b"BUDG";
                        version: 1;
                        keyed_storage: in_place(change_budget = #budget);
                        blocks { variable Item(id = 1, key = [id]) { id: u64 } }
                    }
                },
                "change_budget must be 1 MiB to 1 TiB",
            );
        }
        refused(
            quote! {
                pub format Twice {
                    magic: b"TWIC";
                    version: 1;
                    keyed_storage: in_place(change_budget = 1_048_576, change_budget = 2_097_152);
                    blocks { variable Item(id = 1, key = [id]) { id: u64 } }
                }
            },
            "duplicate change_budget",
        );
    }

    /// `log_storage: region` and `linear` reach the spec through its setter,
    /// before the schema hash is computed; no declaration emits nothing, so
    /// the spec keeps its default, `LogStorage::Auto`.
    #[test]
    fn a_log_region_declaration_emits_its_setter() {
        let format = |log_storage: TokenStream2| {
            expand_format_source(quote! {
                pub format Logged {
                    magic: b"LOGR";
                    version: 1;
                    schema_hash: computed;
                    keyed_storage: in_place;
                    #log_storage
                    blocks {
                        variable Entry(id = 1, key = [key]) { key: u64, }
                        fixed Event(id = 2) { at: u64, }
                    }
                }
            })
        };
        let setter = ". with_log_storage (:: varlit :: __core :: LogStorage :: Region)";
        let declared = format(quote!(log_storage: region;));
        assert_eq!(declared.matches(setter).count(), 1);
        let set = declared.find(setter).expect("the setter");
        let hashed = declared
            .find(". with_computed_schema_hash ()")
            .expect("the computed hash");
        assert!(set < hashed, "the hash must cover the declaration");
        let linear = format(quote!(log_storage: linear;));
        let linear_setter = ". with_log_storage (:: varlit :: __core :: LogStorage :: Linear)";
        assert_eq!(linear.matches(linear_setter).count(), 1);
        let set = linear.find(linear_setter).expect("the setter");
        let hashed = linear
            .find(". with_computed_schema_hash ()")
            .expect("the computed hash");
        assert!(set < hashed, "the hash must cover the declaration");
        assert!(!format(quote!()).contains("with_log_storage"));
    }

    /// A log region without a computed schema hash, of an unknown kind or
    /// declared twice is refused when the format is parsed. A log-only
    /// format declares one: its region brings a ring of its own, and so do
    /// `ring_bytes`, `ring_growth` and `checkpoint_bytes` then bound something.
    #[test]
    fn a_log_region_declaration_is_refused_where_it_cannot_hold() {
        let refused = |tokens: TokenStream2, message: &str| {
            let error = match syn::parse2::<FormatInput>(tokens) {
                Ok(_) => panic!("expected {message:?}"),
                Err(error) => error.to_string(),
            };
            assert!(error.contains(message), "{error}");
        };
        syn::parse2::<FormatInput>(quote! {
            pub format LogOnly {
                magic: b"LOGO";
                version: 1;
                schema_hash: computed;
                log_storage: region;
                ring_bytes: 1_048_576;
                ring_growth: 20;
                checkpoint_bytes: 65_536;
                blocks { fixed Item(id = 1) { id: u64 } }
            }
        })
        .expect("a log-only format with a log region and its ring");
        refused(
            quote! {
                pub format Unpinned {
                    magic: b"UNPI";
                    version: 1;
                    keyed_storage: in_place;
                    log_storage: region;
                    blocks { variable Item(id = 1, key = [id]) { id: u64 } }
                }
            },
            "log_storage: region requires schema_hash: computed",
        );
        refused(
            quote! {
                pub format Unknown {
                    magic: b"UNKN";
                    version: 1;
                    schema_hash: computed;
                    keyed_storage: in_place;
                    log_storage: heap;
                    blocks { variable Item(id = 1, key = [id]) { id: u64 } }
                }
            },
            "expected linear (the append log) or region",
        );
        refused(
            quote! {
                pub format Twice {
                    magic: b"TWIC";
                    version: 1;
                    schema_hash: computed;
                    keyed_storage: in_place;
                    log_storage: region;
                    log_storage: linear;
                    blocks { variable Item(id = 1, key = [id]) { id: u64 } }
                }
            },
            "duplicate varlit_format key",
        );
    }

    /// `hash_chain:` reaches the spec through its setter before the schema
    /// hash is computed, and a block's `hash_chain = off` reaches its type.
    #[test]
    fn a_hash_chain_declaration_emits_its_setters() {
        let format = |chain: TokenStream2| {
            expand_format_source(quote! {
                pub format Chained {
                    magic: b"CHAI";
                    version: 1;
                    schema_hash: computed;
                    commit: transaction_marker(on_flush);
                    #chain
                    blocks {
                        fixed Event(id = 1) { at: u64, }
                        fixed Noise(id = 2, hash_chain = off) { at: u64, }
                    }
                }
            })
        };
        for (decl, setter) in [
            (
                quote!(hash_chain: sha256;),
                ". with_hash_chain (:: varlit :: __core :: HashChain :: SHA256)",
            ),
            (
                quote!(hash_chain: hmac_sha256;),
                ". with_hash_chain (:: varlit :: __core :: HashChain :: HMAC_SHA256)",
            ),
            (
                quote!(hash_chain: custom(200);),
                ". with_hash_chain (:: varlit :: __core :: HashChain :: custom (200))",
            ),
        ] {
            let declared = format(decl);
            let set = declared.find(setter).expect("the setter");
            let hashed = declared
                .find(". with_computed_schema_hash ()")
                .expect("the computed hash");
            assert!(set < hashed, "the hash must cover the declaration");
            assert!(declared.contains("hash_chain = \"off\""), "{declared}");
        }
        assert!(!format(quote!()).contains("with_hash_chain"));

        let derived = expand_block_derive_source(quote! {
            #[varlit(id = 3, hash_chain = off)]
            struct Quiet { at: u64 }
        });
        assert!(
            derived.contains("const HASH_CHAIN : bool = false"),
            "{derived}"
        );
        let derived = expand_block_derive_source(quote! {
            #[varlit(id = 3)]
            struct Loud { at: u64 }
        });
        assert!(!derived.contains("HASH_CHAIN"));
    }

    /// A hash chain without a computed schema hash, with a reserved custom
    /// id, of an unknown function, or a block setting other than on or off
    /// is refused when parsed.
    #[test]
    fn a_hash_chain_declaration_is_refused_where_it_cannot_hold() {
        let refused = |tokens: TokenStream2, message: &str| {
            let error = match syn::parse2::<FormatInput>(tokens) {
                Ok(_) => panic!("expected {message:?}"),
                Err(error) => error.to_string(),
            };
            assert!(error.contains(message), "{error}");
        };
        refused(
            quote! {
                pub format Unpinned {
                    magic: b"UNPI";
                    version: 1;
                    hash_chain: sha256;
                    blocks { fixed Item(id = 1) { id: u64 } }
                }
            },
            "hash_chain requires schema_hash: computed",
        );
        refused(
            quote! {
                pub format Reserved {
                    magic: b"RESE";
                    version: 1;
                    schema_hash: computed;
                    hash_chain: custom(7);
                    blocks { fixed Item(id = 1) { id: u64 } }
                }
            },
            "custom hash ids run from 128 to 255",
        );
        refused(
            quote! {
                pub format Unknown {
                    magic: b"UNKN";
                    version: 1;
                    schema_hash: computed;
                    hash_chain: md5;
                    blocks { fixed Item(id = 1) { id: u64 } }
                }
            },
            "expected sha256, hmac_sha256, or custom(N)",
        );
        refused(
            quote! {
                pub format Maybe {
                    magic: b"MAYB";
                    version: 1;
                    schema_hash: computed;
                    hash_chain: sha256;
                    blocks { fixed Item(id = 1, hash_chain = sometimes) { id: u64 } }
                }
            },
            "expected on or off",
        );
    }

    ///  regression: `IDENT: ::varlit::…` merges the type-ascription
    /// colon with the leading `::` into a 3-colon run, whose leading-ness the
    /// first-colon latch misjudges (it follows an ident). Rust has no `:::`
    /// token, so the final `::` of a 3+ colon run always begins an absolute
    /// path and must be rewritten. This is the pervasive generated shape
    /// (`const WIRE_TYPE: ::varlit::__core::WireType`, typed fn params, trait
    /// bounds, struct-literal fields) that the original fix missed.
    #[test]
    fn rebrand_rewrites_absolute_paths_after_type_ascription_colon() {
        let facade = quote!(::vv);
        let tokens = quote! {
            const WIRE_TYPE: ::varlit::__core::WireType =
                ::varlit::__core::WireType::Fixed;
            static SPEC: ::varlit::__core::FormatSpec = make();
            fn probe<T: ::varlit::__core::VarlitBlock>(
                spec: ::varlit::__core::FormatSpec,
            ) -> u32
            where
                T: ::varlit::__core::VarlitKeyedBlock,
            {
                let descriptor = Descriptor {
                    kind: ::varlit::__core::BlockKind::Fixed,
                };
                let bound: ::varlit::__core::WireType = descriptor.kind.wire();
                <T as ::varlit::__core::VarlitBlock>::ID
            }
        };
        let rebranded = rebrand_facade_tokens(tokens, &facade).to_string();
        assert!(
            !rebranded.contains("varlit"),
            "unrewritten facade path survived: {rebranded}"
        );
        assert!(rebranded.contains("WIRE_TYPE : :: vv :: __core :: WireType"));
        assert!(rebranded.contains("spec : :: vv :: __core :: FormatSpec"));
        assert!(rebranded.contains("T : :: vv :: __core :: VarlitKeyedBlock"));
        assert!(rebranded.contains("kind : :: vv :: __core :: BlockKind"));
        assert!(rebranded.contains("< T as :: vv :: __core :: VarlitBlock > :: ID"));
    }

    /// user tokens that merely contain the ident `varlit` without a
    /// leading `::` (field access, relative paths, qualified-path members,
    /// strings) survive the rewrite unchanged.
    #[test]
    fn rebrand_leaves_non_facade_tokens_alone() {
        let facade = quote!(::vv);
        let tokens = quote! {
            fn probe(value: crate::varlit::Local, other: some::varlit::Path) {
                let _ = value.varlit;
                let _ = <T as Trait>::varlit;
                let _ = "::varlit::__core";
            }
        };
        let rebranded = rebrand_facade_tokens(tokens.clone(), &facade).to_string();
        assert_eq!(rebranded, tokens.to_string());
    }

    /// the rewrite recurses into delimited groups.
    #[test]
    fn rebrand_recurses_into_groups() {
        let facade = quote!(::renamed_facade);
        let tokens = quote! {
            fn body() -> ::varlit::__core::Result<()> {
                ::core::result::Result::Ok(::varlit::__core::noop())
            }
        };
        let rebranded = rebrand_facade_tokens(tokens, &facade).to_string();
        assert!(rebranded.contains(":: renamed_facade :: __core :: Result"));
        assert!(rebranded.contains(":: renamed_facade :: __core :: noop"));
        assert!(rebranded.contains(":: core :: result :: Result :: Ok"));
        assert!(!rebranded.contains(":: varlit"));
    }

    /// Issue #80: a relative facade path replaces `::varlit` together with its
    /// leading `::`, so `vv`, `crate::deps::varlit` and re-export paths stay
    /// relative in every position, including after a type-ascription colon
    /// and inside a qualified path.
    #[test]
    fn rebrand_substitutes_a_relative_facade_path() {
        let tokens = quote! {
            const WIRE_TYPE: ::varlit::__core::WireType = ::varlit::__core::WireType::Fixed;
            fn probe<T: ::varlit::__core::VarlitBlock>() -> u32 {
                <T as ::varlit::__core::VarlitBlock>::ID
            }
        };
        let rebranded = rebrand_facade_tokens(tokens.clone(), &quote!(vv)).to_string();
        assert!(!rebranded.contains("varlit"), "{rebranded}");
        assert!(
            rebranded.contains(
                "WIRE_TYPE : vv :: __core :: WireType = vv :: __core :: WireType :: Fixed"
            )
        );
        assert!(rebranded.contains("< T : vv :: __core :: VarlitBlock >"));
        assert!(rebranded.contains("< T as vv :: __core :: VarlitBlock > :: ID"));

        let nested_tokens = rebrand_facade_tokens(tokens, &quote!(crate::deps::facade));
        let nested = nested_tokens.to_string();
        assert!(!nested.contains("varlit"), "{nested}");
        assert!(nested.contains("WIRE_TYPE : crate :: deps :: facade :: __core :: WireType"));
        assert!(nested.contains("< T as crate :: deps :: facade :: __core :: VarlitBlock >"));
        // The rewritten stream still parses as the items it was.
        syn::parse2::<syn::File>(nested_tokens).expect("rebranded tokens parse");
    }

    /// Issue #80: `rebrand_facade` is a no-op without a declared path and
    /// substitutes the declared `syn::Path` otherwise.
    #[test]
    fn rebrand_facade_applies_only_a_declared_path() {
        let tokens = quote!(impl ::varlit::__core::VarlitBlock for Foo {});
        assert_eq!(
            rebrand_facade(tokens.clone(), None).to_string(),
            tokens.to_string()
        );
        let path: syn::Path = syn::parse_quote!(::vv);
        assert_eq!(
            rebrand_facade(tokens, Some(&path)).to_string(),
            quote!(impl ::vv::__core::VarlitBlock for Foo {}).to_string()
        );
    }

    /// Issue #80: the `crate` setting takes a path; a string, a literal or a
    /// path with generic arguments is refused with the expected form named.
    #[test]
    fn facade_path_accepts_paths_only() {
        let parse = |tokens: TokenStream2| syn::parse::Parser::parse2(parse_facade_path, tokens);
        for tokens in [
            quote!(vv),
            quote!(::vv),
            quote!(crate::deps::varlit),
            quote!(self::x),
        ] {
            assert!(parse(tokens.clone()).is_ok(), "{tokens}");
        }
        for (tokens, needle) in [
            (quote!("vv"), "string form is not supported"),
            (quote!(1), "expected a path to the varlit facade"),
            (quote!(vv<u8>), "unexpected token"),
        ] {
            let error = parse(tokens.clone()).expect_err("refused").to_string();
            assert!(error.contains(needle), "{tokens}: {error}");
        }
    }

    /// Issue #80: the derive accepts `crate = path` in its helper attribute,
    /// rewrites its output with it, and refuses a second one.
    #[test]
    fn derive_crate_setting_rewrites_and_rejects_duplicates() {
        let expanded = expand_varlit_block(syn::parse_quote! {
            #[varlit(id = 1, crate = vv)]
            struct B { value: u64 }
        })
        .expect("derive with crate path expands")
        .to_string();
        assert!(
            expanded.contains("impl vv :: __core :: VarlitBlock for B"),
            "{expanded}"
        );
        assert!(!expanded.contains(":: varlit ::"), "{expanded}");

        let default = expand_varlit_block(syn::parse_quote! {
            #[varlit(id = 1)]
            struct B { value: u64 }
        })
        .unwrap()
        .to_string();
        assert!(default.contains("impl :: varlit :: __core :: VarlitBlock for B"));

        for tokens in [
            quote! { #[varlit(id = 1, crate = vv, crate = ww)] struct B { value: u64 } },
            quote! { #[varlit(id = 1, crate = vv)] #[varlit(crate = vv)] struct B { value: u64 } },
        ] {
            let error = expand_varlit_block(syn::parse2(tokens).unwrap()).expect_err("duplicate");
            assert!(error.to_string().contains("duplicate varlit crate path"));
        }
        let error = expand_varlit_block(syn::parse_quote! {
            #[varlit(id = 1, crate = "vv")]
            struct B { value: u64 }
        })
        .expect_err("string form");
        assert!(error.to_string().contains("string form is not supported"));
    }

    /// Issue #80: `crate: path;` in `varlit_format!` is parsed next to the
    /// header settings, forwarded to the derive of every inline block (matrix
    /// blocks included) and refused when given twice.
    #[test]
    fn format_crate_setting_reaches_inline_block_derives() {
        let input: FormatInput = syn::parse2(quote! {
            pub format Grid {
                crate: crate::deps::facade;
                magic: b"GRID";
                version: 1;
                dims { row: u32, col: u32, }
                commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
                blocks {
                    matrix Cell(id = 1, dims = [row, col], category = data) { value: u64, }
                    fixed Point(id = 2) { x: u32 }
                }
            }
        })
        .expect("format with crate path parses");
        let path = input.crate_path.clone().expect("crate path recorded");
        let rendered = rebrand_facade(expand_format(input), Some(&path)).to_string();
        assert_eq!(
            rendered
                .matches("# [varlit (crate = crate :: deps :: facade)]")
                .count(),
            2,
            "{rendered}"
        );
        assert!(rendered.contains(
            "# [derive (Clone , Debug , PartialEq , crate :: deps :: facade :: VarlitBlock)]"
        ));
        assert!(
            !rendered.contains("varlit :: __core"),
            "unrewritten facade path"
        );

        let duplicate = syn::parse2::<FormatInput>(quote! {
            pub format Twice {
                crate: vv;
                magic: b"TWIC";
                crate: vv;
                version: 1;
                blocks { fixed Point(id = 1) { x: u32 } }
            }
        });
        let error = duplicate
            .err()
            .expect("duplicate crate refused")
            .to_string();
        assert!(
            error.contains("duplicate varlit_format key \"crate\""),
            "{error}"
        );

        let string = syn::parse2::<FormatInput>(quote! {
            pub format Str {
                crate: "vv";
                magic: b"STRS";
                version: 1;
                blocks { fixed Point(id = 1) { x: u32 } }
            }
        });
        let error = string.err().expect("string refused").to_string();
        assert!(error.contains("string form is not supported"), "{error}");
    }

    #[test]
    fn generated_batch_method_uses_plural_and_borrowed_iterator() {
        let block = parse_inline_test_block(quote! {
            variable Frame(id = 1) { payload: Vec<u8> }
        })
        .expect("variable block should parse");
        let (_, api) = high_cardinality_api_tokens(
            &syn::parse_quote!(pub),
            &format_ident!("Test"),
            &[block],
            false,
        );
        let tokens = api.to_string();

        assert!(tokens.contains("push_frames"));
        assert!(tokens.contains("BatchOptions"));
        assert!(tokens.contains("BatchAppendInfo"));
        assert!(tokens.contains("BatchAppendError"));
        assert!(tokens.contains("Borrow < Frame >"));
        assert!(tokens.contains("push_iter :: < Frame , _ >"));
    }

    #[test]
    fn native_writer_batch_methods_skip_keyed_chains_and_name_clashes() {
        let block = |tokens| parse_inline_test_block(tokens).expect("block should parse");
        let api = |blocks: &[InlineBlock], keyed_offset_chain| {
            typed_api_tokens(
                &syn::parse_quote!(pub),
                &format_ident!("Test"),
                blocks,
                None,
                &[],
                false,
                keyed_offset_chain,
            )
            .to_string()
        };

        let frame = || block(quote! { variable Frame(id = 1) { payload: Vec<u8> } });
        let tokens = api(&[frame()], false);
        assert!(tokens.contains("fn push_frames <"));
        assert!(tokens.contains("fn push_frames_in <"));
        assert!(tokens.contains("push_iter :: < Frame , _ >"));
        assert!(tokens.contains("push_batch :: < Frame , _ >"));
        assert!(tokens.contains("fn lend_batch_buffer"));
        assert!(tokens.contains("fn take_batch_buffer"));

        // A keyed block keeps its batch methods unless the format chains
        // records by key.
        let item = block(quote! { variable Item(id = 2, key = [id]) { id: u64 } });
        assert!(api(std::slice::from_ref(&item), false).contains("fn push_items_in <"));
        let chained = api(&[frame(), item], true);
        assert!(chained.contains("fn push_frames_in <"));
        assert!(!chained.contains("fn push_items"));

        // `push_frames` is the single push of a block named `Frames`, and
        // `push_frames_in` the single push of a block named `FramesIn`.
        let frames = block(quote! { variable Frames(id = 3) { payload: Vec<u8> } });
        let clash = api(&[frame(), frames], false);
        // The single push: write trait, its implementation, inherent method.
        assert_eq!(clash.matches("fn push_frames (").count(), 3);
        assert!(!clash.contains("fn push_frames <"));
        assert!(!clash.contains("fn push_frames_in <"));
        let frames_in = block(quote! { variable FramesIn(id = 4) { payload: Vec<u8> } });
        let clash = api(&[frame(), frames_in], false);
        assert_eq!(clash.matches("fn push_frames_in (").count(), 3);
        assert!(!clash.contains("fn push_frames <"));
        assert!(!clash.contains("fn push_frames_in <"));
    }

    #[test]
    fn keyed_blocks_generate_a_stream_reader() {
        let block = parse_inline_test_block(quote! {
            variable Item(id = 1, key = [id]) { id: u64 }
        })
        .expect("a keyed block should parse");
        let (constructors, api) = high_cardinality_api_tokens(
            &syn::parse_quote!(pub),
            &format_ident!("Test"),
            &[block],
            false,
        );
        let tokens = format!("{constructors} {api}");

        assert!(tokens.contains("TestStreamReader"));
    }

    #[test]
    fn parses_matrix_format_syntax() {
        let input = syn::parse2::<FormatInput>(quote! {
            pub format AnalysisFormat {
                magic: b"ANALYSIS";
                version: 1;
                limits: trusted_unbounded;
                endian: little;
                schema_hash: computed;
                extension: "vrv";

                dims {
                    n_scans: u32,
                    n_channels: u32,
                }

                commit: cell_bitmap {
                    keyspace = [scan, ch];
                    categories = [analysis];
                    singles = [master_grid];
                    per_channel = [threshold];
                };

                aux {
                    thumbnail: 64,
                }

                blocks {
                    matrix AnalysisCell(id = 10, dims = [scan, ch], category = analysis) {
                        value: u32,
                    }
                }
            }
        })
        .expect("matrix format syntax should parse");

        assert_eq!(input.dims.len(), 2);
        assert!(input.matrix_commit.is_some());
        assert_eq!(input.matrix_aux.len(), 1);
        assert_eq!(input.inline_blocks.len(), 1);
        assert!(matches!(
            input.inline_blocks[0].kind,
            InlineBlockKind::Matrix(_)
        ));
    }
}
