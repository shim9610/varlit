// Tokens for the typed layout API: headers, segments and readers.

// Included by `format_emit.rs`, whose module it shares.

pub(super) fn layout_typed_api_tokens(
    vis: &Visibility,
    format_name: &Ident,
    file_header: Option<&LayoutFileHeader>,
    segments: &[LayoutSegment],
) -> TokenStream2 {
    let reader_name = format_ident!("{}LayoutReader", format_name);
    let writer_name = format_ident!("{}LayoutWriter", format_name);
    let spec_check = from_inner_spec_check(format_name);
    let header_tokens = file_header
        .map(|header| layout_header_typed_tokens(vis, format_name, &writer_name, header))
        .unwrap_or_else(|| quote!());
    let reader_header_methods = file_header
        .map(|header| layout_reader_header_method_tokens(format_name, header))
        .unwrap_or_else(|| quote!());
    let segment_types = segments
        .iter()
        .map(|segment| layout_segment_typed_tokens(vis, format_name, segment));
    let writer_segment_methods = segments
        .iter()
        .map(|segment| layout_writer_segment_method_tokens(format_name, segment));
    let reader_segment_methods = segments
        .iter()
        .map(|segment| layout_reader_segment_methods_tokens(format_name, segment));

    quote! {
        #header_tokens
        #(#segment_types)*

        #[derive(Debug)]
        #vis struct #reader_name {
            inner: ::varlit::__core::LayoutReader,
            /// Per-name segment ordinal table. The OUTER vector holds one entry
            /// per segment kind actually present in the file — a handful, fixed
            /// by the format and independent of the segment count — and the
            /// inner vector maps that kind's ordinal to the absolute segment
            /// index. Without it every typed accessor re-derived the index by
            /// scanning `segments()` from the start, so an ordered pass over N
            /// segments cost O(N^2).
            ///
            /// Built on first typed access rather than at open: `LayoutReader`
            /// exposes no `&mut self` method, so `segments()` cannot change
            /// after open, and an open that never reaches a typed accessor pays
            /// nothing. Reader-local `OnceCell` needs no synchronization and
            /// keeps reads as `&self`. The wrapper is Send + !Sync: move it to
            /// another thread, or open a separate reader for that thread.
            segment_ordinals: ::std::cell::OnceCell<
                ::std::vec::Vec<(&'static str, ::std::vec::Vec<usize>)>,
            >,
        }

        impl #reader_name {
            /// Wraps an open `LayoutReader`. Refuses a handle opened with
            /// another format's spec: another magic (`Error::InvalidMagic`)
            /// or another computed schema hash
            /// (`Error::SchemaHashMismatch`). Limits may differ.
            pub fn from_inner(
                inner: ::varlit::__core::LayoutReader,
            ) -> ::varlit::__core::Result<Self> {
                #spec_check
                ::core::result::Result::Ok(Self {
                    inner,
                    segment_ordinals: ::std::cell::OnceCell::new(),
                })
            }

            pub fn into_inner(self) -> ::varlit::__core::LayoutReader {
                self.inner
            }

            pub fn spec(&self) -> ::varlit::__core::FormatSpec {
                self.inner.spec()
            }

            pub fn path(&self) -> &::std::path::Path {
                self.inner.path()
            }

            pub fn file_header_len(&self) -> u64 {
                self.inner.file_header_len()
            }

            pub fn segment_count(&self) -> usize {
                self.inner.segment_count()
            }

            pub fn segment(
                &self,
                index: usize,
            ) -> ::varlit::__core::Result<
                ::core::option::Option<::varlit::__core::LayoutSegmentInfo>,
            > {
                self.inner.segment(index)
            }

            pub fn segments(
                &self,
            ) -> impl ::core::iter::Iterator<
                Item = ::varlit::__core::Result<::varlit::__core::LayoutSegmentInfo>,
            > + '_ {
                self.inner.segments()
            }

            pub fn segments_into(
                &self,
                out: &mut ::std::vec::Vec<::varlit::__core::LayoutSegmentInfo>,
            ) -> ::varlit::__core::Result<()> {
                self.inner.segments_into(out)
            }

            /// See `LayoutReader::read_metadata_into`.
            pub fn read_metadata_into(
                &self,
                index: usize,
                out: &mut ::std::vec::Vec<u8>,
            ) -> ::varlit::__core::Result<()> {
                self.inner.read_metadata_into(index, out)
            }

            /// See `LayoutReader::read_metadata_range_into`.
            pub fn read_metadata_range_into(
                &self,
                index: usize,
                offset: u64,
                len: u64,
                out: &mut ::std::vec::Vec<u8>,
            ) -> ::varlit::__core::Result<()> {
                self.inner.read_metadata_range_into(index, offset, len, out)
            }

            /// See `LayoutReader::read_raw_into`.
            pub fn read_raw_into(
                &self,
                index: usize,
                out: &mut ::std::vec::Vec<u8>,
            ) -> ::varlit::__core::Result<()> {
                self.inner.read_raw_into(index, out)
            }

            /// See `LayoutReader::read_raw_range_into`.
            pub fn read_raw_range_into(
                &self,
                index: usize,
                offset: u64,
                len: u64,
                out: &mut ::std::vec::Vec<u8>,
            ) -> ::varlit::__core::Result<()> {
                self.inner.read_raw_range_into(index, offset, len, out)
            }

            fn __varlit_layout_segment_ordinals(
                &self,
            ) -> &[(&'static str, ::std::vec::Vec<usize>)] {
                self.segment_ordinals.get_or_init(|| {
                    let mut table: ::std::vec::Vec<
                        (&'static str, ::std::vec::Vec<usize>),
                    > = ::std::vec::Vec::new();
                    for (index, segment) in self.inner.segments().enumerate() {
                        let ::core::result::Result::Ok(segment) = segment else {
                            // A segment that cannot be produced stops the table
                            // here. The per-segment accessors below then report
                            // `None` past this point rather than a wrong
                            // ordinal, which is the same answer they gave for a
                            // file with fewer segments.
                            break;
                        };
                        match table.iter_mut().find(|(name, _)| *name == segment.name) {
                            ::core::option::Option::Some((_, ordinals)) => {
                                ordinals.push(index);
                            }
                            ::core::option::Option::None => {
                                table.push((segment.name, ::std::vec![index]));
                            }
                        }
                    }
                    table
                })
            }

            fn __varlit_layout_segment_index(
                &self,
                name: &'static str,
                ordinal: usize,
            ) -> ::varlit::__core::Result<usize> {
                self.__varlit_layout_segment_ordinals()
                    .iter()
                    .find(|(entry, _)| *entry == name)
                    .and_then(|(_, ordinals)| ordinals.get(ordinal).copied())
                    .ok_or_else(|| ::varlit::__core::Error::LayoutSegmentIndexOutOfBounds {
                        segment: name.to_string(),
                        index: ordinal,
                    })
            }

            #reader_header_methods
            #(#reader_segment_methods)*
        }

        #[derive(Debug)]
        #vis struct #writer_name {
            inner: ::varlit::__core::LayoutWriter,
        }

        impl #writer_name {
            /// Wraps an open `LayoutWriter`. Refuses a handle opened with
            /// another format's spec: another magic (`Error::InvalidMagic`)
            /// or another computed schema hash
            /// (`Error::SchemaHashMismatch`). Limits may differ.
            pub fn from_inner(
                inner: ::varlit::__core::LayoutWriter,
            ) -> ::varlit::__core::Result<Self> {
                #spec_check
                ::core::result::Result::Ok(Self { inner })
            }

            pub fn into_inner(self) -> ::varlit::__core::LayoutWriter {
                self.inner
            }

            pub fn spec(&self) -> ::varlit::__core::FormatSpec {
                self.inner.spec()
            }

            pub fn path(&self) -> &::std::path::Path {
                self.inner.path()
            }

            pub fn write_segment(
                &mut self,
                segment: ::varlit::__core::SegmentWrite<'_>,
            ) -> ::varlit::__core::Result<::varlit::__core::LayoutSegmentInfo> {
                self.inner.write_segment(segment)
            }

            pub fn write_segment_streamed<M, R>(
                &mut self,
                segment: ::varlit::__core::SegmentWriteStream<'_, M, R>,
            ) -> ::varlit::__core::Result<::varlit::__core::LayoutSegmentInfo>
            where
                M: FnOnce(&mut dyn ::std::io::Write) -> ::varlit::__core::Result<()>,
                R: FnOnce(&mut dyn ::std::io::Write) -> ::varlit::__core::Result<()>,
            {
                self.inner.write_segment_streamed(segment)
            }

            pub fn flush(&mut self) -> ::varlit::__core::Result<()> {
                self.inner.flush()
            }

            pub fn sync(&mut self) -> ::varlit::__core::Result<()> {
                self.inner.sync()
            }

            #(#writer_segment_methods)*
        }
    }
}

