// Tokens for matrix reader and writer methods.

// Included by `format_emit.rs`, whose module it shares.

pub(super) fn matrix_reader_methods(
    blocks: &[&InlineBlock],
    commit: Option<&MatrixCommit>,
    target: MatrixMethodTarget,
) -> TokenStream2 {
    let cell_methods = blocks.iter().map(|block| {
        let ty = &block.name;
        let key_ty = format_ident!("{}Key", ty);
        let method = format_ident!("{}", singular_method_name(ty));
        let status = format_ident!("{}_status", singular_method_name(ty));
        let run = format_ident!("{}_run_into", singular_method_name(ty));
        let run_bytes = format_ident!("{}_run_bytes_into", singular_method_name(ty));
        let row = format_ident!("{}_row_into", singular_method_name(ty));
        let column = format_ident!("{}_column_into", singular_method_name(ty));
        let column_bytes = format_ident!("{}_column_bytes_into", singular_method_name(ty));
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #run(&self, start: #key_ty, out: &mut [#ty]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_run_into::<#ty>(start.into(), out)
                }
                pub fn #run_bytes(&self, start: #key_ty, out: &mut [u8]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_run_bytes_into::<#ty>(start.into(), out)
                }
                pub fn #column(&self, start: #key_ty, out: &mut [#ty]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_column_into::<#ty>(start.into(), out)
                }
                pub fn #column_bytes(&self, start: #key_ty, out: &mut [u8]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_column_bytes_into::<#ty>(start.into(), out)
                }
                pub fn #row(&self, first_axis: u64, out: &mut [#ty]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_row_into::<#ty>(first_axis, out)
                }

                pub fn #method(&self, key: #key_ty, out: &mut #ty) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_cell::<#ty>(key.into(), out)
                }

                pub fn #status(
                    &self,
                    key: #key_ty,
                ) -> ::varlit::__core::Result<::varlit::__core::MatrixCellStatus> {
                    self.inner.matrix_cell_status::<#ty>(key.into())
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #run(&self, start: #key_ty, out: &mut [#ty]) -> ::varlit::__core::Result<()>;
                fn #run_bytes(&self, start: #key_ty, out: &mut [u8]) -> ::varlit::__core::Result<()>;
                fn #column(&self, start: #key_ty, out: &mut [#ty]) -> ::varlit::__core::Result<()>;
                fn #column_bytes(&self, start: #key_ty, out: &mut [u8]) -> ::varlit::__core::Result<()>;
                fn #row(&self, first_axis: u64, out: &mut [#ty]) -> ::varlit::__core::Result<()>;

                fn #method(&self, key: #key_ty, out: &mut #ty) -> ::varlit::__core::Result<()>;

                fn #status(
                    &self,
                    key: #key_ty,
                ) -> ::varlit::__core::Result<::varlit::__core::MatrixCellStatus>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #run(&self, start: #key_ty, out: &mut [#ty]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_run_into::<#ty>(start.into(), out)
                }
                fn #run_bytes(&self, start: #key_ty, out: &mut [u8]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_run_bytes_into::<#ty>(start.into(), out)
                }
                fn #column(&self, start: #key_ty, out: &mut [#ty]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_column_into::<#ty>(start.into(), out)
                }
                fn #column_bytes(&self, start: #key_ty, out: &mut [u8]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_column_bytes_into::<#ty>(start.into(), out)
                }
                fn #row(&self, first_axis: u64, out: &mut [#ty]) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_row_into::<#ty>(first_axis, out)
                }

                fn #method(&self, key: #key_ty, out: &mut #ty) -> ::varlit::__core::Result<()> {
                    self.inner.read_matrix_cell::<#ty>(key.into(), out)
                }

                fn #status(
                    &self,
                    key: #key_ty,
                ) -> ::varlit::__core::Result<::varlit::__core::MatrixCellStatus> {
                    self.inner.matrix_cell_status::<#ty>(key.into())
                }
            },
        }
    });
    let flag_methods = matrix_reader_flag_methods(commit, target);
    quote! {
        #(#cell_methods)*
        #flag_methods
    }
}

