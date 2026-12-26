// Tokens for keyed storage methods.

// Included by `format_emit.rs`, whose module it shares.

/// The methods a keyed block of a keyed-storage format gets: `put_`,
/// `put_..._many`, `put_..._batch`, `replace_..._range`, `remove_`, `get_`,
/// `range_` and
/// `read_..._value_parts` on the writer, `get_`, `range_` and
/// `read_..._value_parts` on the reader.
pub(super) fn keyed_storage_methods(block: &InlineBlock, writer: bool) -> Vec<TokenStream2> {
    let ty = &block.name;
    let name = singular_method_name(ty);
    let put = format_ident!("put_{}", name);
    let remove = format_ident!("remove_{}", name);
    let put_many = format_ident!("put_{}_many", name);
    let put_batch = format_ident!("put_{}_batch", name);
    let remove_many = format_ident!("remove_{}_many", name);
    let replace_range = format_ident!("replace_{}_range", name);
    let get = format_ident!("get_{}", name);
    let get_method = quote! {
        /// Decodes the record of `key` into `out`; `false` (and `out`
        /// untouched) when there is none. Reads through a buffer the handle
        /// reserved at open. A reader the writer's ring has moved past gets
        /// `Error::SnapshotExpired` and must `follow`; see
        /// `VarlitFile::get_keyed`.
        pub fn #get(
            &self,
            key: &<#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
            out: &mut #ty,
        ) -> ::varlit::__core::Result<bool> {
            self.inner.get_keyed::<#ty>(key, out)
        }
    };
    let range = format_ident!("range_{}", name);
    let range_method = quote! {
        /// Visits the records whose keys lie in `range`, in key order,
        /// decoding each into `out` before `visit` sees it; `visit` returns
        /// `false` to stop. Returns the records visited. A reader the
        /// writer's ring moves past during the read gets
        /// `Error::SnapshotExpired` and must `follow`; `visit` must not read
        /// this handle's keyed storage (`Error::KeyedStorageBusy`). See
        /// `VarlitFile::range_keyed` for the key order.
        pub fn #range<R>(
            &self,
            range: R,
            out: &mut #ty,
            visit: &mut dyn FnMut(&#ty) -> ::varlit::__core::Result<bool>,
        ) -> ::varlit::__core::Result<u64>
        where
            R: ::core::ops::RangeBounds<<#ty as ::varlit::__core::VarlitKeyedBlock>::Key>,
        {
            self.inner.range_keyed::<#ty, R>(range, out, visit)
        }
    };
    let value_parts = format_ident!("read_{}_value_parts", name);
    let value_parts_method = quote! {
        /// Reads the encoded value of `key`'s record (its fields but the
        /// key fields) from byte `offset` on, in parts through `buf`, each
        /// passed to `visit`; `visit` returns `false` to stop. Returns the
        /// value's length, `None` when there is no record. One call reads
        /// one value, of any length, and allocates nothing. A reader the
        /// writer's ring moves past during the call gets
        /// `Error::SnapshotExpired`; a damaged page is an error, never a
        /// part; `visit` must not read this handle's keyed storage
        /// (`Error::KeyedStorageBusy`). See
        /// `VarlitFile::read_keyed_value_parts`.
        pub fn #value_parts(
            &self,
            key: &<#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
            offset: u64,
            buf: &mut [u8],
            visit: &mut dyn FnMut(
                ::varlit::__core::KeyedValuePart<'_>,
            ) -> ::varlit::__core::Result<bool>,
        ) -> ::varlit::__core::Result<::core::option::Option<u64>> {
            self.inner
                .read_keyed_value_parts::<#ty>(key, offset, buf, visit)
        }
    };
    if !writer {
        return vec![get_method, range_method, value_parts_method];
    }
    vec![
        quote! {
            /// Stores `value` as the one record of its key, in place,
            /// replacing the one there is. Visible to this handle at once
            /// and to readers after `sync`, or after the round it ends is
            /// published. A value longer than the record payload limit is
            /// refused with `Error::LimitExceeded` before anything is
            /// written. See `VarlitFile::put_keyed`.
            pub fn #put(&mut self, value: &#ty) -> ::varlit::__core::Result<()> {
                self.inner.put_keyed(value)
            }
        },
        quote! {
            /// Stores every value of `values` as the one record of its key,
            /// checking all of them before storing any; a key given twice
            /// keeps its later value. Values are stored in key order a
            /// chunk at a time (`KeyedStorage::batch_order`), so a batch
            /// in no order reads and writes fewer pages than a put per
            /// value; it allocates nothing. An I/O error part way may
            /// leave some values stored and others not.
            pub fn #put_many(&mut self, values: &[#ty]) -> ::varlit::__core::Result<()> {
                self.inner.put_keyed_many(values)
            }
        },
        quote! {
            /// Stores and removes what `batch` holds, sorted by key once
            /// in the batch's own buffers; the last operation on a key is
            /// the one that counts. Each leaf the batch touches is read and
            /// written once; it allocates nothing. An I/O error part way
            /// may leave some operations applied and others not.
            pub fn #put_batch(
                &mut self,
                batch: &mut ::varlit::__core::KeyedBatch<#ty>,
            ) -> ::varlit::__core::Result<()> {
                self.inner.put_keyed_batch(batch)
            }
        },
        quote! {
            /// Makes the records whose keys lie in `range` exactly the puts
            /// of `batch`: the others in the range are removed, records
            /// outside it are untouched, and an operation outside it is
            /// refused before anything changes. Published whole by the next
            /// publication; a crash leaves the old records or the new ones.
            /// See `VarlitFile::replace_keyed_range`.
            pub fn #replace_range<R>(
                &mut self,
                range: R,
                batch: &mut ::varlit::__core::KeyedBatch<#ty>,
            ) -> ::varlit::__core::Result<::varlit::__core::ReplaceReport>
            where
                R: ::core::ops::RangeBounds<<#ty as ::varlit::__core::VarlitKeyedBlock>::Key>,
            {
                self.inner.replace_keyed_range::<#ty, R>(range, batch)
            }
        },
        quote! {
            /// Removes the record of every key of `keys`, in key order a
            /// chunk at a time; returns how many there were.
            pub fn #remove_many(
                &mut self,
                keys: &[<#ty as ::varlit::__core::VarlitKeyedBlock>::Key],
            ) -> ::varlit::__core::Result<u64> {
                self.inner.remove_keyed_many::<#ty>(keys)
            }
        },
        quote! {
            /// Removes the record of `key`; `false` when there is none.
            pub fn #remove(
                &mut self,
                key: &<#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
            ) -> ::varlit::__core::Result<bool> {
                self.inner.remove_keyed::<#ty>(key)
            }
        },
        get_method,
        range_method,
        value_parts_method,
    ]
}