pub(super) fn layout_header_typed_tokens(
    vis: &Visibility,
    format_name: &Ident,
    writer_name: &Ident,
    header: &LayoutFileHeader,
) -> TokenStream2 {
    let fields_name = format_ident!("{}{}LayoutFields", format_name, header.name);
    let info_name = format_ident!("{}{}LayoutInfo", format_name, header.name);
    let field_struct = layout_field_struct_tokens(vis, &fields_name, &header.fields);
    let getters = header
        .fields
        .iter()
        .map(layout_file_header_info_field_getter);
    quote! {
        #field_struct

        #[derive(Clone, Debug, PartialEq, Eq)]
        #vis struct #info_name {
            fields: ::std::vec::Vec<::varlit::__core::LayoutFieldValue>,
        }

        impl #info_name {
            pub fn from_fields(fields: ::std::vec::Vec<::varlit::__core::LayoutFieldValue>) -> Self {
                Self { fields }
            }

            pub fn fields(&self) -> &[::varlit::__core::LayoutFieldValue] {
                &self.fields
            }

            pub fn field(&self, name: &str) -> ::core::option::Option<&::varlit::__core::LayoutValue> {
                self.fields
                    .iter()
                    .find(|field| field.name == name)
                    .map(|field| &field.value)
            }

            #(#getters)*
        }

        impl #format_name {
            pub fn create_layout_writer_with_typed_header<P: AsRef<::std::path::Path>>(
                path: P,
                header: #fields_name,
            ) -> ::varlit::__core::Result<#writer_name> {
                let fields = header.__varlit_layout_values()?;
                #writer_name::from_inner(
                    Self::spec().create_layout_writer_with_header(path, &fields)?
                )
            }
        }
    }
}