pub(super) fn matrix_writer_methods(
    blocks: &[&InlineBlock],
    commit: Option<&MatrixCommit>,
    target: MatrixMethodTarget,
) -> TokenStream2 {
    let cell_methods = blocks.iter().map(|block| {
        let ty = &block.name;
        let key_ty = format_ident!("{}Key", ty);
        let name = singular_method_name(ty);
        let write = format_ident!("write_{}", name);
        let put = format_ident!("put_{}", name);
        let put_run = format_ident!("put_{}_run", name);
        let put_region = format_ident!("put_{}_region", name);
        let commit_method = format_ident!("commit_{}", name);
        let clear = format_ident!("clear_{}", name);
        let rebuild = format_ident!("rebuild_{}_commit_from_crc", name);
        let status = format_ident!("{}_status", name);
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #write(
                    &mut self,
                    key: #key_ty,
                    value: &#ty,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.write_matrix_cell::<#ty>(key.into(), value)
                }

                pub fn #commit_method(&mut self, key: #key_ty) -> ::varlit::__core::Result<()> {
                    self.inner.commit_matrix_cell::<#ty>(key.into())
                }

                /// Writes the cell and commits it in one call: the same as the
                /// write and commit methods back to back. Use those separately
                /// to commit many cells at once. Durable at the next `sync`.
                pub fn #put(
                    &mut self,
                    key: #key_ty,
                    value: &#ty,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.put_matrix_cell::<#ty>(key.into(), value)
                }

                /// Writes and commits consecutive cells in storage order from
                /// `start`, crossing rows: the same result as the put method
                /// on each, staged a tile row at a time. Every value is
                /// checked before any cell is staged.
                pub fn #put_run(
                    &mut self,
                    start: #key_ty,
                    values: &[#ty],
                ) -> ::varlit::__core::Result<()> {
                    self.inner.put_matrix_run::<#ty>(start.into(), values)
                }

                /// Writes and commits a rectangle of cells from values in
                /// row-major order: the same result as the put method on
                /// each, staged tile by tile. The region and every value
                /// are checked before any cell is staged: `values.len()`
                /// must equal the region's cell count
                /// (`Error::MatrixSizeMismatch`). See
                /// `VarlitFile::put_matrix_region`.
                pub fn #put_region(
                    &mut self,
                    region: ::varlit::__core::MatrixRegion,
                    values: &[#ty],
                ) -> ::varlit::__core::Result<()> {
                    self.inner.put_matrix_region::<#ty>(region, values)
                }

                pub fn #clear(&mut self, key: #key_ty) -> ::varlit::__core::Result<()> {
                    self.inner.clear_matrix_cell::<#ty>(key.into())
                }

                pub fn #rebuild(&mut self) -> ::varlit::__core::Result<u64> {
                    self.inner.rebuild_matrix_commit_from_crc::<#ty>()
                }

                pub fn #status(
                    &self,
                    key: #key_ty,
                ) -> ::varlit::__core::Result<::varlit::__core::MatrixCellStatus> {
                    self.inner.matrix_cell_status::<#ty>(key.into())
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #write(
                    &mut self,
                    key: #key_ty,
                    value: &#ty,
                ) -> ::varlit::__core::Result<()>;

                fn #commit_method(&mut self, key: #key_ty) -> ::varlit::__core::Result<()>;

                /// Writes the cell and commits it in one call.
                fn #put(
                    &mut self,
                    key: #key_ty,
                    value: &#ty,
                ) -> ::varlit::__core::Result<()>;

                /// Writes and commits consecutive cells in storage order
                /// from `start`.
                fn #put_run(
                    &mut self,
                    start: #key_ty,
                    values: &[#ty],
                ) -> ::varlit::__core::Result<()>;

                /// Writes and commits a rectangle of cells from values in
                /// row-major order; `values.len()` must equal the region's
                /// cell count (`Error::MatrixSizeMismatch`).
                fn #put_region(
                    &mut self,
                    region: ::varlit::__core::MatrixRegion,
                    values: &[#ty],
                ) -> ::varlit::__core::Result<()>;

                fn #clear(&mut self, key: #key_ty) -> ::varlit::__core::Result<()>;

                fn #rebuild(&mut self) -> ::varlit::__core::Result<u64>;

                fn #status(
                    &self,
                    key: #key_ty,
                ) -> ::varlit::__core::Result<::varlit::__core::MatrixCellStatus>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #write(
                    &mut self,
                    key: #key_ty,
                    value: &#ty,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.write_matrix_cell::<#ty>(key.into(), value)
                }

                fn #commit_method(&mut self, key: #key_ty) -> ::varlit::__core::Result<()> {
                    self.inner.commit_matrix_cell::<#ty>(key.into())
                }

                fn #put(
                    &mut self,
                    key: #key_ty,
                    value: &#ty,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.put_matrix_cell::<#ty>(key.into(), value)
                }

                fn #put_run(
                    &mut self,
                    start: #key_ty,
                    values: &[#ty],
                ) -> ::varlit::__core::Result<()> {
                    self.inner.put_matrix_run::<#ty>(start.into(), values)
                }

                fn #put_region(
                    &mut self,
                    region: ::varlit::__core::MatrixRegion,
                    values: &[#ty],
                ) -> ::varlit::__core::Result<()> {
                    self.inner.put_matrix_region::<#ty>(region, values)
                }

                fn #clear(&mut self, key: #key_ty) -> ::varlit::__core::Result<()> {
                    self.inner.clear_matrix_cell::<#ty>(key.into())
                }

                fn #rebuild(&mut self) -> ::varlit::__core::Result<u64> {
                    self.inner.rebuild_matrix_commit_from_crc::<#ty>()
                }

                fn #status(
                    &self,
                    key: #key_ty,
                ) -> ::varlit::__core::Result<::varlit::__core::MatrixCellStatus> {
                    self.inner.matrix_cell_status::<#ty>(key.into())
                }
            },
        }
    });
    let flag_methods = matrix_writer_flag_methods(commit, target);
    quote! {
        #(#cell_methods)*
        #flag_methods
    }
}

