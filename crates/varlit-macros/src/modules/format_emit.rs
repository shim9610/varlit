//! format emit implementation, kept within the original parent privacy boundary.
use super::*;

pub(super) fn expand_format(input: FormatInput) -> TokenStream2 {
    let vis = input.vis;
    let name = input.name;
    let magic = input.magic;
    let version = input.version;
    let (schema_hash, schema_hash_step) = match input.schema_hash {
        SchemaHashChoice::Literal(value) => (value, quote!()),
        SchemaHashChoice::Computed => (0u64, quote!(.with_computed_schema_hash())),
    };
    // Before the computed schema hash, which covers it.
    let keyed_ring = input
        .ring_bytes
        .as_ref()
        .map(|bytes| quote!(.with_ring_bytes(#bytes)));
    let keyed_storage_step = match input.keyed_storage {
        Some(percent) => quote!(.with_keyed_storage(
            ::varlit::__core::KeyedStorage::IN_PLACE.with_free_space_percent(#percent)#keyed_ring
        )),
        None => quote!(),
    };
    // A declared ring is checked against the format's bounds when the crate
    // compiles, not when a file is created.
    let (ring_check, matrix_ring_step) = match &input.ring_bytes {
        Some(bytes) => (
            quote!(
                const _: () = ::core::assert!(
                    #bytes as u64 >= ::varlit::__core::FormatSpec::MIN_RING_BYTES
                        && #bytes as u64 <= ::varlit::__core::FormatSpec::MAX_RING_BYTES,
                    "ring_bytes must be from FormatSpec::MIN_RING_BYTES to FormatSpec::MAX_RING_BYTES"
                );
            ),
            if input.dims.is_empty() {
                quote!()
            } else {
                quote!(.with_matrix_ring_bytes(#bytes))
            },
        ),
        None => (quote!(), quote!()),
    };
    let device_flush_step = if input.device_flush_os {
        quote!(.with_device_flush(::varlit::__core::DeviceFlush::Os))
    } else {
        quote!()
    };
    let extension = input
        .extension
        .map(|extension| quote!(::core::option::Option::Some(#extension)))
        .unwrap_or_else(|| quote!(::core::option::Option::None));
    let endian = match input.endian {
        EndianChoice::Little => quote!(::varlit::__core::Endian::Little),
        EndianChoice::Big => quote!(::varlit::__core::Endian::Big),
    };
    let keyed_offset_chain = input.index.keyed_offset_chain;
    let index = index_tokens(input.index);
    let commit = commit_tokens(input.commit);
    let integrity = match input.integrity {
        IntegrityChoice::None => quote!(::varlit::__core::IntegrityPolicy::None),
        IntegrityChoice::Crc32 => quote!(::varlit::__core::IntegrityPolicy::Crc32),
        IntegrityChoice::Crc32WithHeader => {
            quote!(::varlit::__core::IntegrityPolicy::Crc32WithHeader)
        }
    };
    let liveness = match input.liveness {
        LivenessChoice::None => quote!(::varlit::__core::LivenessPolicy::None),
        LivenessChoice::FooterFlags => quote!(::varlit::__core::LivenessPolicy::FooterFlags),
    };
    let header_slots = match &input.header_slots {
        None => quote!(::varlit::__core::HeaderSlots::NONE),
        Some(slots) => {
            let capacity = slots.capacity;
            let integrity = match slots.integrity {
                HeaderSlotIntegrityChoice::None => {
                    quote!(::varlit::__core::HeaderSlotIntegrity::None)
                }
                HeaderSlotIntegrityChoice::Rolling => {
                    quote!(::varlit::__core::HeaderSlotIntegrity::Rolling)
                }
                HeaderSlotIntegrityChoice::Sealed => {
                    quote!(::varlit::__core::HeaderSlotIntegrity::Sealed)
                }
            };
            let ids = slots
                .blocks
                .iter()
                .map(|ty| quote!(<#ty as ::varlit::__core::VarlitBlock>::ID));
            // A named const rather than a bare `&[..]`: the slice must be
            // `&'static`, and relying on const promotion of an associated-const
            // read is a rule this does not need to depend on.
            quote!({
                const HEADER_SLOT_BLOCK_IDS: &[u32] = &[#(#ids,)*];
                ::varlit::__core::HeaderSlots::new(
                    #capacity,
                    #integrity,
                    HEADER_SLOT_BLOCK_IDS,
                )
            })
        }
    };
    let recovery = match input.recovery {
        RecoveryChoice::Strict => quote!(::varlit::__core::RecoveryPolicy::Strict),
        RecoveryChoice::TruncateTail => quote!(::varlit::__core::RecoveryPolicy::TruncateTail),
        RecoveryChoice::MarkTail => quote!(::varlit::__core::RecoveryPolicy::MarkTail),
    };
    let manifest = match input.manifest {
        ManifestChoice::None => quote!(::varlit::__core::ManifestPolicy::None),
        ManifestChoice::Embedded => quote!(::varlit::__core::ManifestPolicy::Embedded),
    };
    let compression = compression_tokens(input.compression);
    let read_limits = read_limits_tokens(input.limits);
    let dims = input.dims;
    let matrix_commit = input.matrix_commit;
    let matrix_aux = input.matrix_aux;
    let layout_file_header = input.layout_file_header;
    let layout_segments = input.layout_segments;
    let typed_api_enabled = input.typed_api;
    let layout = layout_tokens(
        input.layout_preset,
        layout_file_header.as_ref(),
        &layout_segments,
    );
    let registry_blocks = input.registry_blocks;
    let inline_blocks = input.inline_blocks;
    let inline_block_defs = inline_blocks
        .iter()
        .map(|block| inline_block_tokens(&vis, block, &dims));
    let matrix_type_defs = matrix_type_tokens(&vis, &name, &dims, &inline_blocks);
    let inline_block_types = inline_blocks.iter().map(|block| {
        let block = &block.name;
        syn::parse_quote!(#block)
    });
    let blocks: Vec<Type> = registry_blocks
        .into_iter()
        .chain(inline_block_types)
        .collect();

    let descriptors = blocks.iter().map(|block| {
        quote! {
            ::varlit::__core::BlockDescriptor::new(<#block as ::varlit::__core::VarlitBlock>::ID, stringify!(#block), <#block as ::varlit::__core::VarlitBlock>::VERSION, <#block as ::varlit::__core::VarlitBlock>::KIND, <#block as ::varlit::__core::VarlitBlock>::FIELDS)
        }
    });
    // Per-block schema identities folded into the computed schema hash:
    // endian override, keyedness, and the generated codec fingerprint
    // `BlockDescriptor` alone does not carry these.
    let block_identities = blocks.iter().map(|block| {
        quote! {
            (
                <#block as ::varlit::__core::VarlitBlock>::ID,
                <#block as ::varlit::__core::VarlitBlock>::ENDIAN,
                <#block as ::varlit::__core::VarlitBlock>::IS_KEYED,
                <#block as ::varlit::__core::VarlitBlock>::SCHEMA_FINGERPRINT,
            )
        }
    });
    let record_validators = blocks
        .iter()
        .map(|block| quote!(<#block as ::varlit::__core::VarlitBlock>::__VARLIT_RECORD_VALIDATOR));

    let duplicate_asserts = pairwise(&blocks).into_iter().map(|(left, right)| {
        quote! {
            const _: () = assert!(
                <#left as ::varlit::__core::VarlitBlock>::ID
                    != <#right as ::varlit::__core::VarlitBlock>::ID
            );
        }
    });
    let typed_api = if typed_api_enabled {
        typed_api_tokens(
            &vis,
            &name,
            &inline_blocks,
            matrix_commit.as_ref(),
            &matrix_aux,
            input.keyed_storage.is_some(),
        )
    } else {
        quote!()
    };
    let (high_cardinality_constructors, high_cardinality_api) = if typed_api_enabled {
        high_cardinality_api_tokens(&vis, &name, &inline_blocks, keyed_offset_chain)
    } else {
        (quote!(), quote!())
    };
    let layout_typed_api = if typed_api_enabled && !layout_segments.is_empty() {
        layout_typed_api_tokens(&vis, &name, layout_file_header.as_ref(), &layout_segments)
    } else {
        quote!()
    };
    let writer_return = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name)
    } else {
        quote!(::varlit::__core::VarlitWriter)
    };
    let reader_return = if typed_api_enabled {
        let reader_name = format_ident!("{}Reader", name);
        quote!(#reader_name)
    } else {
        quote!(::varlit::__core::VarlitReader)
    };
    let has_typed_layout_api = typed_api_enabled && !layout_segments.is_empty();
    let layout_writer_return = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(#writer_name)
    } else {
        quote!(::varlit::__core::LayoutWriter)
    };
    let layout_reader_return = if has_typed_layout_api {
        let reader_name = format_ident!("{}LayoutReader", name);
        quote!(#reader_name)
    } else {
        quote!(::varlit::__core::LayoutReader)
    };
    let create_layout_writer_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().create_layout_writer(path)?)))
    } else {
        quote!(Self::spec().create_layout_writer(path))
    };
    let create_layout_writer_with_limits_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().create_layout_writer_with_limits(path, limits)?)))
    } else {
        quote!(Self::spec().create_layout_writer_with_limits(path, limits))
    };
    let create_layout_writer_with_resource_limits_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().create_layout_writer_with_resource_limits(path, limits)?)))
    } else {
        quote!(Self::spec().create_layout_writer_with_resource_limits(path, limits))
    };
    let create_layout_writer_trusted_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().create_layout_writer_trusted_unbounded(path)?)))
    } else {
        quote!(Self::spec().create_layout_writer_trusted_unbounded(path))
    };
    let create_layout_writer_with_header_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().create_layout_writer_with_header(path, fields)?)))
    } else {
        quote!(Self::spec().create_layout_writer_with_header(path, fields))
    };
    let create_layout_writer_with_header_and_limits_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().create_layout_writer_with_header_and_limits(path, fields, limits)?)))
    } else {
        quote!(Self::spec().create_layout_writer_with_header_and_limits(path, fields, limits))
    };
    let create_layout_writer_with_header_and_resource_limits_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().create_layout_writer_with_header_and_resource_limits(path, fields, limits)?)))
    } else {
        quote!(
            Self::spec().create_layout_writer_with_header_and_resource_limits(path, fields, limits)
        )
    };
    let create_layout_writer_with_header_trusted_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().create_layout_writer_with_header_trusted_unbounded(path, fields)?)))
    } else {
        quote!(Self::spec().create_layout_writer_with_header_trusted_unbounded(path, fields))
    };
    let open_layout_writer_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().open_layout_writer(path)?)))
    } else {
        quote!(Self::spec().open_layout_writer(path))
    };
    let open_layout_writer_with_limits_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().open_layout_writer_with_limits(path, limits)?)))
    } else {
        quote!(Self::spec().open_layout_writer_with_limits(path, limits))
    };
    let open_layout_writer_with_resource_limits_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().open_layout_writer_with_resource_limits(path, limits)?)))
    } else {
        quote!(Self::spec().open_layout_writer_with_resource_limits(path, limits))
    };
    let open_layout_writer_trusted_body = if has_typed_layout_api {
        let writer_name = format_ident!("{}LayoutWriter", name);
        quote!(::core::result::Result::Ok(#writer_name::from_inner(Self::spec().open_layout_writer_trusted_unbounded(path)?)))
    } else {
        quote!(Self::spec().open_layout_writer_trusted_unbounded(path))
    };
    let open_layout_reader_body = if has_typed_layout_api {
        let reader_name = format_ident!("{}LayoutReader", name);
        quote!(::core::result::Result::Ok(#reader_name::from_inner(Self::spec().open_layout_reader(path)?)))
    } else {
        quote!(Self::spec().open_layout_reader(path))
    };
    let open_layout_reader_with_limits_body = if has_typed_layout_api {
        let reader_name = format_ident!("{}LayoutReader", name);
        quote!(::core::result::Result::Ok(#reader_name::from_inner(Self::spec().open_layout_reader_with_limits(path, limits)?)))
    } else {
        quote!(Self::spec().open_layout_reader_with_limits(path, limits))
    };
    let open_layout_reader_with_resource_limits_body = if has_typed_layout_api {
        let reader_name = format_ident!("{}LayoutReader", name);
        quote!(::core::result::Result::Ok(#reader_name::from_inner(Self::spec().open_layout_reader_with_resource_limits(path, limits)?)))
    } else {
        quote!(Self::spec().open_layout_reader_with_resource_limits(path, limits))
    };
    let open_layout_reader_trusted_body = if has_typed_layout_api {
        let reader_name = format_ident!("{}LayoutReader", name);
        quote!(::core::result::Result::Ok(#reader_name::from_inner(Self::spec().open_layout_reader_trusted_unbounded(path)?)))
    } else {
        quote!(Self::spec().open_layout_reader_trusted_unbounded(path))
    };
    let create_writer_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().create_writer(path)?))
    } else {
        quote!(Self::spec().create_writer(path))
    };
    let create_writer_with_limits_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().create_writer_with_limits(path, limits)?))
    } else {
        quote!(Self::spec().create_writer_with_limits(path, limits))
    };
    let create_writer_with_resource_limits_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().create_writer_with_resource_limits(path, limits)?))
    } else {
        quote!(Self::spec().create_writer_with_resource_limits(path, limits))
    };
    let create_writer_trusted_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().create_writer_trusted_unbounded(path)?))
    } else {
        quote!(Self::spec().create_writer_trusted_unbounded(path))
    };
    let open_writer_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().open_writer(path)?))
    } else {
        quote!(Self::spec().open_writer(path))
    };
    let open_writer_with_limits_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().open_writer_with_limits(path, limits)?))
    } else {
        quote!(Self::spec().open_writer_with_limits(path, limits))
    };
    let open_writer_with_resource_limits_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().open_writer_with_resource_limits(path, limits)?))
    } else {
        quote!(Self::spec().open_writer_with_resource_limits(path, limits))
    };
    let open_writer_trusted_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().open_writer_trusted_unbounded(path)?))
    } else {
        quote!(Self::spec().open_writer_trusted_unbounded(path))
    };
    let open_recover_writer_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().open_recover_writer(path)?))
    } else {
        quote!(Self::spec().open_recover_writer(path))
    };
    let open_recover_writer_with_limits_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().open_recover_writer_with_limits(path, limits)?))
    } else {
        quote!(Self::spec().open_recover_writer_with_limits(path, limits))
    };
    let open_recover_writer_with_resource_limits_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().open_recover_writer_with_resource_limits(path, limits)?))
    } else {
        quote!(Self::spec().open_recover_writer_with_resource_limits(path, limits))
    };
    let open_recover_writer_trusted_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote!(#writer_name::from_inner(Self::spec().open_recover_writer_trusted_unbounded(path)?))
    } else {
        quote!(Self::spec().open_recover_writer_trusted_unbounded(path))
    };
    let open_recover_writer_report_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote! {
            {
                let (writer, report) = Self::spec().open_recover_writer_with_report(path)?;
                ::core::result::Result::Ok((#writer_name::from_inner(writer)?, report))
            }
        }
    } else {
        quote!(Self::spec().open_recover_writer_with_report(path))
    };
    let open_recover_writer_report_with_limits_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote! {
            {
                let (writer, report) = Self::spec()
                    .open_recover_writer_with_report_and_limits(path, limits)?;
                ::core::result::Result::Ok((#writer_name::from_inner(writer)?, report))
            }
        }
    } else {
        quote!(Self::spec().open_recover_writer_with_report_and_limits(path, limits))
    };
    let open_recover_writer_report_with_resource_limits_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote! {
            {
                let (writer, report) = Self::spec()
                    .open_recover_writer_with_report_and_resource_limits(path, limits)?;
                ::core::result::Result::Ok((#writer_name::from_inner(writer)?, report))
            }
        }
    } else {
        quote!(Self::spec().open_recover_writer_with_report_and_resource_limits(path, limits))
    };
    let open_recover_writer_report_trusted_body = if typed_api_enabled {
        let writer_name = format_ident!("{}Writer", name);
        quote! {
            {
                let (writer, report) = Self::spec()
                    .open_recover_writer_with_report_trusted_unbounded(path)?;
                ::core::result::Result::Ok((#writer_name::from_inner(writer)?, report))
            }
        }
    } else {
        quote!(Self::spec().open_recover_writer_with_report_trusted_unbounded(path))
    };
    let open_reader_body = if typed_api_enabled {
        let reader_name = format_ident!("{}Reader", name);
        quote!(::core::result::Result::Ok(#reader_name::from_inner(Self::spec().open_reader(path)?)))
    } else {
        quote!(Self::spec().open_reader(path))
    };
    let open_reader_with_limits_body = if typed_api_enabled {
        let reader_name = format_ident!("{}Reader", name);
        quote!(::core::result::Result::Ok(#reader_name::from_inner(Self::spec().open_reader_with_limits(path, limits)?)))
    } else {
        quote!(Self::spec().open_reader_with_limits(path, limits))
    };
    let open_reader_with_resource_limits_body = if typed_api_enabled {
        let reader_name = format_ident!("{}Reader", name);
        quote!(::core::result::Result::Ok(#reader_name::from_inner(Self::spec().open_reader_with_resource_limits(path, limits)?)))
    } else {
        quote!(Self::spec().open_reader_with_resource_limits(path, limits))
    };
    let open_reader_trusted_body = if typed_api_enabled {
        let reader_name = format_ident!("{}Reader", name);
        quote!(::core::result::Result::Ok(#reader_name::from_inner(Self::spec().open_reader_trusted_unbounded(path)?)))
    } else {
        quote!(Self::spec().open_reader_trusted_unbounded(path))
    };
    let matrix_spec_step =
        matrix_spec_tokens(&dims, matrix_commit.as_ref(), &matrix_aux, &inline_blocks);
    let create_writer_with_dims_method = create_writer_with_dims_tokens(
        &name,
        &dims,
        matrix_commit.as_ref(),
        typed_api_enabled,
        &writer_return,
    );

    quote! {
        #matrix_type_defs
        #(#inline_block_defs)*

        #vis struct #name;

        impl #name {
            pub fn spec() -> ::varlit::__core::FormatSpec {
                #ring_check
                const BLOCKS: &[::varlit::__core::BlockDescriptor] = &[
                    #(#descriptors,)*
                ];
                const BLOCK_IDENTITIES: &[(
                    u32,
                    ::core::option::Option<::varlit::__core::Endian>,
                    bool,
                    u64,
                )] = &[
                    #(#block_identities,)*
                ];
                ::varlit::__core::FormatSpec::new(
                    #magic,
                    #version,
                    #endian,
                    #schema_hash,
                    #index,
                    #integrity,
                    #recovery,
                    #manifest,
                    BLOCKS,
                )
                .with_extension(#extension)
                .with_liveness_policy(#liveness)
                .with_header_slots(#header_slots)
                .with_commit_policy(#commit)
                .with_compression_policy(#compression)
                .with_read_limits(#read_limits)
                #matrix_spec_step
                #matrix_ring_step
                .with_block_identities(BLOCK_IDENTITIES)
                .with_layout(#layout)
                #keyed_storage_step
                #device_flush_step
                #schema_hash_step
            }

            pub fn clear_stale_writer_lock<P: AsRef<::std::path::Path>>(
                path: P,
                policy: ::varlit::__core::WriterLockBreakPolicy,
            ) -> ::varlit::__core::Result<()> {
                Self::spec().clear_stale_writer_lock(path, policy)
            }

            pub fn create<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().create(path)
            }

            pub fn create_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().create_with_limits(path, limits)
            }

            pub fn create_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().create_with_resource_limits(path, limits)
            }

            pub fn create_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().create_trusted_unbounded(path)
            }

            pub fn create_writer<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<#writer_return> {
                #create_writer_body
            }

            pub fn create_writer_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<#writer_return> {
                #create_writer_with_limits_body
            }

            pub fn create_writer_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<#writer_return> {
                #create_writer_with_resource_limits_body
            }

            pub fn create_writer_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<#writer_return> {
                #create_writer_trusted_body
            }

            pub fn create_layout_writer<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<#layout_writer_return> {
                #create_layout_writer_body
            }

            pub fn create_layout_writer_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #create_layout_writer_with_limits_body
            }

            pub fn create_layout_writer_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #create_layout_writer_with_resource_limits_body
            }

            pub fn create_layout_writer_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #create_layout_writer_trusted_body
            }

            pub fn create_layout_writer_with_header<P: AsRef<::std::path::Path>>(
                path: P,
                fields: &[::varlit::__core::LayoutFieldValue],
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #create_layout_writer_with_header_body
            }

            pub fn create_layout_writer_with_header_and_limits<P: AsRef<::std::path::Path>>(
                path: P,
                fields: &[::varlit::__core::LayoutFieldValue],
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #create_layout_writer_with_header_and_limits_body
            }

            pub fn create_layout_writer_with_header_and_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                fields: &[::varlit::__core::LayoutFieldValue],
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #create_layout_writer_with_header_and_resource_limits_body
            }

            pub fn create_layout_writer_with_header_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
                fields: &[::varlit::__core::LayoutFieldValue],
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #create_layout_writer_with_header_trusted_body
            }

            #create_writer_with_dims_method

            pub fn open<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open(path)
            }

            pub fn open_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_with_limits(path, limits)
            }

            pub fn open_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_with_resource_limits(path, limits)
            }

            pub fn open_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_trusted_unbounded(path)
            }

            pub fn open_writer<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<#writer_return> {
                #open_writer_body
            }

            pub fn open_writer_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<#writer_return> {
                #open_writer_with_limits_body
            }

            pub fn open_writer_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<#writer_return> {
                #open_writer_with_resource_limits_body
            }

            pub fn open_writer_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<#writer_return> {
                #open_writer_trusted_body
            }

            pub fn open_layout_writer<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<#layout_writer_return> {
                #open_layout_writer_body
            }

            pub fn open_layout_writer_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #open_layout_writer_with_limits_body
            }

            pub fn open_layout_writer_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #open_layout_writer_with_resource_limits_body
            }

            pub fn open_layout_writer_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<#layout_writer_return> {
                #open_layout_writer_trusted_body
            }

            pub fn open_readonly<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_readonly(path)
            }

            /// Reads an entry's stored payload through the pathname, with
            /// this format compiled in. Path-based and non-snapshot: prefer
            /// an opened reader.
            pub fn read_payload<P: AsRef<::std::path::Path>>(
                entry: &::varlit::__core::RecordIndexEntry,
                path: P,
            ) -> ::varlit::__core::Result<::std::vec::Vec<u8>> {
                entry.__read_payload(Self::spec(), path.as_ref())
            }

            /// [`Self::read_payload`] under an allocation ceiling.
            pub fn read_payload_limited<P: AsRef<::std::path::Path>>(
                entry: &::varlit::__core::RecordIndexEntry,
                path: P,
                limit: u64,
            ) -> ::varlit::__core::Result<::std::vec::Vec<u8>> {
                entry.__read_payload_limited(Self::spec(), path.as_ref(), limit)
            }

            /// Reads and decodes an entry's logical payload through the
            /// pathname, with this format compiled in. Path-based and
            /// non-snapshot: prefer an opened reader.
            pub fn read_logical_payload<P: AsRef<::std::path::Path>>(
                entry: &::varlit::__core::RecordIndexEntry,
                path: P,
            ) -> ::varlit::__core::Result<::std::vec::Vec<u8>> {
                entry.__read_logical_payload_limited(Self::spec(), path.as_ref(), u64::MAX, u64::MAX)
            }

            /// [`Self::read_logical_payload`] under separate stored and
            /// logical allocation ceilings.
            pub fn read_logical_payload_limited<P: AsRef<::std::path::Path>>(
                entry: &::varlit::__core::RecordIndexEntry,
                path: P,
                physical_limit: u64,
                logical_limit: u64,
            ) -> ::varlit::__core::Result<::std::vec::Vec<u8>> {
                entry.__read_logical_payload_limited(
                    Self::spec(),
                    path.as_ref(),
                    physical_limit,
                    logical_limit,
                )
            }

            /// [`Self::read_logical_payload`] with runtime resource limits
            /// overlaid on this format's compiled ones.
            pub fn read_logical_payload_with_resource_limits<P: AsRef<::std::path::Path>>(
                entry: &::varlit::__core::RecordIndexEntry,
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<::std::vec::Vec<u8>> {
                entry.__read_logical_payload_limited(
                    Self::spec().with_resource_limits(limits),
                    path.as_ref(),
                    u64::MAX,
                    u64::MAX,
                )
            }

            pub fn open_readonly_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_readonly_with_limits(path, limits)
            }

            pub fn open_readonly_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_readonly_with_resource_limits(path, limits)
            }

            pub fn open_readonly_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_readonly_trusted_unbounded(path)
            }

            pub fn open_reader<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<#reader_return> {
                #open_reader_body
            }

            pub fn open_reader_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<#reader_return> {
                #open_reader_with_limits_body
            }

            pub fn open_reader_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<#reader_return> {
                #open_reader_with_resource_limits_body
            }

            pub fn open_reader_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<#reader_return> {
                #open_reader_trusted_body
            }

            #high_cardinality_constructors

            pub fn open_layout_reader<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<#layout_reader_return> {
                #open_layout_reader_body
            }

            pub fn open_layout_reader_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<#layout_reader_return> {
                #open_layout_reader_with_limits_body
            }

            pub fn open_layout_reader_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<#layout_reader_return> {
                #open_layout_reader_with_resource_limits_body
            }

            pub fn open_layout_reader_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<#layout_reader_return> {
                #open_layout_reader_trusted_body
            }

            pub fn inspect_layout_file<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<::varlit::__core::LayoutFileInfo> {
                Self::spec().inspect_layout_file(path)
            }

            pub fn inspect_layout_file_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::LayoutFileInfo> {
                Self::spec().inspect_layout_file_with_limits(path, limits)
            }

            pub fn inspect_layout_file_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::LayoutFileInfo> {
                Self::spec().inspect_layout_file_with_resource_limits(path, limits)
            }

            pub fn inspect_layout_file_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<::varlit::__core::LayoutFileInfo> {
                Self::spec().inspect_layout_file_trusted_unbounded(path)
            }

            pub fn inspect_layout_file_report<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<::varlit::__core::LayoutScanReport> {
                Self::spec().inspect_layout_file_report(path)
            }

            pub fn inspect_layout_file_report_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::LayoutScanReport> {
                Self::spec().inspect_layout_file_report_with_limits(path, limits)
            }

            pub fn inspect_layout_file_report_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::LayoutScanReport> {
                Self::spec().inspect_layout_file_report_with_resource_limits(path, limits)
            }

            pub fn inspect_layout_file_report_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<::varlit::__core::LayoutScanReport> {
                Self::spec().inspect_layout_file_report_trusted_unbounded(path)
            }

            pub fn open_recover<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_recover(path)
            }

            pub fn open_recover_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_recover_with_limits(path, limits)
            }

            pub fn open_recover_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_recover_with_resource_limits(path, limits)
            }

            pub fn open_recover_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<::varlit::__core::VarlitFile> {
                Self::spec().open_recover_trusted_unbounded(path)
            }

            pub fn open_recover_writer<P: AsRef<::std::path::Path>>(path: P) -> ::varlit::__core::Result<#writer_return> {
                #open_recover_writer_body
            }

            pub fn open_recover_writer_with_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<#writer_return> {
                #open_recover_writer_with_limits_body
            }

            pub fn open_recover_writer_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<#writer_return> {
                #open_recover_writer_with_resource_limits_body
            }

            pub fn open_recover_writer_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<#writer_return> {
                #open_recover_writer_trusted_body
            }

            pub fn open_recover_with_report<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<(::varlit::__core::VarlitFile, ::varlit::__core::RecoveryReport)> {
                Self::spec().open_recover_with_report(path)
            }

            pub fn open_recover_with_report_and_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<(::varlit::__core::VarlitFile, ::varlit::__core::RecoveryReport)> {
                Self::spec().open_recover_with_report_and_limits(path, limits)
            }

            pub fn open_recover_with_report_and_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<(::varlit::__core::VarlitFile, ::varlit::__core::RecoveryReport)> {
                Self::spec().open_recover_with_report_and_resource_limits(path, limits)
            }

            pub fn open_recover_with_report_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<(::varlit::__core::VarlitFile, ::varlit::__core::RecoveryReport)> {
                Self::spec().open_recover_with_report_trusted_unbounded(path)
            }

            pub fn open_recover_writer_with_report<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<(#writer_return, ::varlit::__core::RecoveryReport)> {
                #open_recover_writer_report_body
            }

            pub fn open_recover_writer_with_report_and_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ReadLimits,
            ) -> ::varlit::__core::Result<(#writer_return, ::varlit::__core::RecoveryReport)> {
                #open_recover_writer_report_with_limits_body
            }

            pub fn open_recover_writer_with_report_and_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<(#writer_return, ::varlit::__core::RecoveryReport)> {
                #open_recover_writer_report_with_resource_limits_body
            }

            pub fn open_recover_writer_with_report_trusted_unbounded<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<(#writer_return, ::varlit::__core::RecoveryReport)> {
                #open_recover_writer_report_trusted_body
            }

            pub fn diagnostics() -> ::varlit::__core::FormatDiagnostics {
                Self::spec().diagnostics()
            }

            pub fn diagnose_file<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::FormatDiagnostics {
                Self::spec().diagnose_file(path)
            }

            /// Explicitly checks a quiescent file with every declared block type.
            /// Missing coverage cannot pass. See `FileCheckReport` for scope
            /// and external callback/file-stability preconditions.
            pub fn check_file<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::Result<::varlit::__core::FileCheckReport> {
                Self::check_file_with_resource_limits(path, Self::spec().read_limits)
            }

            /// Checks with explicit finite runtime limits. Stored CRC and
            /// structural checks remain required regardless of read policy.
            pub fn check_file_with_resource_limits<P: AsRef<::std::path::Path>>(
                path: P,
                limits: ::varlit::__core::ResourceLimits,
            ) -> ::varlit::__core::Result<::varlit::__core::FileCheckReport> {
                ::varlit::__core::check_file(Self::spec().with_resource_limits(limits), path, &[#(#record_validators,)*])
            }

            pub fn self_test<P: AsRef<::std::path::Path>>(
                path: P,
            ) -> ::varlit::__core::FormatSelfTest {
                Self::spec().self_test(path)
            }
        }

        #(#duplicate_asserts)*
        #typed_api
        #high_cardinality_api
        #layout_typed_api
    }
}

include!("format_emit/layout.rs");
include!("format_emit/matrix_types.rs");
include!("format_emit/layout_api.rs");
include!("format_emit/high_cardinality.rs");
include!("format_emit/typed_api.rs");
include!("format_emit/matrix_api.rs");
include!("format_emit/keyed_api.rs");