pub(super) fn layout_reader_header_method_tokens(
    format_name: &Ident,
    header: &LayoutFileHeader,
) -> TokenStream2 {
    let info_name = format_ident!("{}{}LayoutInfo", format_name, header.name);
    quote! {
        pub fn file_header(&self) -> #info_name {
            #info_name::from_fields(self.inner.file_header_fields().to_vec())
        }

        pub fn file_header_fields(&self) -> &[::varlit::__core::LayoutFieldValue] {
            self.inner.file_header_fields()
        }

        pub fn file_header_field(
            &self,
            name: &str,
        ) -> ::core::option::Option<&::varlit::__core::LayoutValue> {
            self.inner.file_header_field(name)
        }
    }
}

pub(super) fn layout_segment_typed_tokens(
    vis: &Visibility,
    format_name: &Ident,
    segment: &LayoutSegment,
) -> TokenStream2 {
    let field_type = format_ident!("{}{}LayoutFields", format_name, segment.name);
    let footer_field_type = format_ident!("{}{}LayoutFooterFields", format_name, segment.name);
    let write_type = format_ident!("{}{}LayoutWrite", format_name, segment.name);
    let info_type = format_ident!("{}{}LayoutInfo", format_name, segment.name);
    let field_struct = layout_field_struct_tokens(vis, &field_type, &segment.lead_in.fields);
    let footer_fields = segment
        .footer
        .as_ref()
        .map(|footer| footer.fields.as_slice())
        .unwrap_or(&[]);
    let footer_field_struct = layout_field_struct_tokens(vis, &footer_field_type, footer_fields);
    let lead_in_getters = segment.lead_in.fields.iter().map(layout_info_field_getter);
    let footer_getters = footer_fields.iter().map(layout_info_footer_field_getter);

    quote! {
        #field_struct
        #footer_field_struct

        #[derive(Clone, Debug)]
        #vis struct #write_type<'a> {
            pub fields: #field_type,
            pub footer_fields: #footer_field_type,
            pub metadata: &'a [u8],
            pub raw: &'a [u8],
        }

        #[derive(Clone, Debug, PartialEq, Eq)]
        #vis struct #info_type {
            inner: ::varlit::__core::LayoutSegmentInfo,
        }

        impl #info_type {
            pub fn from_inner(inner: ::varlit::__core::LayoutSegmentInfo) -> Self {
                Self { inner }
            }

            pub fn as_layout_segment_info(&self) -> &::varlit::__core::LayoutSegmentInfo {
                &self.inner
            }

            pub fn into_layout_segment_info(self) -> ::varlit::__core::LayoutSegmentInfo {
                self.inner
            }

            pub fn segment_start(&self) -> u64 {
                self.inner.segment_start
            }

            pub fn metadata_len(&self) -> u64 {
                self.inner.metadata_len
            }

            pub fn raw_len(&self) -> u64 {
                self.inner.raw_len
            }

            pub fn segment_end(&self) -> u64 {
                self.inner.segment_end
            }

            #(#lead_in_getters)*
            #(#footer_getters)*
        }
    }
}

