// Tokens for a format's layout descriptors.

// Included by `format_emit.rs`, whose module it shares.

pub(super) fn layout_tokens(
    preset: Option<LayoutPresetChoice>,
    file_header: Option<&LayoutFileHeader>,
    segments: &[LayoutSegment],
) -> TokenStream2 {
    let has_parts = file_header.is_some() || !segments.is_empty();
    let preset = preset.unwrap_or(if !has_parts {
        LayoutPresetChoice::VarlitNative
    } else {
        LayoutPresetChoice::None
    });
    let preset_tokens = layout_preset_tokens(preset);
    if !has_parts {
        return match preset {
            LayoutPresetChoice::VarlitNative => {
                quote!(::varlit::__core::LayoutSpec::varlit_native())
            }
            LayoutPresetChoice::None => quote!(::varlit::__core::LayoutSpec::none()),
            LayoutPresetChoice::Custom => {
                quote!(::varlit::__core::LayoutSpec::custom(&[]))
            }
        };
    }

    let header_fields_const = format_ident!("__VARLIT_LAYOUT_FILE_HEADER_FIELDS");
    let header_field_const = file_header
        .map(|header| {
            let fields = header.fields.iter().map(layout_field_tokens);
            quote! {
                const #header_fields_const: &[::varlit::__core::LayoutFieldDescriptor] = &[
                    #(#fields,)*
                ];
            }
        })
        .unwrap_or_else(|| quote!());
    let header_part = file_header
        .map(|header| {
            let name = &header.name;
            quote! {
                ::varlit::__core::LayoutPartDescriptor::new(stringify!(#name), ::varlit::__core::LayoutPartKind::FileHeader(
                        ::varlit::__core::FileHeaderDescriptor::new(stringify!(#name), #header_fields_const)
                    )),
            }
        })
        .unwrap_or_else(|| quote!());

    let lead_field_const_names: Vec<_> = (0..segments.len())
        .map(|index| format_ident!("__VARLIT_LAYOUT_LEAD_IN_FIELDS_{index}"))
        .collect();
    let footer_field_const_names: Vec<_> = (0..segments.len())
        .map(|index| format_ident!("__VARLIT_LAYOUT_FOOTER_FIELDS_{index}"))
        .collect();
    let lead_field_consts =
        segments
            .iter()
            .zip(lead_field_const_names.iter())
            .map(|(segment, const_name)| {
                let fields = segment.lead_in.fields.iter().map(layout_field_tokens);
                quote! {
                    const #const_name: &[::varlit::__core::LayoutFieldDescriptor] = &[
                        #(#fields,)*
                    ];
                }
            });
    let footer_field_consts = segments
        .iter()
        .zip(footer_field_const_names.iter())
        .filter_map(|(segment, const_name)| {
            segment.footer.as_ref().map(|footer| {
                let fields = footer.fields.iter().map(layout_field_tokens);
                quote! {
                    const #const_name: &[::varlit::__core::LayoutFieldDescriptor] = &[
                        #(#fields,)*
                    ];
                }
            })
        });
    let parts = segments
        .iter()
        .zip(lead_field_const_names.iter())
        .zip(footer_field_const_names.iter())
        .map(|((segment, fields), footer_fields)| {
            let name = &segment.name;
            let repeat = segment_repeat_tokens(segment.repeat);
            let lead_in = &segment.lead_in.name;
            let metadata = &segment.metadata;
            let raw_region = &segment.raw_region;
            let footer = segment
                .footer
                .as_ref()
                .map(|footer| {
                    let footer_name = &footer.name;
                    quote! {
                        ::core::option::Option::Some(::varlit::__core::FooterDescriptor::new(stringify!(#footer_name), #footer_fields))
                    }
                })
                .unwrap_or_else(|| quote!(::core::option::Option::None));
            quote! {
                ::varlit::__core::LayoutPartDescriptor::new(stringify!(#name), ::varlit::__core::LayoutPartKind::Segment(
                        ::varlit::__core::SegmentDescriptor::new(stringify!(#name), #repeat, ::varlit::__core::LeadInDescriptor::new(stringify!(#lead_in), #fields), ::varlit::__core::MetadataDescriptor::new(stringify!(#metadata), ::varlit::__core::LayoutBytesSource::Caller), ::varlit::__core::RawRegionDescriptor::new(stringify!(#raw_region), ::varlit::__core::LayoutBytesSource::Caller), #footer)
                    ))
            }
        });

    quote! {
        {
            #header_field_const
            #(#lead_field_consts)*
            #(#footer_field_consts)*
            const __VARLIT_LAYOUT_PARTS: &[::varlit::__core::LayoutPartDescriptor] = &[
                #header_part
                #(#parts,)*
            ];
            ::varlit::__core::LayoutSpec::new(#preset_tokens, __VARLIT_LAYOUT_PARTS)
        }
    }
}

pub(super) fn layout_field_tokens(field: &LayoutField) -> TokenStream2 {
    let name = &field.name;
    let ty = layout_field_type_tokens(&field.ty);
    let source = layout_field_source_tokens(&field.source);
    quote! {
        ::varlit::__core::LayoutFieldDescriptor::new(stringify!(#name), #ty, #source, None)
    }
}

pub(super) fn layout_preset_tokens(preset: LayoutPresetChoice) -> TokenStream2 {
    match preset {
        LayoutPresetChoice::VarlitNative => {
            quote!(::varlit::__core::LayoutPreset::VarlitNative)
        }
        LayoutPresetChoice::None => quote!(::varlit::__core::LayoutPreset::None),
        LayoutPresetChoice::Custom => quote!(::varlit::__core::LayoutPreset::Custom),
    }
}

pub(super) fn segment_repeat_tokens(repeat: SegmentRepeatChoice) -> TokenStream2 {
    match repeat {
        SegmentRepeatChoice::Once => quote!(::varlit::__core::SegmentRepeat::Once),
        SegmentRepeatChoice::UntilEof => quote!(::varlit::__core::SegmentRepeat::UntilEof),
    }
}

pub(super) fn layout_field_type_tokens(ty: &LayoutFieldTypeChoice) -> TokenStream2 {
    match ty {
        LayoutFieldTypeChoice::Bytes(len) => {
            quote!(::varlit::__core::LayoutFieldType::Bytes { len: #len })
        }
        LayoutFieldTypeChoice::U8 => quote!(::varlit::__core::LayoutFieldType::U8),
        LayoutFieldTypeChoice::U16 => quote!(::varlit::__core::LayoutFieldType::U16),
        LayoutFieldTypeChoice::U32 => quote!(::varlit::__core::LayoutFieldType::U32),
        LayoutFieldTypeChoice::U64 => quote!(::varlit::__core::LayoutFieldType::U64),
        LayoutFieldTypeChoice::I64 => quote!(::varlit::__core::LayoutFieldType::I64),
    }
}

pub(super) fn layout_field_source_tokens(source: &LayoutFieldSourceChoice) -> TokenStream2 {
    match source {
        LayoutFieldSourceChoice::LiteralBytes(bytes) => {
            quote!(::varlit::__core::LayoutFieldSource::LiteralBytes(#bytes))
        }
        LayoutFieldSourceChoice::LiteralU64(value) => {
            quote!(::varlit::__core::LayoutFieldSource::LiteralU64(#value))
        }
        LayoutFieldSourceChoice::LiteralI64(value) => {
            quote!(::varlit::__core::LayoutFieldSource::LiteralI64(#value))
        }
        LayoutFieldSourceChoice::Caller => {
            quote!(::varlit::__core::LayoutFieldSource::Caller)
        }
        LayoutFieldSourceChoice::Finalize(finalize) => {
            let target = layout_anchor_tokens(finalize.target);
            let relative_to = layout_anchor_tokens(finalize.relative_to);
            quote! {
                ::varlit::__core::LayoutFieldSource::Finalize(
                    ::varlit::__core::LayoutFinalize::new(#target, #relative_to)
                )
            }
        }
    }
}

pub(super) fn layout_anchor_tokens(anchor: LayoutAnchorChoice) -> TokenStream2 {
    match anchor {
        LayoutAnchorChoice::SegmentStart => quote!(::varlit::__core::LayoutAnchor::SegmentStart),
        LayoutAnchorChoice::AfterLeadIn => quote!(::varlit::__core::LayoutAnchor::AfterLeadIn),
        LayoutAnchorChoice::MetadataStart => {
            quote!(::varlit::__core::LayoutAnchor::MetadataStart)
        }
        LayoutAnchorChoice::RawRegionStart => {
            quote!(::varlit::__core::LayoutAnchor::RawRegionStart)
        }
        LayoutAnchorChoice::SegmentEnd => quote!(::varlit::__core::LayoutAnchor::SegmentEnd),
        LayoutAnchorChoice::FooterStart => quote!(::varlit::__core::LayoutAnchor::FooterStart),
        LayoutAnchorChoice::FooterEnd => quote!(::varlit::__core::LayoutAnchor::FooterEnd),
    }
}

pub(super) fn index_tokens(choice: IndexChoice) -> TokenStream2 {
    let scan_on_open = choice.scan_on_open;
    let checkpoint_on_flush = choice.checkpoint_on_flush;
    let block_offset_chain = choice.block_offset_chain;
    let keyed_offset_chain = choice.keyed_offset_chain;
    let header_tails = choice.header_tails;
    quote! {
        ::varlit::__core::IndexPolicy::new(
            #scan_on_open,
            #checkpoint_on_flush,
            #block_offset_chain,
            #keyed_offset_chain,
        )
        .with_header_tails(#header_tails)
    }
}

pub(super) fn commit_tokens(choice: CommitChoice) -> TokenStream2 {
    match choice {
        CommitChoice::None => quote!(::varlit::__core::CommitPolicy::None),
        CommitChoice::RecordFooter => quote!(::varlit::__core::CommitPolicy::RecordFooter),
        CommitChoice::TransactionMarkerOnFlush => quote! {
            ::varlit::__core::CommitPolicy::TransactionMarker(
                ::varlit::__core::TransactionMarkerMode::OnFlush
            )
        },
        CommitChoice::TransactionMarkerExplicit => quote! {
            ::varlit::__core::CommitPolicy::TransactionMarker(
                ::varlit::__core::TransactionMarkerMode::Explicit
            )
        },
        CommitChoice::TransactionMarkerOnFlushSingleBarrier => quote! {
            ::varlit::__core::CommitPolicy::TransactionMarker(
                ::varlit::__core::TransactionMarkerMode::OnFlushSingleBarrier
            )
        },
        CommitChoice::TransactionMarkerExplicitSingleBarrier => quote! {
            ::varlit::__core::CommitPolicy::TransactionMarker(
                ::varlit::__core::TransactionMarkerMode::ExplicitSingleBarrier
            )
        },
        CommitChoice::TransactionMarkerOnFlushLinked => quote! {
            ::varlit::__core::CommitPolicy::TransactionMarker(
                ::varlit::__core::TransactionMarkerMode::OnFlushLinked
            )
        },
        CommitChoice::TransactionMarkerExplicitLinked => quote! {
            ::varlit::__core::CommitPolicy::TransactionMarker(
                ::varlit::__core::TransactionMarkerMode::ExplicitLinked
            )
        },
    }
}
