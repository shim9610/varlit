// Tokens for the typed file API of a format.

// Included by `format_emit.rs`, whose module it shares.

pub(super) fn typed_api_tokens(
    vis: &Visibility,
    format_name: &Ident,
    blocks: &[InlineBlock],
    matrix_commit: Option<&MatrixCommit>,
    matrix_aux: &[MatrixAux],
    keyed_storage: bool,
    keyed_offset_chain: bool,
) -> TokenStream2 {
    let reader_name = format_ident!("{}Reader", format_name);
    let writer_name = format_ident!("{}Writer", format_name);
    let read_trait = format_ident!("{}Read", format_name);
    let write_trait = format_ident!("{}Write", format_name);
    let spec_check = from_inner_spec_check(format_name);

    let append_blocks: Vec<_> = blocks
        .iter()
        .filter(|block| !matches!(&block.kind, InlineBlockKind::Matrix(_)))
        .collect();
    let matrix_blocks: Vec<_> = blocks
        .iter()
        .filter(|block| matches!(&block.kind, InlineBlockKind::Matrix(_)))
        .collect();

    let stored_keyed: Vec<_> = append_blocks
        .iter()
        .filter(|block| !block.key_fields.is_empty())
        .copied()
        .collect();
    // With keyed storage, keyed blocks live in the record heap: they get
    // put/get/remove methods and none of the log's append, scan or tail-map
    // machinery. Without it, and for a block that declares
    // `keyed_storage = log`, they are log blocks like any other.
    let in_place = |block: &InlineBlock| {
        keyed_storage
            && !block.key_fields.is_empty()
            && !matches!(&block.keyed_placement, Some((KeyedPlacementDecl::Log, _)))
    };
    let append_blocks: Vec<&InlineBlock> = append_blocks
        .into_iter()
        .filter(|block| !in_place(block))
        .collect();
    let keyed_blocks: Vec<&InlineBlock> = append_blocks
        .iter()
        .filter(|block| !block.key_fields.is_empty())
        .copied()
        .collect();
    let stored_keyed: Vec<&InlineBlock> = stored_keyed
        .into_iter()
        .filter(|block| in_place(block))
        .collect();
    let keyed_storage_writer_methods = stored_keyed
        .iter()
        .flat_map(|block| keyed_storage_methods(block, true));
    let keyed_storage_reader_methods = stored_keyed
        .iter()
        .flat_map(|block| keyed_storage_methods(block, false));
    // Statistics of the record heap, on the handles of formats that have one.
    let keyed_storage_stats_method = if keyed_storage {
        quote! {
            /// What the keyed storage holds, as this handle sees it; see
            /// `VarlitFile::keyed_storage_stats`.
            pub fn keyed_storage_stats(
                &self,
            ) -> ::varlit::__core::Result<::varlit::__core::KeyedStorageStats> {
                self.inner.keyed_storage_stats()
            }
        }
    } else {
        quote!()
    };
    // the writer owns no keyed tail state of its own. Every keyed
    // mutation routes through the byte-keyed resident cache inside
    // `VarlitFile`, so the only step after an authoritative append is an
    // insert into a `HashMap<Vec<u8>, u64>` slot reserved before it - no
    // user-defined `Hash`, `Eq` or `Clone` can run after publication, and no
    // per-writer map has to be translated after a record replacement moves
    // offsets (the file invalidates its own cache there).
    //
    // Construction primes a bounded cache backed by a private scratch index.
    // A full cache spills before append; its budget does not cap key count.
    let writer_tail_primes = keyed_blocks.iter().map(|block| {
        let ty = &block.name;
        quote!(inner.prime_keyed_tails::<#ty>()?;)
    });
    // A format with no keyed block primes nothing, so the binding must not be
    // `mut` there.
    let writer_inner_binding = if keyed_blocks.is_empty() {
        quote!(inner)
    } else {
        quote!(mut inner)
    };
    // documentation only. Construction primes one keyed-tail map per
    // keyed block type and each priming pass walks the whole resident index,
    // so the cost is Theta(M*N) and the retained cache can reach roughly
    // M * `keyed_tail` because that ceiling is per block id, not per file.
    // That is the documented behaviour of the resident (non-PB) path rather
    // than a contract violation, so the generated pages say it out loud and
    // point high-cardinality formats at the bounded keyed storage design.
    let writer_doc = generated_writer_doc(format_name, &keyed_blocks);
    let writer_construction_doc = generated_writer_construction_doc(&keyed_blocks);

    let reader_inherent_methods = append_blocks.iter().flat_map(|block| reader_methods(block));
    let reader_trait_methods = append_blocks
        .iter()
        .flat_map(|block| reader_trait_methods(block));
    let reader_trait_impl_methods = append_blocks
        .iter()
        .flat_map(|block| reader_trait_impl_methods(block));
    let writer_inherent_methods = append_blocks.iter().flat_map(|block| writer_methods(block));
    // A batch push keeps no key links, so a keyed block gets none when the
    // format chains records by key. A block whose `push_<blocks>` or
    // `push_<blocks>_in` is another block's `push_<block>`, or another
    // block's batch method, gets none either: the name would be defined
    // twice.
    let singular_names: Vec<String> = append_blocks
        .iter()
        .map(|block| singular_method_name(&block.name))
        .collect();
    let batch_names = |block: &InlineBlock| {
        let plural = plural_method_name(&block.name);
        [format!("{plural}_in"), plural]
    };
    let all_batch_names: Vec<String> = append_blocks
        .iter()
        .flat_map(|block| batch_names(block))
        .collect();
    let writer_batch_methods = append_blocks
        .iter()
        .filter(|block| !(keyed_offset_chain && !block.key_fields.is_empty()))
        .filter(|block| {
            batch_names(block).iter().all(|name| {
                !singular_names.contains(name)
                    && all_batch_names
                        .iter()
                        .filter(|other| *other == name)
                        .count()
                        == 1
            })
        })
        .flat_map(|block| writer_batch_methods(block));
    let writer_trait_methods = append_blocks
        .iter()
        .flat_map(|block| writer_trait_methods(block));
    let writer_trait_impl_methods = append_blocks
        .iter()
        .flat_map(|block| writer_trait_impl_methods(block));

    let matrix_reader_inherent_methods =
        matrix_reader_methods(&matrix_blocks, matrix_commit, MatrixMethodTarget::Inherent);
    let matrix_reader_trait_methods =
        matrix_reader_methods(&matrix_blocks, matrix_commit, MatrixMethodTarget::Trait);
    let matrix_reader_trait_impl_methods =
        matrix_reader_methods(&matrix_blocks, matrix_commit, MatrixMethodTarget::TraitImpl);
    let matrix_writer_inherent_methods =
        matrix_writer_methods(&matrix_blocks, matrix_commit, MatrixMethodTarget::Inherent);
    let matrix_writer_trait_methods =
        matrix_writer_methods(&matrix_blocks, matrix_commit, MatrixMethodTarget::Trait);
    let matrix_writer_trait_impl_methods =
        matrix_writer_methods(&matrix_blocks, matrix_commit, MatrixMethodTarget::TraitImpl);
    let matrix_reader_aux_inherent_methods =
        matrix_reader_aux_methods(matrix_aux, MatrixMethodTarget::Inherent);
    let matrix_reader_aux_trait_methods =
        matrix_reader_aux_methods(matrix_aux, MatrixMethodTarget::Trait);
    let matrix_reader_aux_trait_impl_methods =
        matrix_reader_aux_methods(matrix_aux, MatrixMethodTarget::TraitImpl);
    let matrix_writer_aux_inherent_methods =
        matrix_writer_aux_methods(matrix_aux, MatrixMethodTarget::Inherent);
    let matrix_writer_aux_trait_methods =
        matrix_writer_aux_methods(matrix_aux, MatrixMethodTarget::Trait);
    let matrix_writer_aux_trait_impl_methods =
        matrix_writer_aux_methods(matrix_aux, MatrixMethodTarget::TraitImpl);

    quote! {
        #vis trait #read_trait {
            #(#reader_trait_methods)*
            #matrix_reader_trait_methods
            #matrix_reader_aux_trait_methods
        }

        #vis trait #write_trait {
            #(#writer_trait_methods)*
            #matrix_writer_trait_methods
            #matrix_writer_aux_trait_methods

            fn commit(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome>;
            fn commit_durable(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome>;
            fn flush(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome>;
            fn sync(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome>;
        }

        #[derive(Debug)]
        #vis struct #reader_name {
            inner: ::varlit::__core::VarlitReader,
        }

        impl #reader_name {
            /// Wraps an open `VarlitReader`. Refuses a handle opened with
            /// another format's spec: another magic (`Error::InvalidMagic`)
            /// or another computed schema hash
            /// (`Error::SchemaHashMismatch`), whose records this reader would
            /// decode as the wrong blocks. Read limits may differ.
            pub fn from_inner(
                inner: ::varlit::__core::VarlitReader,
            ) -> ::varlit::__core::Result<Self> {
                #spec_check
                ::core::result::Result::Ok(Self { inner })
            }

            pub fn follow(&mut self) -> ::varlit::__core::Result<u64> { self.inner.follow() }
            pub fn matrix_generation(&self) -> Option<u64> { self.inner.matrix_generation() }

            pub fn into_inner(self) -> ::varlit::__core::VarlitReader {
                self.inner
            }

            /// The `VarlitReader` this wrapper holds, borrowed rather than
            /// consumed.
            pub fn inner(&self) -> &::varlit::__core::VarlitReader {
                &self.inner
            }

            pub fn spec(&self) -> ::varlit::__core::FormatSpec {
                self.inner.spec()
            }

            pub fn path(&self) -> &::std::path::Path {
                self.inner.path()
            }

            #(#reader_inherent_methods)*
            #(#keyed_storage_reader_methods)*
            #keyed_storage_stats_method
            #matrix_reader_inherent_methods
            #matrix_reader_aux_inherent_methods
        }

        impl #read_trait for #reader_name {
            #(#reader_trait_impl_methods)*
            #matrix_reader_trait_impl_methods
            #matrix_reader_aux_trait_impl_methods
        }

        #[doc = #writer_doc]
        #[derive(Debug)]
        #vis struct #writer_name {
            inner: ::varlit::__core::VarlitWriter,
        }

        impl #writer_name {
            #[doc = #writer_construction_doc]
            pub fn from_inner(
                #writer_inner_binding: ::varlit::__core::VarlitWriter,
            ) -> ::varlit::__core::Result<Self> {
                #spec_check
                #(#writer_tail_primes)*
                ::core::result::Result::Ok(Self { inner })
            }

            pub fn matrix_generation(&self) -> Option<u64> {self.inner.matrix_generation()}

            pub fn into_inner(self) -> ::varlit::__core::VarlitWriter {
                self.inner
            }

            pub fn spec(&self) -> ::varlit::__core::FormatSpec {
                self.inner.spec()
            }

            pub fn path(&self) -> &::std::path::Path {
                self.inner.path()
            }

            pub fn commit(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome> {
                self.inner.commit()
            }

            pub fn commit_durable(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome> {
                self.inner.commit_durable()
            }

            pub fn flush(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome> {
                self.inner.flush()
            }

            pub fn sync(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome> {
                self.inner.sync()
            }

            /// Syncs, then puts everything published in place and empties
            /// the write-ahead ring; see `VarlitFile::checkpoint`.
            pub fn checkpoint(&mut self) -> ::varlit::__core::Result<()> {
                self.inner.checkpoint()
            }

            pub fn immediate(&mut self) -> ::varlit::__core::Result<()> {
                self.inner.immediate()
            }

            pub fn set_immediate_policy(&mut self, policy: ::varlit::__core::ImmediatePolicy) -> ::varlit::__core::Result<()> {
                self.inner.set_immediate_policy(policy)
            }

            /// Lends the writer a staging buffer for the `push_<blocks>`
            /// batch methods and returns the one lent before. The buffer is
            /// the caller's allocation: the writer never allocates one and
            /// never grows this one. Its whole capacity is used.
            pub fn lend_batch_buffer(
                &mut self,
                buffer: ::std::vec::Vec<u8>,
            ) -> ::core::option::Option<::std::vec::Vec<u8>> {
                self.inner.lend_batch_buffer(buffer)
            }

            /// Takes back the lent staging buffer: the same allocation.
            pub fn take_batch_buffer(&mut self) -> ::core::option::Option<::std::vec::Vec<u8>> {
                self.inner.take_batch_buffer()
            }

            /// The `VarlitWriter` this wrapper holds, borrowed rather than
            /// consumed. `into_inner` takes `self` and ends the wrapper, which
            /// makes every `&mut self` entry point below it unreachable from a
            /// writer still being written through.
            pub fn inner_mut(&mut self) -> &mut ::varlit::__core::VarlitWriter {
                &mut self.inner
            }

            /// The `VarlitWriter` this wrapper holds, borrowed for reading.
            pub fn inner(&self) -> &::varlit::__core::VarlitWriter {
                &self.inner
            }

            /// Reads a block out of the editable header region.
            pub fn read_header_block<T: ::varlit::__core::VarlitBlock>(
                &self,
                out: &mut T,
            ) -> ::varlit::__core::Result<bool> {
                self.inner.read_header_block::<T>(out)
            }

            /// Writes a block into the editable header region, replacing any
            /// earlier value for the same block id.
            pub fn write_header_block<T: ::varlit::__core::VarlitBlock>(
                &mut self,
                block: &T,
            ) -> ::varlit::__core::Result<()> {
                self.inner.write_header_block(block)
            }

            /// Removes a block from the editable header region.
            pub fn remove_header_block<T: ::varlit::__core::VarlitBlock>(
                &mut self,
            ) -> ::varlit::__core::Result<()> {
                self.inner.remove_header_block::<T>()
            }

            /// Fixes the region's checksum and refuses every later write.
            pub fn seal_header_slots(&mut self) -> ::varlit::__core::Result<()> {
                self.inner.seal_header_slots()
            }

            /// The declared size of the editable header region; `0` when
            /// undeclared.
            pub fn header_slots_capacity(&self) -> usize {
                self.inner.header_slots_capacity()
            }

            /// How much of the region the current blocks occupy.
            pub fn header_slots_used(&self) -> ::varlit::__core::Result<usize> {
                self.inner.header_slots_used()
            }

            /// How much of the region is left.
            pub fn header_slots_free_bytes(&self) -> ::varlit::__core::Result<usize> {
                self.inner.header_slots_free_bytes()
            }

            /// Whether the region's seal is down.
            pub fn header_slots_sealed(&self) -> ::varlit::__core::Result<bool> {
                self.inner.header_slots_sealed()
            }

            #(#writer_inherent_methods)*
            #(#writer_batch_methods)*
            #(#keyed_storage_writer_methods)*
            #keyed_storage_stats_method
            #matrix_writer_inherent_methods
            #matrix_writer_aux_inherent_methods
        }

        impl #write_trait for #writer_name {
            #(#writer_trait_impl_methods)*
            #matrix_writer_trait_impl_methods
            #matrix_writer_aux_trait_impl_methods

            fn commit(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome> {
                self.commit()
            }

            fn commit_durable(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome> {
                self.commit_durable()
            }

            fn flush(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome> {
                self.flush()
            }

            fn sync(&mut self) -> ::varlit::__core::Result<::varlit::__core::CommitOutcome> {
                self.sync()
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum MatrixMethodTarget {
    Inherent,
    Trait,
    TraitImpl,
}

pub(super) fn matrix_reader_aux_methods(
    aux: &[MatrixAux],
    target: MatrixMethodTarget,
) -> TokenStream2 {
    let methods = aux.iter().map(|aux| {
        let name = aux.name.to_string();
        let len_method = format_ident!("{}_aux_len", aux.name);
        let read_method = format_ident!("read_{}_aux_into", aux.name);
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #len_method(&self) -> ::varlit::__core::Result<u64> {
                    self.inner.matrix_aux_len(#name)
                }

                pub fn #read_method(
                    &self,
                    offset: u64,
                    len: u64,
                    out: &mut ::std::vec::Vec<u8>,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_aux_into(#name, offset, len, out)
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #len_method(&self) -> ::varlit::__core::Result<u64>;

                fn #read_method(
                    &self,
                    offset: u64,
                    len: u64,
                    out: &mut ::std::vec::Vec<u8>,
                ) -> ::varlit::__core::Result<()>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #len_method(&self) -> ::varlit::__core::Result<u64> {
                    self.inner.matrix_aux_len(#name)
                }

                fn #read_method(
                    &self,
                    offset: u64,
                    len: u64,
                    out: &mut ::std::vec::Vec<u8>,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_aux_into(#name, offset, len, out)
                }
            },
        }
    });
    quote! {
        #(#methods)*
    }
}

pub(super) fn matrix_writer_aux_methods(
    aux: &[MatrixAux],
    target: MatrixMethodTarget,
) -> TokenStream2 {
    let methods = aux.iter().map(|aux| {
        let name = aux.name.to_string();
        let len_method = format_ident!("{}_aux_len", aux.name);
        let read_method = format_ident!("read_{}_aux_into", aux.name);
        let write_method = format_ident!("write_{}_aux", aux.name);
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #len_method(&self) -> ::varlit::__core::Result<u64> {
                    self.inner.matrix_aux_len(#name)
                }

                pub fn #read_method(
                    &self,
                    offset: u64,
                    len: u64,
                    out: &mut ::std::vec::Vec<u8>,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_aux_into(#name, offset, len, out)
                }

                pub fn #write_method(
                    &mut self,
                    offset: u64,
                    payload: &[u8],
                ) -> ::varlit::__core::Result<()> {
                    self.inner.write_matrix_aux(#name, offset, payload)
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #len_method(&self) -> ::varlit::__core::Result<u64>;

                fn #read_method(
                    &self,
                    offset: u64,
                    len: u64,
                    out: &mut ::std::vec::Vec<u8>,
                ) -> ::varlit::__core::Result<()>;

                fn #write_method(
                    &mut self,
                    offset: u64,
                    payload: &[u8],
                ) -> ::varlit::__core::Result<()>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #len_method(&self) -> ::varlit::__core::Result<u64> {
                    self.inner.matrix_aux_len(#name)
                }

                fn #read_method(
                    &self,
                    offset: u64,
                    len: u64,
                    out: &mut ::std::vec::Vec<u8>,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_aux_into(#name, offset, len, out)
                }

                fn #write_method(
                    &mut self,
                    offset: u64,
                    payload: &[u8],
                ) -> ::varlit::__core::Result<()> {
                    self.inner.write_matrix_aux(#name, offset, payload)
                }
            },
        }
    });
    quote! {
        #(#methods)*
    }
}

/// Statements that refuse an `inner` handle opened with another format's
/// spec: another magic (`Error::InvalidMagic`) or another computed schema
/// hash (`Error::SchemaHashMismatch`). Every generated `from_inner` runs them
/// before it wraps the handle; limits may differ.
pub(super) fn from_inner_spec_check(format_name: &Ident) -> TokenStream2 {
    quote! {
        let actual = inner.spec();
        // A declared `LogStorage::Auto` is compared in the form the handle
        // resolved it to.
        let expected = #format_name::spec().__resolved_like(&actual);
        if actual.magic() != expected.magic() {
            return ::core::result::Result::Err(::varlit::__core::Error::InvalidMagic);
        }
        let expected_hash = expected.computed_schema_hash();
        let actual_hash = actual.computed_schema_hash();
        if actual_hash != expected_hash {
            return ::core::result::Result::Err(::varlit::__core::Error::SchemaHashMismatch {
                expected: expected_hash,
                actual: actual_hash,
            });
        }
    }
}