pub(super) fn matrix_reader_flag_methods(
    commit: Option<&MatrixCommit>,
    target: MatrixMethodTarget,
) -> TokenStream2 {
    let Some(commit) = commit else {
        return quote!();
    };
    let single_methods = commit.singles.iter().map(|flag| {
        let method = format_ident!("is_{}_committed", flag);
        let name = flag.to_string();
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #method(&self) -> ::varlit::__core::Result<bool> {
                    self.inner.is_matrix_single_committed(#name)
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #method(&self) -> ::varlit::__core::Result<bool>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #method(&self) -> ::varlit::__core::Result<bool> {
                    self.inner.is_matrix_single_committed(#name)
                }
            },
        }
    });
    let channel_methods = commit.per_channel.iter().map(|flag| {
        let method = format_ident!("is_{}_committed", flag);
        let name = flag.to_string();
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #method(&self, channel: u64) -> ::varlit::__core::Result<bool> {
                    self.inner.is_matrix_channel_committed(#name, channel)
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #method(&self, channel: u64) -> ::varlit::__core::Result<bool>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #method(&self, channel: u64) -> ::varlit::__core::Result<bool> {
                    self.inner.is_matrix_channel_committed(#name, channel)
                }
            },
        }
    });
    quote! {
        #(#single_methods)*
        #(#channel_methods)*
    }
}

