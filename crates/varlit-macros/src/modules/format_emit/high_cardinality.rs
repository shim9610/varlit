// Tokens for the stream and keyed API of high-cardinality blocks.

// Included by `format_emit.rs`, whose module it shares.

pub(super) fn high_cardinality_api_tokens(
    vis: &Visibility,
    format_name: &Ident,
    blocks: &[InlineBlock],
    keyed_offset_chain: bool,
) -> (TokenStream2, TokenStream2) {
    let stream_reader_name = format_ident!("{}StreamReader", format_name);
    let stream_writer_name = format_ident!("{}StreamWriter", format_name);
    let spec_check = from_inner_spec_check(format_name);
    let append_blocks: Vec<_> = blocks
        .iter()
        .filter(|block| !matches!(&block.kind, InlineBlockKind::Matrix(_)))
        .collect();

    let stream_reader_methods = append_blocks.iter().map(|block| {
        let ty = &block.name;
        let cursor = format_ident!("{}_cursor", plural_method_ident(ty));
        quote! {
            pub fn #cursor(
                &self,
            ) -> ::varlit::__core::Result<::varlit::__core::StreamingBlocks<#ty>> {
                self.inner.blocks::<#ty>()
            }
        }
    });
    let stream_writer_methods = append_blocks.iter().flat_map(|block| {
        if keyed_offset_chain && !block.key_fields.is_empty() {
            return Vec::new();
        }
        let ty = &block.name;
        let push = format_ident!("push_{}", singular_method_name(ty));
        let push_many = format_ident!("push_{}", plural_method_name(ty));
        let mut methods = vec![
            quote! {
                pub fn #push(
                    &mut self,
                    value: &#ty,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo> {
                    self.inner.push_info(value)
                }
            },
            quote! {
                pub fn #push_many<I>(
                    &mut self,
                    values: I,
                    options: ::varlit::__core::BatchOptions,
                ) -> ::core::result::Result<
                    ::varlit::__core::BatchAppendInfo,
                    ::varlit::__core::BatchAppendError,
                >
                where
                    I: ::core::iter::IntoIterator,
                    I::Item: ::core::borrow::Borrow<#ty>,
                {
                    self.inner.push_iter::<#ty, _>(values, options)
                }
            },
        ];
        if !block.key_fields.is_empty() {
            let delete = format_ident!("delete_{}", singular_method_name(ty));
            methods.push(quote! {
                pub fn #delete(
                    &mut self,
                    key: &<#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo> {
                    self.inner.delete_with_prev_key_info::<#ty>(
                        key,
                        ::core::option::Option::None,
                    )
                }
            });
        }
        methods
    });

    let stream_constructors = quote! {
        #[deprecated(since = "0.14.0", note = "read with the native handles (`VarlitReader::follow`, `snapshot_status`, `verify_all_with_progress`); convert stream files with `VarlitFile::convert_from_stream`")]
        #[allow(deprecated)]
        pub fn open_stream_reader<P: AsRef<::std::path::Path>>(
            path: P,
            options: ::varlit::__core::StreamOptions,
        ) -> ::varlit::__core::Result<#stream_reader_name> {
            #stream_reader_name::from_inner(
                ::varlit::__core::VarlitStreamReader::open(Self::spec(), path, options)?,
            )
        }

        #[deprecated(since = "0.14.0", note = "write with the native handles (`VarlitFile`, `VarlitWriter`) and a `transaction_marker` format; convert existing stream files with `VarlitFile::convert_from_stream`")]
        #[allow(deprecated)]
        pub fn create_stream_writer<P: AsRef<::std::path::Path>>(
            path: P,
            options: ::varlit::__core::StreamOptions,
        ) -> ::varlit::__core::Result<#stream_writer_name> {
            #stream_writer_name::from_inner(
                ::varlit::__core::VarlitStreamWriter::create(Self::spec(), path, options)?,
            )
        }

        #[deprecated(since = "0.14.0", note = "write with the native handles (`VarlitFile`, `VarlitWriter`) and a `transaction_marker` format; convert existing stream files with `VarlitFile::convert_from_stream`")]
        #[allow(deprecated)]
        pub fn open_stream_writer<P: AsRef<::std::path::Path>>(
            path: P,
            options: ::varlit::__core::StreamOptions,
        ) -> ::varlit::__core::Result<#stream_writer_name> {
            #stream_writer_name::from_inner(
                ::varlit::__core::VarlitStreamWriter::open(Self::spec(), path, options)?,
            )
        }
    };
    let stream_api = quote! {
        #vis struct #stream_reader_name {
            inner: ::varlit::__core::VarlitStreamReader,
        }

        impl #stream_reader_name {
            /// Wraps an open `VarlitStreamReader`. Refuses a handle opened with
            /// another format's spec: another magic (`Error::InvalidMagic`)
            /// or another computed schema hash
            /// (`Error::SchemaHashMismatch`). Limits may differ.
            pub fn from_inner(
                inner: ::varlit::__core::VarlitStreamReader,
            ) -> ::varlit::__core::Result<Self> {
                #spec_check
                ::core::result::Result::Ok(Self { inner })
            }

            pub fn into_inner(self) -> ::varlit::__core::VarlitStreamReader {
                self.inner
            }

            pub fn follow(&mut self) -> ::varlit::__core::Result<u64> {
                self.inner.follow()
            }

            pub fn committed_len(&self) -> u64 { self.inner.committed_len() }

            pub fn snapshot_status(&self) -> ::varlit::__core::Result<::varlit::__core::SnapshotStatus> {
                self.inner.snapshot_status()
            }


            pub fn follow_events(&mut self, events: &mut ::varlit::__core::StreamEvents) -> ::varlit::__core::Result<u64> {
                self.inner.follow_events(events)
            }

            pub fn follow_blocks<T: ::varlit::__core::VarlitBlock>(&mut self, blocks: &mut ::varlit::__core::StreamingBlocks<T>) -> ::varlit::__core::Result<u64> {
                self.inner.follow_blocks(blocks)
            }


            pub fn events(&self) -> ::varlit::__core::Result<::varlit::__core::StreamEvents> {
                self.inner.events()
            }

            pub fn verify_all(&self) -> ::varlit::__core::Result<u64> {
                self.inner.verify_all()
            }

            pub fn verify_all_with_progress<F>(
                &self,
                scan: ::varlit::__core::ScanOptions<'_>,
                observer: F,
            ) -> ::varlit::__core::Result<u64>
            where
                F: ::core::ops::FnMut(::varlit::__core::ScanProgress),
            {
                self.inner.verify_all_with_progress(scan, observer)
            }


            pub fn resident_state(&self) -> ::varlit::__core::StreamResidentState {
                self.inner.resident_state()
            }

            #(#stream_reader_methods)*
        }

        #vis struct #stream_writer_name {
            inner: ::varlit::__core::VarlitStreamWriter,
        }

        impl #stream_writer_name {
            /// Wraps an open `VarlitStreamWriter`. Refuses a handle opened with
            /// another format's spec: another magic (`Error::InvalidMagic`)
            /// or another computed schema hash
            /// (`Error::SchemaHashMismatch`). Limits may differ.
            pub fn from_inner(
                inner: ::varlit::__core::VarlitStreamWriter,
            ) -> ::varlit::__core::Result<Self> {
                #spec_check
                ::core::result::Result::Ok(Self { inner })
            }

            pub fn into_inner(self) -> ::varlit::__core::VarlitStreamWriter {
                self.inner
            }

            pub fn flush(&mut self) -> ::varlit::__core::Result<()> {
                self.inner.flush()
            }

            pub fn sync(&mut self) -> ::varlit::__core::Result<()> {
                self.inner.sync()
            }

            pub fn immediate(&mut self) -> ::varlit::__core::Result<()> {
                self.inner.immediate()
            }

            pub fn set_immediate_policy(&mut self, policy: ::varlit::__core::ImmediatePolicy) -> ::varlit::__core::Result<()> {
                self.inner.set_immediate_policy(policy)
            }


            pub fn resident_state(&self) -> ::varlit::__core::StreamResidentState {
                self.inner.resident_state()
            }

            #(#stream_writer_methods)*
        }
    };

    (stream_constructors, quote!(#stream_api))
}

/// Rustdoc for a generated typed writer.
///
/// The resident writer is the convenient default, and for a format whose
/// distinct key count is large it is the wrong tool. The published pages are
/// where a caller decides that, so the cost model and the alternative are
/// stated on the type itself rather than only in `docs/known-limitations.md`
/// (§2.2) and `docs/api-reference.md`.
pub(super) fn generated_writer_doc(format_name: &Ident, keyed_blocks: &[&InlineBlock]) -> String {
    if keyed_blocks.is_empty() {
        return format!(
            "Typed resident writer for the `{format_name}` format.\n\
             \n\
             This format declares no keyed block, so construction primes no \
             keyed-tail cache. The writer holds the record index in memory, \
             one entry per record: for a file whose record count is chosen by \
             an untrusted producer, bound it with `ReadLimits`, or append \
             through the stream handles (`create_stream_writer`), which keep \
             no record index."
        );
    }
    let names: Vec<String> = keyed_blocks
        .iter()
        .map(|block| format!("`{}`", block.name))
        .collect();
    let count = keyed_blocks.len();
    format!(
        "Typed resident writer for the `{format_name}` format.\n\
         \n\
         # Construction cost and cache size\n\
         \n\
         Constructing this writer primes one resident keyed-tail map per keyed \
         block type. This format declares {count} ({names}), and each priming \
         pass walks the resident record index, so construction costs \
         `Theta(M*N)` for `M` keyed block types and `N` resident index \
         entries.\n\
         \n\
         The retained cache is bounded per block id, not per file: \
         `ReadLimits::max_keyed_tail_bytes` is checked against each block's own \
         map, so the aggregate a single writer can retain is about `M` times \
         that ceiling. Both facts are the documented behaviour of the resident \
         path, not a limit violation.\n\
         \n\
         # Key state grows with distinct keys\n\
         \n\
         The keyed-tail maps hold one entry per distinct key, and every \
         update or delete appends a record, so memory follows the number of \
         keys and the file follows the number of updates. This writer is not \
         the path for a large, unbounded or untrusted number of keys or \
         updates; docs/design/bounded-keyed-storage.md describes the keyed \
         storage that replaces it.",
        names = names.join(", "),
    )
}

/// Rustdoc for the generated writer's `from_inner` .
pub(super) fn generated_writer_construction_doc(keyed_blocks: &[&InlineBlock]) -> String {
    if keyed_blocks.is_empty() {
        return "Wraps an open `VarlitWriter`. Refuses a handle opened with \
                another format's spec: another magic (`Error::InvalidMagic`) \
                or another computed schema hash (`Error::SchemaHashMismatch`). \
                Read limits may differ. This format declares no keyed block, \
                so nothing is primed and this cannot fail on cache budget."
            .to_string();
    }
    format!(
        "Wraps an open `VarlitWriter`, priming the resident keyed-tail map of \
         each of this format's {count} keyed block types. Refuses first a \
         handle opened with another format's spec: another magic \
         (`Error::InvalidMagic`) or another computed schema hash \
         (`Error::SchemaHashMismatch`). Read limits may differ.\n\
         \n\
         The priming is fallible and happens **before** any mutation: it \
         reads every record of those blocks, so a record that cannot be read \
         or exceeds the materialization limit is refused here, not at a later \
         append. Tails beyond `ReadLimits::max_keyed_tail_bytes` spill to a \
         private temporary index rather than refusing the open. Each pass \
         walks the resident record index, so this is the `Theta(M*N)` step \
         described on the type; docs/design/bounded-keyed-storage.md \
         describes the keyed storage that replaces it.",
        count = keyed_blocks.len(),
    )
}