pub(super) fn layout_writer_segment_method_tokens(
    format_name: &Ident,
    segment: &LayoutSegment,
) -> TokenStream2 {
    let method = format_ident!("write_{}", singular_method_name(&segment.name));
    let streamed_method = format_ident!("write_{}_streamed", singular_method_name(&segment.name));
    let write_type = format_ident!("{}{}LayoutWrite", format_name, segment.name);
    let field_type = format_ident!("{}{}LayoutFields", format_name, segment.name);
    let footer_field_type = format_ident!("{}{}LayoutFooterFields", format_name, segment.name);
    let info_type = format_ident!("{}{}LayoutInfo", format_name, segment.name);
    let segment_name = segment.name.to_string();
    quote! {
        pub fn #method(
            &mut self,
            segment: #write_type<'_>,
        ) -> ::varlit::__core::Result<#info_type> {
            let fields = segment.fields.__varlit_layout_values()?;
            let footer_fields = segment.footer_fields.__varlit_layout_values()?;
            let info = self.inner.write_segment(::varlit::__core::SegmentWrite::new(#segment_name, &fields, &footer_fields, segment.metadata, segment.raw))?;
            ::core::result::Result::Ok(#info_type::from_inner(info))
        }

        pub fn #streamed_method<M, R>(
            &mut self,
            fields: #field_type,
            footer_fields: #footer_field_type,
            write_metadata: M,
            write_raw: R,
        ) -> ::varlit::__core::Result<#info_type>
        where
            M: FnOnce(&mut dyn ::std::io::Write) -> ::varlit::__core::Result<()>,
            R: FnOnce(&mut dyn ::std::io::Write) -> ::varlit::__core::Result<()>,
        {
            let fields = fields.__varlit_layout_values()?;
            let footer_fields = footer_fields.__varlit_layout_values()?;
            let info = self.inner.write_segment_streamed(::varlit::__core::SegmentWriteStream::new(#segment_name, &fields, &footer_fields, write_metadata, write_raw))?;
            ::core::result::Result::Ok(#info_type::from_inner(info))
        }
    }
}

pub(super) fn layout_reader_segment_methods_tokens(
    format_name: &Ident,
    segment: &LayoutSegment,
) -> TokenStream2 {
    let plural = plural_method_ident(&segment.name);
    let plural_into = format_ident!("{}_into", plural_method_ident(&segment.name));
    let singular = format_ident!("{}", singular_method_name(&segment.name));
    let read_metadata = format_ident!("read_{}_metadata_into", singular_method_name(&segment.name));
    let read_metadata_range = format_ident!(
        "read_{}_metadata_range_into",
        singular_method_name(&segment.name)
    );
    let read_raw = format_ident!("read_{}_raw_into", singular_method_name(&segment.name));
    let read_raw_range = format_ident!(
        "read_{}_raw_range_into",
        singular_method_name(&segment.name)
    );
    let info_type = format_ident!("{}{}LayoutInfo", format_name, segment.name);
    let segment_name = segment.name.to_string();
    quote! {
        pub fn #plural(&self) -> ::varlit::__core::Result<::std::vec::Vec<#info_type>> {
            let mut out = ::std::vec::Vec::new();
            self.#plural_into(&mut out)?;
            ::core::result::Result::Ok(out)
        }

        /// Fills the caller's buffer. `out` is cleared and then extended.
        ///
        /// This also stopped deep-cloning: the segment is produced once and
        /// moved, where the allocating form used to clone every matching
        /// segment on top of the reader's own copy of it.
        pub fn #plural_into(
            &self,
            out: &mut ::std::vec::Vec<#info_type>,
        ) -> ::varlit::__core::Result<()> {
            out.clear();
            for segment in self.inner.segments() {
                let segment = segment?;
                if segment.name == #segment_name {
                    out.push(#info_type::from_inner(segment));
                }
            }
            ::core::result::Result::Ok(())
        }

        pub fn #singular(&self, index: usize) -> ::varlit::__core::Result<::core::option::Option<#info_type>> {
            let ::core::result::Result::Ok(index) = self.__varlit_layout_segment_index(#segment_name, index) else {
                return ::core::result::Result::Ok(::core::option::Option::None);
            };
            let ::core::option::Option::Some(segment) = self.inner.segment(index)? else {
                return ::core::result::Result::Ok(::core::option::Option::None);
            };
            ::core::result::Result::Ok(::core::option::Option::Some(#info_type::from_inner(segment)))
        }

        /// Reads this segment kind's `index`-th metadata into `out`; see
        /// `LayoutReader::read_metadata_into`.
        pub fn #read_metadata(
            &self,
            index: usize,
            out: &mut ::std::vec::Vec<u8>,
        ) -> ::varlit::__core::Result<()> {
            let index = self.__varlit_layout_segment_index(#segment_name, index)?;
            self.inner.read_metadata_into(index, out)
        }

        /// See `LayoutReader::read_metadata_range_into`.
        pub fn #read_metadata_range(
            &self,
            index: usize,
            offset: u64,
            len: u64,
            out: &mut ::std::vec::Vec<u8>,
        ) -> ::varlit::__core::Result<()> {
            let index = self.__varlit_layout_segment_index(#segment_name, index)?;
            self.inner.read_metadata_range_into(index, offset, len, out)
        }

        /// Reads this segment kind's `index`-th raw bytes into `out`; see
        /// `LayoutReader::read_raw_into`.
        pub fn #read_raw(
            &self,
            index: usize,
            out: &mut ::std::vec::Vec<u8>,
        ) -> ::varlit::__core::Result<()> {
            let index = self.__varlit_layout_segment_index(#segment_name, index)?;
            self.inner.read_raw_into(index, out)
        }

        /// See `LayoutReader::read_raw_range_into`.
        pub fn #read_raw_range(
            &self,
            index: usize,
            offset: u64,
            len: u64,
            out: &mut ::std::vec::Vec<u8>,
        ) -> ::varlit::__core::Result<()> {
            let index = self.__varlit_layout_segment_index(#segment_name, index)?;
            self.inner.read_raw_range_into(index, offset, len, out)
        }
    }
}

pub(super) fn layout_field_struct_tokens(
    vis: &Visibility,
    name: &Ident,
    fields: &[LayoutField],
) -> TokenStream2 {
    let caller_fields: Vec<_> = fields
        .iter()
        .filter(|field| matches!(&field.source, LayoutFieldSourceChoice::Caller))
        .collect();
    if caller_fields.is_empty() {
        return quote! {
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            #vis struct #name;

            impl #name {
                fn __varlit_layout_values(&self) -> ::varlit::__core::Result<::std::vec::Vec<::varlit::__core::LayoutFieldValue>> {
                    ::core::result::Result::Ok(::std::vec::Vec::new())
                }
            }
        };
    }

    let struct_fields = caller_fields.iter().map(|field| {
        let field_name = &field.name;
        let ty = layout_field_rust_type_tokens(&field.ty);
        quote!(pub #field_name: #ty,)
    });
    let field_count = caller_fields.len();
    let value_entries = caller_fields.iter().map(|field| {
        let field_name = &field.name;
        let field_name_string = field.name.to_string();
        let value = layout_field_to_value_tokens(field, quote!(self.#field_name));
        quote! {
            ::varlit::__core::LayoutFieldValue::new(#field_name_string, #value)
        }
    });

    quote! {
        #[derive(Clone, Debug, Default, PartialEq, Eq)]
        #vis struct #name {
            #(#struct_fields)*
        }

        impl #name {
            fn __varlit_layout_values(&self) -> ::varlit::__core::Result<::std::vec::Vec<::varlit::__core::LayoutFieldValue>> {
                let mut values = ::std::vec::Vec::new();
                values.try_reserve_exact(#field_count).map_err(|_| ::varlit::__core::Error::AllocationFailed {
                    resource: "generated layout fields",
                    requested: (#field_count * ::core::mem::size_of::<::varlit::__core::LayoutFieldValue>()) as u64,
                })?;
                #(values.push(#value_entries);)*
                ::core::result::Result::Ok(values)
            }
        }
    }
}

pub(super) fn layout_info_field_getter(field: &LayoutField) -> TokenStream2 {
    let method = &field.name;
    let field_name = field.name.to_string();
    let ty = layout_field_rust_type_tokens(&field.ty);
    let conversion = layout_value_conversion_tokens(&field.ty, quote!(value), &field_name);
    quote! {
        pub fn #method(&self) -> ::varlit::__core::Result<#ty> {
            let value = self
                .inner
                .field(#field_name)
                .ok_or(::varlit::__core::Error::LayoutFieldMissing(#field_name))?;
            #conversion
        }
    }
}

pub(super) fn layout_file_header_info_field_getter(field: &LayoutField) -> TokenStream2 {
    let method = &field.name;
    let field_name = field.name.to_string();
    let ty = layout_field_rust_type_tokens(&field.ty);
    let conversion = layout_value_conversion_tokens(&field.ty, quote!(value), &field_name);
    quote! {
        pub fn #method(&self) -> ::varlit::__core::Result<#ty> {
            let value = self
                .field(#field_name)
                .ok_or(::varlit::__core::Error::LayoutFieldMissing(#field_name))?;
            #conversion
        }
    }
}

pub(super) fn layout_info_footer_field_getter(field: &LayoutField) -> TokenStream2 {
    let method = format_ident!("footer_{}", field.name);
    let field_name = field.name.to_string();
    let ty = layout_field_rust_type_tokens(&field.ty);
    let conversion = layout_value_conversion_tokens(&field.ty, quote!(value), &field_name);
    quote! {
        pub fn #method(&self) -> ::varlit::__core::Result<#ty> {
            let value = self
                .inner
                .footer_field(#field_name)
                .ok_or(::varlit::__core::Error::LayoutFieldMissing(#field_name))?;
            #conversion
        }
    }
}

pub(super) fn layout_field_rust_type_tokens(ty: &LayoutFieldTypeChoice) -> TokenStream2 {
    match ty {
        LayoutFieldTypeChoice::Bytes(_) => quote!(::std::vec::Vec<u8>),
        LayoutFieldTypeChoice::U8 => quote!(u8),
        LayoutFieldTypeChoice::U16 => quote!(u16),
        LayoutFieldTypeChoice::U32 => quote!(u32),
        LayoutFieldTypeChoice::U64 => quote!(u64),
        LayoutFieldTypeChoice::I64 => quote!(i64),
    }
}

pub(super) fn layout_field_to_value_tokens(
    field: &LayoutField,
    access: TokenStream2,
) -> TokenStream2 {
    match field.ty {
        LayoutFieldTypeChoice::Bytes(_) => {
            quote!(::varlit::__core::LayoutValue::Bytes(::varlit::__core::TryClone::try_clone(&#access)?))
        }
        LayoutFieldTypeChoice::U8 => quote!(::varlit::__core::LayoutValue::U8(#access)),
        LayoutFieldTypeChoice::U16 => quote!(::varlit::__core::LayoutValue::U16(#access)),
        LayoutFieldTypeChoice::U32 => quote!(::varlit::__core::LayoutValue::U32(#access)),
        LayoutFieldTypeChoice::U64 => quote!(::varlit::__core::LayoutValue::U64(#access)),
        LayoutFieldTypeChoice::I64 => quote!(::varlit::__core::LayoutValue::I64(#access)),
    }
}

pub(super) fn layout_value_conversion_tokens(
    ty: &LayoutFieldTypeChoice,
    value: TokenStream2,
    field_name: &str,
) -> TokenStream2 {
    match ty {
        LayoutFieldTypeChoice::Bytes(_) => quote!(#value.to_bytes(#field_name)),
        LayoutFieldTypeChoice::U8 => quote!(#value.to_u8(#field_name)),
        LayoutFieldTypeChoice::U16 => quote!(#value.to_u16(#field_name)),
        LayoutFieldTypeChoice::U32 => quote!(#value.to_u32(#field_name)),
        LayoutFieldTypeChoice::U64 => quote!(#value.to_u64(#field_name)),
        LayoutFieldTypeChoice::I64 => quote!(#value.to_i64(#field_name)),
    }
}