pub(super) fn matrix_writer_flag_methods(
    commit: Option<&MatrixCommit>,
    target: MatrixMethodTarget,
) -> TokenStream2 {
    let Some(commit) = commit else {
        return quote!();
    };
    let category_methods = commit.categories.iter().map(|category| {
        let method = format_ident!("clear_{}_category", category);
        let name = category.to_string();
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #method(&mut self) -> ::varlit::__core::Result<u64> {
                    self.inner.clear_matrix_category(#name)
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #method(&mut self) -> ::varlit::__core::Result<u64>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #method(&mut self) -> ::varlit::__core::Result<u64> {
                    self.inner.clear_matrix_category(#name)
                }
            },
        }
    });
    let single_methods = commit.singles.iter().map(|flag| {
        let get_method = format_ident!("is_{}_committed", flag);
        let set_method = format_ident!("set_{}_committed", flag);
        let name = flag.to_string();
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #get_method(&self) -> ::varlit::__core::Result<bool> {
                    self.inner.is_matrix_single_committed(#name)
                }

                pub fn #set_method(&mut self, value: bool) -> ::varlit::__core::Result<()> {
                    self.inner.set_matrix_single_committed(#name, value)
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #get_method(&self) -> ::varlit::__core::Result<bool>;

                fn #set_method(&mut self, value: bool) -> ::varlit::__core::Result<()>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #get_method(&self) -> ::varlit::__core::Result<bool> {
                    self.inner.is_matrix_single_committed(#name)
                }

                fn #set_method(&mut self, value: bool) -> ::varlit::__core::Result<()> {
                    self.inner.set_matrix_single_committed(#name, value)
                }
            },
        }
    });
    let channel_methods = commit.per_channel.iter().map(|flag| {
        let get_method = format_ident!("is_{}_committed", flag);
        let set_method = format_ident!("set_{}_committed", flag);
        let name = flag.to_string();
        match target {
            MatrixMethodTarget::Inherent => quote! {
                pub fn #get_method(&self, channel: u64) -> ::varlit::__core::Result<bool> {
                    self.inner.is_matrix_channel_committed(#name, channel)
                }

                pub fn #set_method(
                    &mut self,
                    channel: u64,
                    value: bool,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.set_matrix_channel_committed(#name, channel, value)
                }
            },
            MatrixMethodTarget::Trait => quote! {
                fn #get_method(&self, channel: u64) -> ::varlit::__core::Result<bool>;

                fn #set_method(
                    &mut self,
                    channel: u64,
                    value: bool,
                ) -> ::varlit::__core::Result<()>;
            },
            MatrixMethodTarget::TraitImpl => quote! {
                fn #get_method(&self, channel: u64) -> ::varlit::__core::Result<bool> {
                    self.inner.is_matrix_channel_committed(#name, channel)
                }

                fn #set_method(
                    &mut self,
                    channel: u64,
                    value: bool,
                ) -> ::varlit::__core::Result<()> {
                    self.inner.set_matrix_channel_committed(#name, channel, value)
                }
            },
        }
    });
    quote! {
        #(#category_methods)*
        #(#single_methods)*
        #(#channel_methods)*
    }
}

/// Which of the three places a reader method is emitted into.
///
/// The unkeyed/keyed accessor and both its `_into` twins are emitted three
/// times — the inherent impl, the trait declaration and the trait impl — and the
/// survey that prompted the `_into` work flagged exactly this as the way to
/// ship a half-change: miss the trait declaration and the trait route silently
/// lacks the method while the inherent route has it. One function emits all
/// three, so a method added here cannot appear in two of them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReaderMethodTarget {
    Inherent,
    TraitDecl,
    TraitImpl,
}