pub(super) fn writer_methods(block: &InlineBlock) -> Vec<TokenStream2> {
    let ty = &block.name;
    let push = format_ident!("push_{}", singular_method_name(ty));
    let replace = format_ident!("replace_{}", singular_method_name(ty));
    let replace_method = quote! {
        pub fn #replace(
            &mut self,
            index: usize,
            value: &#ty,
        ) -> ::varlit::__core::Result<::varlit::__core::ReplacementInfo> {
            // a successful replacement republishes the file generation
            // and moves record offsets, and the file invalidates its own
            // keyed-tail cache when it rebinds. There is nothing left to
            // translate here, so no fallible step follows the publication.
            self.inner.replace_block::<#ty>(index, value)
        }
    };
    if block.key_fields.is_empty() {
        vec![
            quote! {
                pub fn #push(
                    &mut self,
                    value: &#ty,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo> {
                    self.inner.push_info(value)
                }
            },
            replace_method,
        ]
    } else {
        let delete = format_ident!("delete_{}", singular_method_name(ty));
        vec![
            quote! {
                pub fn #push(
                    &mut self,
                    value: &#ty,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo> {
                    // the maintained keyed append. The predecessor comes
                    // from - and the new tail goes into - the byte-keyed
                    // resident cache, whose slot is charged and reserved
                    // before the append and filled afterwards by an insert
                    // that runs no user code and cannot allocate.
                    self.inner.push_keyed_info(value)
                }
            },
            quote! {
                pub fn #delete(
                    &mut self,
                    key: &<#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo> {
                    // see the push path. The key is encoded once, before
                    // the tombstone, and those same canonical bytes are both
                    // the record payload and the cache key, so nothing owned
                    // by the caller's key type is cloned, hashed or compared
                    // after publication.
                    self.inner.delete_info::<#ty>(key)
                }
            },
            replace_method,
        ]
    }
}

