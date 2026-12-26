// Tokens for matrix block types and their descriptors.

// Included by `format_emit.rs`, whose module it shares.

pub(super) fn matrix_type_tokens(
    vis: &Visibility,
    format_name: &Ident,
    dims: &[MatrixDim],
    blocks: &[InlineBlock],
) -> TokenStream2 {
    let dims_tokens = if dims.is_empty() {
        quote!()
    } else {
        let dims_name = format_ident!("{}Dims", format_name);
        let fields = dims.iter().map(|dim| {
            let name = &dim.name;
            let ty = &dim.ty;
            quote!(#vis #name: #ty,)
        });
        let pairs = dims.iter().map(|dim| {
            let name = dim.name.to_string();
            let field = &dim.name;
            quote!((#name, self.#field as u64))
        });
        quote! {
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            #vis struct #dims_name {
                #(#fields)*
            }

            impl #dims_name {
                pub fn into_matrix_dims(self) -> ::varlit::__core::MatrixDimensions {
                    ::varlit::__core::MatrixDimensions::from_pairs([
                        #(#pairs,)*
                    ])
                }
            }
        }
    };

    let key_tokens = blocks.iter().filter_map(|block| {
        let InlineBlockKind::Matrix(meta) = &block.kind else {
            return None;
        };
        let key_name = format_ident!("{}Key", block.name);
        let fields = meta.dims.iter().map(|dim| quote!(#vis #dim: u64,));
        let first = &meta.dims[0];
        let second = &meta.dims[1];
        Some(quote! {
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
            #vis struct #key_name {
                #(#fields)*
            }

            impl From<#key_name> for ::varlit::__core::MatrixKey {
                fn from(key: #key_name) -> Self {
                    ::varlit::__core::MatrixKey::new(key.#first, key.#second)
                }
            }
        })
    });

    quote! {
        #dims_tokens
        #(#key_tokens)*
    }
}

pub(super) fn matrix_spec_tokens(
    dims: &[MatrixDim],
    commit: Option<&MatrixCommit>,
    aux: &[MatrixAux],
    blocks: &[InlineBlock],
) -> TokenStream2 {
    let matrix_blocks: Vec<_> = blocks
        .iter()
        .filter_map(|block| match &block.kind {
            InlineBlockKind::Matrix(meta) => Some((block, meta)),
            _ => None,
        })
        .collect();
    if matrix_blocks.is_empty() {
        return quote!();
    }
    let Some(commit) = commit else {
        return quote!();
    };
    let dimensions = dims.iter().map(|dim| {
        let name = dim.name.to_string();
        quote!(::varlit::__core::MatrixDimensionDescriptor::new(#name))
    });
    let cell_commits = commit.categories.iter().map(|ident| {
        let name = ident.to_string();
        quote! {
            ::varlit::__core::MatrixCommitDescriptor::new(#name, ::varlit::__core::MatrixCommitKind::Cell)
        }
    });
    let single_commits = commit.singles.iter().map(|ident| {
        let name = ident.to_string();
        quote! {
            ::varlit::__core::MatrixCommitDescriptor::new(#name, ::varlit::__core::MatrixCommitKind::Single)
        }
    });
    let channel_commits = commit.per_channel.iter().map(|ident| {
        let name = ident.to_string();
        quote! {
            ::varlit::__core::MatrixCommitDescriptor::new(#name, ::varlit::__core::MatrixCommitKind::PerChannel)
        }
    });
    let block_specs = matrix_blocks.iter().map(|(block, meta)| {
        let ty = &block.name;
        let category = meta.category.to_string();
        let first = matrix_storage_dimension_name(&meta.dims[0], dims)
            .unwrap_or_else(|| meta.dims[0].to_string());
        let second = matrix_storage_dimension_name(&meta.dims[1], dims)
            .unwrap_or_else(|| meta.dims[1].to_string());
        quote! {
            ::varlit::__core::MatrixBlockDescriptor::new(<#ty as ::varlit::__core::VarlitBlock>::ID, [#first, #second], #category, <#ty as ::varlit::__core::VarlitMatrixBlock>::SLOT_STRIDE, <#ty as ::varlit::__core::VarlitMatrixBlock>::TILE)
        }
    });
    let aux_step = if aux.is_empty() {
        quote!()
    } else {
        let aux_specs = aux.iter().map(|aux| {
            let name = aux.name.to_string();
            let byte_len = aux.byte_len;
            quote! {
                ::varlit::__core::MatrixAuxDescriptor::new(#name, #byte_len)
            }
        });
        quote! {
            .with_matrix_aux(const {
                &[
                    #(#aux_specs,)*
                ]
            })
        }
    };
    quote! {
        .with_matrix_spec(
            const {
                &[
                    #(#dimensions,)*
                ]
            },
            const {
                &[
                    #(#cell_commits,)*
                    #(#single_commits,)*
                    #(#channel_commits,)*
                ]
            },
            const {
                &[
                    #(#block_specs,)*
                ]
            },
        )
        #aux_step
    }
}

pub(super) fn create_writer_with_dims_tokens(
    format_name: &Ident,
    dims: &[MatrixDim],
    commit: Option<&MatrixCommit>,
    typed_api: bool,
    writer_return: &TokenStream2,
) -> TokenStream2 {
    if dims.is_empty() || commit.is_none() {
        return quote!();
    }
    let dims_name = format_ident!("{}Dims", format_name);
    let body = if typed_api {
        let writer_name = format_ident!("{}Writer", format_name);
        quote!(#writer_name::from_inner(
            Self::spec().create_writer_with_dims(path, dims.into_matrix_dims())?
        ))
    } else {
        quote!(Self::spec().create_writer_with_dims(path, dims.into_matrix_dims()))
    };
    let with_limits_body = if typed_api {
        let writer_name = format_ident!("{}Writer", format_name);
        quote!(#writer_name::from_inner(
            Self::spec().create_writer_with_dims_and_limits(
                path,
                dims.into_matrix_dims(),
                limits,
            )?
        ))
    } else {
        quote!(Self::spec().create_writer_with_dims_and_limits(
            path,
            dims.into_matrix_dims(),
            limits,
        ))
    };
    let with_resource_limits_body = if typed_api {
        let writer_name = format_ident!("{}Writer", format_name);
        quote!(#writer_name::from_inner(
            Self::spec().create_writer_with_dims_and_resource_limits(
                path,
                dims.into_matrix_dims(),
                limits,
            )?
        ))
    } else {
        quote!(Self::spec().create_writer_with_dims_and_resource_limits(
            path,
            dims.into_matrix_dims(),
            limits,
        ))
    };
    let trusted_body = if typed_api {
        let writer_name = format_ident!("{}Writer", format_name);
        quote!(#writer_name::from_inner(
            Self::spec().create_writer_with_dims_trusted_unbounded(
                path,
                dims.into_matrix_dims(),
            )?
        ))
    } else {
        quote!(
            Self::spec().create_writer_with_dims_trusted_unbounded(path, dims.into_matrix_dims(),)
        )
    };
    quote! {
        pub fn create_writer_with_dims<P: AsRef<::std::path::Path>>(
            path: P,
            dims: #dims_name,
        ) -> ::varlit::__core::Result<#writer_return> {
            #body
        }

        pub fn create_writer_with_dims_and_limits<P: AsRef<::std::path::Path>>(
            path: P,
            dims: #dims_name,
            limits: ::varlit::__core::ReadLimits,
        ) -> ::varlit::__core::Result<#writer_return> {
            #with_limits_body
        }

        pub fn create_writer_with_dims_and_resource_limits<P: AsRef<::std::path::Path>>(
            path: P,
            dims: #dims_name,
            limits: ::varlit::__core::ResourceLimits,
        ) -> ::varlit::__core::Result<#writer_return> {
            #with_resource_limits_body
        }

        pub fn create_writer_with_dims_trusted_unbounded<P: AsRef<::std::path::Path>>(
            path: P,
            dims: #dims_name,
        ) -> ::varlit::__core::Result<#writer_return> {
            #trusted_body
        }
    }
}

pub(super) fn inline_block_tokens(
    vis: &Visibility,
    block: &InlineBlock,
    dims: &[MatrixDim],
    facade: Option<&syn::Path>,
) -> TokenStream2 {
    let name = &block.name;
    // The nested derive generates code of its own; it needs the facade path
    // the format declared.
    let crate_attr = facade.map(|path| quote!(#[varlit(crate = #path)]));
    let finite_key = block
        .finite_key
        .as_ref()
        .map(|finite| finite.tokens(vis, name));
    let id = block.id;
    let version = block.version;
    let kind = match &block.kind {
        InlineBlockKind::Fixed => LitStr::new("fixed", name.span()),
        InlineBlockKind::Variable => LitStr::new("variable", name.span()),
        InlineBlockKind::Matrix(_) => LitStr::new("matrix", name.span()),
    };
    let docs = &block.docs;
    let endian_attr = block.endian.map(|endian| {
        let endian = endian.name();
        quote!(#[varlit(endian = #endian)])
    });
    let durability_attr = block.durability.map(|immediate| {
        let value = if immediate { "immediate" } else { "deferred" };
        quote!(#[varlit(durability = #value)])
    });
    let immediate_if_attr = block
        .immediate_if
        .as_ref()
        .map(|value| quote!(#[varlit(immediate_if = #value)]));
    let keyed_placement_attr = block.keyed_placement.as_ref().map(|(placement, _)| {
        let placement = placement.name();
        quote!(#[varlit(keyed_storage = #placement)])
    });
    let hash_chain_attr = block.hash_chain.map(|member| {
        let value = if member { "on" } else { "off" };
        quote!(#[varlit(hash_chain = #value)])
    });
    let log_region_attr = block.own_log_region.map(|own| {
        let value = if own { "own" } else { "shared" };
        quote!(#[varlit(log_region = #value)])
    });
    let key_attr = if block.key_fields.is_empty() {
        quote!()
    } else {
        let key = block
            .key_fields
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let key = LitStr::new(&key, name.span());
        quote!(#[varlit(key = #key)])
    };
    let fields = block.fields.iter().map(|field| {
        let name = &field.name;
        let ty = &field.ty;
        let field_id = field.field_id;
        let docs = &field.docs;
        let default = if field.default {
            quote!(#[varlit(default)])
        } else {
            quote!()
        };
        quote! {
            #(#docs)*
            #[varlit(field_id = #field_id)]
            #default
            #vis #name: #ty,
        }
    });
    let matrix_impl = if let InlineBlockKind::Matrix(meta) = &block.kind {
        let matrix_dims = meta
            .dims
            .iter()
            .map(|dim| matrix_storage_dimension_name(dim, dims).unwrap_or_else(|| dim.to_string()));
        let category = meta.category.to_string();
        let stride = matrix_slot_stride_tokens(&block.fields);
        let tile = match meta.tile {
            Some([rows, cols]) => quote!([#rows, #cols]),
            None => quote!(::varlit::__core::__private::matrix_default_tile(#stride)),
        };
        quote! {
            impl ::varlit::__core::VarlitMatrixBlock for #name {
                const DIMENSIONS: [&'static str; 2] = [#(#matrix_dims,)*];
                const CATEGORY: &'static str = #category;
                const SLOT_STRIDE: u64 = #stride;
                const TILE: [u64; 2] = #tile;
            }
        }
    } else {
        quote!()
    };
    quote! {
        #finite_key
        #(#docs)*
        #[derive(Clone, Debug, PartialEq, ::varlit::VarlitBlock)]
        #[varlit(id = #id, version = #version, kind = #kind)]
        #crate_attr
        #key_attr
        #keyed_placement_attr
        #hash_chain_attr
        #log_region_attr
        #endian_attr
        #durability_attr
        #immediate_if_attr
        #vis struct #name {
            #(#fields)*
        }

        #matrix_impl
    }
}