pub(super) fn reader_block_methods(
    block: &InlineBlock,
    target: ReaderMethodTarget,
) -> Vec<TokenStream2> {
    let ty = &block.name;
    // One name per shape: `_page` fills a caller page, `_by_key` returns the
    // keyed map, and a stream reader's `_cursor` walks one record at a time.
    let page = format_ident!("{}_page", plural_method_ident(ty));
    let by_key = format_ident!("{}_by_key", plural_method_ident(ty));
    let entries_into = format_ident!("{}_entries_into", plural_method_ident(ty));
    let decoded_into = format_ident!("{}_decoded_into", plural_method_ident(ty));
    let plural_into = format_ident!("{}_into", plural_method_ident(ty));
    let vis = match target {
        ReaderMethodTarget::Inherent => quote! { pub },
        ReaderMethodTarget::TraitDecl | ReaderMethodTarget::TraitImpl => quote! {},
    };

    // `(signature, body)`; a declaration takes the signature and a semicolon,
    // the other two take the signature and the body.
    let mut methods: Vec<(TokenStream2, TokenStream2)> = Vec::new();

    if block.key_fields.is_empty() {
        let page_from = quote::format_ident!("{}_from", page);
        methods.push((
            quote! {
                #vis fn #page(
                    &self,
                    payload: &mut ::std::vec::Vec<u8>,
                    out: &mut [#ty],
                ) -> ::varlit::__core::Result<::varlit::__core::Page>
            },
            quote! { { self.inner.blocks::<#ty>(payload, out) } },
        ));
        methods.push((
            quote! {
                #vis fn #page_from(
                    &self,
                    from: ::varlit::__core::PageCursor,
                    payload: &mut ::std::vec::Vec<u8>,
                    out: &mut [#ty],
                ) -> ::varlit::__core::Result<::varlit::__core::Page>
            },
            quote! { { self.inner.blocks_from::<#ty>(from, payload, out) } },
        ));
        methods.push((
            quote! {
                #vis fn #entries_into(
                    &self,
                    out: &mut ::std::vec::Vec<::varlit::__core::RecordIndexEntry>,
                ) -> ::varlit::__core::Result<()>
            },
            quote! { { self.inner.block_entries_into::<#ty>(out) } },
        ));
        methods.push((
            quote! {
                #vis fn #decoded_into(
                    &self,
                    out: &mut ::std::vec::Vec<#ty>,
                ) -> ::varlit::__core::Result<()>
            },
            quote! { { self.inner.decode_blocks_into::<#ty>(out) } },
        ));
    } else {
        methods.push((
            quote! {
                #vis fn #by_key(
                    &self,
                ) -> ::varlit::__core::Result<
                    ::varlit::__core::KeyedBlockVec<
                        <#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
                        #ty,
                    >
                >
            },
            quote! { { self.inner.keyed_blocks::<#ty>() } },
        ));
        methods.push((
            quote! {
                #vis fn #plural_into(
                    &self,
                    entries: &mut ::std::vec::Vec<::varlit::__core::RecordIndexEntry>,
                    by_key: &mut ::std::collections::HashMap<
                        <#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
                        ::varlit::__core::RecordIndexEntry,
                    >,
                ) -> ::varlit::__core::Result<()>
            },
            quote! { { self.inner.keyed_blocks_into::<#ty>(entries, by_key) } },
        ));
        methods.push((
            quote! {
                #vis fn #entries_into(
                    &self,
                    out: &mut ::std::vec::Vec<::varlit::__core::RecordIndexEntry>,
                ) -> ::varlit::__core::Result<()>
            },
            quote! { { self.inner.block_entries_into::<#ty>(out) } },
        ));
        methods.push((
            quote! {
                #vis fn #decoded_into(
                    &self,
                    out: &mut ::std::vec::Vec<#ty>,
                ) -> ::varlit::__core::Result<()>
            },
            quote! { { self.inner.decode_blocks_into::<#ty>(out) } },
        ));
    }

    methods
        .into_iter()
        .map(|(signature, body)| match target {
            ReaderMethodTarget::TraitDecl => quote! { #signature; },
            ReaderMethodTarget::Inherent | ReaderMethodTarget::TraitImpl => {
                quote! { #signature #body }
            }
        })
        .collect()
}

pub(super) fn reader_methods(block: &InlineBlock) -> Vec<TokenStream2> {
    reader_block_methods(block, ReaderMethodTarget::Inherent)
}

pub(super) fn reader_trait_methods(block: &InlineBlock) -> Vec<TokenStream2> {
    reader_block_methods(block, ReaderMethodTarget::TraitDecl)
}

pub(super) fn reader_trait_impl_methods(block: &InlineBlock) -> Vec<TokenStream2> {
    reader_block_methods(block, ReaderMethodTarget::TraitImpl)
}