/// The batch pushes of a log block on the native writer: through the lent
/// buffer, in the shape of the stream writer's `push_<blocks>`, and through
/// a buffer the caller passes.
pub(super) fn writer_batch_methods(block: &InlineBlock) -> Vec<TokenStream2> {
    let ty = &block.name;
    let push_many = format_ident!("push_{}", plural_method_name(ty));
    let push_many_in = format_ident!("push_{}_in", plural_method_name(ty));
    vec![
        quote! {
            /// Appends every value, staging the records in the buffer lent
            /// with `lend_batch_buffer` and writing each full chunk with one
            /// write. The file ends up as after the same values pushed one
            /// by one. `BatchBufferNotLent` when no buffer is lent.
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
        quote! {
            /// Appends every value, staging the records in `buffer` and
            /// writing each full buffer with one write. The file ends up as
            /// after the same values pushed one by one. A record longer than
            /// the buffer is written on its own; no buffer size refuses
            /// anything.
            pub fn #push_many_in<I>(
                &mut self,
                values: I,
                buffer: &mut [u8],
            ) -> ::core::result::Result<
                ::varlit::__core::BatchAppendInfo,
                ::varlit::__core::BatchAppendError,
            >
            where
                I: ::core::iter::IntoIterator,
                I::Item: ::core::borrow::Borrow<#ty>,
            {
                self.inner.push_batch::<#ty, _>(values, buffer)
            }
        },
    ]
}

pub(super) fn writer_trait_methods(block: &InlineBlock) -> Vec<TokenStream2> {
    let ty = &block.name;
    let push = format_ident!("push_{}", singular_method_name(ty));
    let replace = format_ident!("replace_{}", singular_method_name(ty));
    let replace_method = quote! {
        fn #replace(
            &mut self,
            index: usize,
            value: &#ty,
        ) -> ::varlit::__core::Result<::varlit::__core::ReplacementInfo>;
    };
    if block.key_fields.is_empty() {
        vec![
            quote! {
                fn #push(
                    &mut self,
                    value: &#ty,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo>;
            },
            replace_method,
        ]
    } else {
        let delete = format_ident!("delete_{}", singular_method_name(ty));
        vec![
            quote! {
                fn #push(
                    &mut self,
                    value: &#ty,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo>;
            },
            quote! {
                fn #delete(
                    &mut self,
                    key: &<#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo>;
            },
            replace_method,
        ]
    }
}

pub(super) fn writer_trait_impl_methods(block: &InlineBlock) -> Vec<TokenStream2> {
    let ty = &block.name;
    let push = format_ident!("push_{}", singular_method_name(ty));
    let replace = format_ident!("replace_{}", singular_method_name(ty));
    let replace_method = quote! {
        fn #replace(
            &mut self,
            index: usize,
            value: &#ty,
        ) -> ::varlit::__core::Result<::varlit::__core::ReplacementInfo> {
            self.#replace(index, value)
        }
    };
    if block.key_fields.is_empty() {
        vec![
            quote! {
                fn #push(
                    &mut self,
                    value: &#ty,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo> {
                    self.inner.push_info(value)
                }
            },
            replace_method,
        ]
    } else {
        let delete = format_ident!("delete_{}", singular_method_name(ty));
        vec![
            quote! {
                fn #push(
                    &mut self,
                    value: &#ty,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo> {
                    // the trait route carries its own copy of the body,
                    // so it routes through the same single implementation as
                    // the inherent method.
                    self.inner.push_keyed_info(value)
                }
            },
            quote! {
                fn #delete(
                    &mut self,
                    key: &<#ty as ::varlit::__core::VarlitKeyedBlock>::Key,
                ) -> ::varlit::__core::Result<::varlit::__core::AppendInfo> {
                    // see the inherent `delete_<block>` method.
                    self.inner.delete_info::<#ty>(key)
                }
            },
            replace_method,
        ]
    }
}

pub(super) fn plural_method_ident(name: &Ident) -> Ident {
    format_ident!("{}", plural_method_name(name))
}

pub(super) fn plural_method_name(name: &Ident) -> String {
    let singular = singular_method_name(name);
    if let Some(prefix) = singular.strip_suffix('y') {
        format!("{prefix}ies")
    } else if singular.ends_with('s') {
        format!("{singular}es")
    } else {
        format!("{singular}s")
    }
}

pub(super) fn singular_method_name(name: &Ident) -> String {
    let raw = name.to_string();
    let mut out = String::new();
    for (index, ch) in raw.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn compression_tokens(choice: CompressionChoice) -> TokenStream2 {
    match choice {
        CompressionChoice::None => quote!(::varlit::__core::CompressionPolicy::None),
        CompressionChoice::VariableBlocks(compression) => {
            let algorithm = match compression.algorithm {
                CompressionAlgorithmChoice::Zstd => {
                    quote!(::varlit::__core::CompressionAlgorithm::Zstd)
                }
            };
            let level = match compression.level {
                CompressionLevelChoice::Fast => quote!(::varlit::__core::CompressionLevel::Fast),
                CompressionLevelChoice::Default => {
                    quote!(::varlit::__core::CompressionLevel::Default)
                }
                CompressionLevelChoice::Best => quote!(::varlit::__core::CompressionLevel::Best),
                CompressionLevelChoice::Exact(level) => {
                    quote!(::varlit::__core::CompressionLevel::Exact(#level))
                }
            };
            let header = match compression.header {
                CompressionHeaderChoice::RecordExplicit => {
                    quote!(::varlit::__core::CompressionHeaderMode::RecordExplicit)
                }
                CompressionHeaderChoice::FileExplicit => {
                    quote!(::varlit::__core::CompressionHeaderMode::FileExplicit)
                }
                CompressionHeaderChoice::FormatContract => {
                    quote!(::varlit::__core::CompressionHeaderMode::FormatContract)
                }
            };
            let min_len = compression.min_len;
            let only_if_smaller = compression.only_if_smaller;
            let max_len = compression.max_len;
            quote! {
                ::varlit::__core::CompressionPolicy::VariableBlocks(
                    ::varlit::__core::VariableCompression::new(#algorithm, #level, #header, #min_len, #only_if_smaller, #max_len)
                )
            }
        }
    }
}

pub(super) fn read_limits_tokens(choice: LimitsChoice) -> TokenStream2 {
    match choice {
        LimitsChoice::TrustedUnbounded => {
            quote!(::varlit::__core::ReadLimits::trusted_unbounded())
        }
        LimitsChoice::Finite(entries) => {
            let setters = entries.into_iter().map(|entry| {
                let method = match entry.key.to_string().as_str() {
                    "file_len" => format_ident!("with_max_file_len"),
                    "records" => format_ident!("with_max_records"),
                    "index_bytes" => format_ident!("with_max_index_bytes"),
                    "scan_bytes" => format_ident!("with_max_scan_bytes"),
                    "record_payload" => format_ident!("with_max_record_payload_len"),
                    "logical_payload" => format_ident!("with_max_logical_payload_len"),
                    "materialized_bytes" => format_ident!("with_max_materialized_bytes"),
                    "segments" => format_ident!("with_max_segments"),
                    "matrix_dimension" => format_ident!("with_max_matrix_dimension"),
                    "matrix_cells" => format_ident!("with_max_matrix_cells"),
                    "matrix_bitmap" => format_ident!("with_max_matrix_bitmap_bytes"),
                    "matrix_crc" => format_ident!("with_max_matrix_crc_bytes"),
                    "matrix_metadata" => format_ident!("with_max_matrix_metadata_bytes"),
                    "matrix_slot_region" => format_ident!("with_max_matrix_slot_region_len"),
                    "mmap" => format_ident!("with_max_mmap_len"),
                    "keyed_tail" => format_ident!("with_max_keyed_tail_bytes"),
                    "header_extension" => {
                        format_ident!("with_max_file_header_extension_len")
                    }
                    _ => unreachable!("read limit keys are validated while parsing"),
                };
                let value = entry.value;
                quote!(.#method(#value))
            });
            quote! {
                ::varlit::__core::ReadLimits::missing()
                #(#setters)*
            }
        }
    }
}

pub(super) fn pairwise<T>(items: &[T]) -> Vec<(&T, &T)> {
    let mut pairs = Vec::new();
    for left in 0..items.len() {
        for right in (left + 1)..items.len() {
            pairs.push((&items[left], &items[right]));
        }
    }
    pairs
}
