// Parsing the top level of a varlit_format! invocation.

// Included by `format_parse.rs`, whose module it shares.

impl Parse for FormatInput {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let vis: Visibility = input.parse()?;
        let typed_api = if input.peek(Token![struct]) {
            input.parse::<Token![struct]>()?;
            false
        } else {
            let keyword: Ident = input.parse()?;
            if keyword != "format" {
                return Err(syn::Error::new_spanned(
                    keyword,
                    "expected struct or format",
                ));
            }
            true
        };
        let name: Ident = input.parse()?;
        let content;
        braced!(content in input);

        let mut magic = None;
        let mut version = None;
        let mut endian = EndianChoice::Little;
        let mut schema_hash = SchemaHashChoice::Literal(0);
        let mut extension = None;
        let mut index = IndexChoice::scan_on_open();
        let mut commit = CommitChoice::None;
        let mut integrity = IntegrityChoice::None;
        let mut liveness = LivenessChoice::None;
        let mut header_slots: Option<HeaderSlotsChoice> = None;
        let mut keyed_storage: Option<KeyedStorageChoice> = None;
        let mut ring_bytes: Option<LitInt> = None;
        let mut transaction_limit: Option<TransactionLimitDecl> = None;
        let mut ring_growth: Option<LitInt> = None;
        let mut checkpoint_bytes: Option<LitInt> = None;
        let mut log_region: Option<Ident> = None;
        let mut log_linear: Option<Ident> = None;
        let mut hash_chain: Option<(HashChainDecl, Ident)> = None;
        let mut device_flush_os: Option<bool> = None;
        let mut recovery = RecoveryChoice::Strict;
        let mut manifest = ManifestChoice::None;
        let mut compression = CompressionChoice::None;
        let mut limits = None;
        let mut dims: Option<Vec<MatrixDim>> = None;
        let mut matrix_commit = None;
        let mut matrix_aux: Option<Vec<MatrixAux>> = None;
        let mut registry_blocks: Option<Vec<Type>> = None;
        let mut inline_blocks: Option<Vec<InlineBlock>> = None;
        let mut layout_preset = None;
        let mut layout_file_header = None;
        let mut layout_segments: Option<Vec<LayoutSegment>> = None;
        let mut seen_keys = Vec::new();
        let mut crate_path: Option<syn::Path> = None;

        while !content.is_empty() {
            // `crate` is a keyword, which the `Ident` key below refuses.
            if content.peek(Token![crate]) {
                let key: Token![crate] = content.parse()?;
                if crate_path.is_some() {
                    return Err(syn::Error::new_spanned(
                        key,
                        "duplicate varlit_format key \"crate\"",
                    ));
                }
                content.parse::<Token![:]>()?;
                crate_path = Some(parse_facade_path(&content)?);
                content.parse::<Token![;]>()?;
                continue;
            }
            let key: Ident = content.parse()?;
            if key == "limits" && content.peek(syn::token::Brace) {
                note_format_key(&mut seen_keys, &key)?;
                let inner;
                braced!(inner in content);
                limits = Some(LimitsChoice::Finite(parse_read_limits(&inner)?));
                if content.peek(Token![;]) {
                    content.parse::<Token![;]>()?;
                }
                continue;
            }
            if key == "dims" && content.peek(syn::token::Brace) {
                note_format_key(&mut seen_keys, &key)?;
                let inner;
                braced!(inner in content);
                dims = Some(parse_matrix_dims(&inner)?);
                if content.peek(Token![;]) {
                    content.parse::<Token![;]>()?;
                }
                continue;
            }
            if key == "aux" && content.peek(syn::token::Brace) {
                note_format_key(&mut seen_keys, &key)?;
                let inner;
                braced!(inner in content);
                matrix_aux = Some(parse_matrix_aux(&inner)?);
                if content.peek(Token![;]) {
                    content.parse::<Token![;]>()?;
                }
                continue;
            }
            if key == "blocks" && content.peek(syn::token::Brace) {
                note_format_key(&mut seen_keys, &key)?;
                let inner;
                braced!(inner in content);
                inline_blocks = Some(parse_inline_blocks(&inner)?);
                if content.peek(Token![;]) {
                    content.parse::<Token![;]>()?;
                }
                continue;
            }
            if key == "header_slots" && content.peek(syn::token::Brace) {
                note_format_key(&mut seen_keys, &key)?;
                let inner;
                braced!(inner in content);
                header_slots = Some(parse_header_slots(&inner)?);
                if content.peek(Token![;]) {
                    content.parse::<Token![;]>()?;
                }
                continue;
            }
            if key == "layout" && content.peek(syn::token::Brace) {
                note_format_key(&mut seen_keys, &key)?;
                let inner;
                braced!(inner in content);
                let layout = parse_layout(&inner)?;
                layout_file_header = layout.file_header;
                layout_segments = Some(layout.segments);
                if content.peek(Token![;]) {
                    content.parse::<Token![;]>()?;
                }
                continue;
            }
            content.parse::<Token![:]>()?;
            // `commit` names two settings: the record commit policy and a
            // matrix's `cell_bitmap`. Each may be given once, so a format with
            // both writes `commit:` twice; the duplicate check is per setting.
            if key != "commit" {
                note_format_key(&mut seen_keys, &key)?;
            }
            if key == "magic" {
                magic = Some(content.parse()?);
            } else if key == "version" {
                let value: LitInt = content.parse()?;
                version = Some(value.base10_parse::<u16>()?);
            } else if key == "endian" {
                let value: Ident = content.parse()?;
                endian = match value.to_string().as_str() {
                    "little" => EndianChoice::Little,
                    "big" => EndianChoice::Big,
                    _ => return Err(syn::Error::new_spanned(value, "expected little or big")),
                };
            } else if key == "schema_hash" {
                if content.peek(LitInt) {
                    let value: LitInt = content.parse()?;
                    schema_hash = SchemaHashChoice::Literal(value.base10_parse::<u64>()?);
                } else {
                    let value: Ident = content.parse()?;
                    if value == "computed" {
                        schema_hash = SchemaHashChoice::Computed;
                    } else {
                        return Err(syn::Error::new_spanned(
                            value,
                            "expected computed or a u64 schema hash",
                        ));
                    }
                }
            } else if key == "keyed_storage" {
                keyed_storage = Some(parse_keyed_storage(&content)?);
            } else if key == "max_transaction_bytes" {
                transaction_limit = Some(if content.peek(Ident) {
                    let value: Ident = content.parse()?;
                    if value != "inf" {
                        return Err(syn::Error::new_spanned(
                            value,
                            "expected a byte count or inf",
                        ));
                    }
                    TransactionLimitDecl::Unbounded(value)
                } else {
                    let value: LitInt = content.parse()?;
                    value.base10_parse::<u64>()?;
                    TransactionLimitDecl::Bytes(value)
                });
            } else if key == "ring_bytes" {
                let value: LitInt = content.parse()?;
                value.base10_parse::<u64>()?;
                ring_bytes = Some(value);
            } else if key == "ring_growth" {
                let value: LitInt = content.parse()?;
                let percent = value.base10_parse::<u64>()?;
                if percent > 100 {
                    return Err(syn::Error::new_spanned(
                        value,
                        "ring_growth is a percent of the file, 0 to 100",
                    ));
                }
                ring_growth = Some(value);
            } else if key == "checkpoint_bytes" {
                let value: LitInt = content.parse()?;
                if value.base10_parse::<u64>()? == 0 {
                    return Err(syn::Error::new_spanned(
                        value,
                        "checkpoint_bytes must be at least 1",
                    ));
                }
                checkpoint_bytes = Some(value);
            } else if key == "log_storage" {
                let value: Ident = content.parse()?;
                if value == "region" {
                    log_region = Some(value);
                } else if value == "linear" {
                    log_linear = Some(value);
                } else {
                    return Err(syn::Error::new_spanned(
                        value,
                        "expected linear (the append log) or region (a shared log region)",
                    ));
                }
            } else if key == "hash_chain" {
                hash_chain = Some((parse_hash_chain_decl(&content)?, key.clone()));
            } else if key == "extension" {
                extension = Some(content.parse()?);
            } else if key == "index" {
                index = parse_index_choice(&content)?;
            } else if key == "commit" {
                match parse_commit_choice(&content)? {
                    ParsedCommitChoice::Append(choice) => {
                        note_format_key(&mut seen_keys, &key)?;
                        commit = choice;
                    }
                    ParsedCommitChoice::Matrix(choice) => {
                        note_format_key(
                            &mut seen_keys,
                            &Ident::new("commit_cell_bitmap", key.span()),
                        )
                        .map_err(|_| {
                            syn::Error::new_spanned(
                                &key,
                                "duplicate varlit_format key \"commit\" (cell_bitmap)",
                            )
                        })?;
                        matrix_commit = Some(choice);
                    }
                }
            } else if key == "integrity" {
                let value: Ident = content.parse()?;
                integrity = match value.to_string().as_str() {
                    "none" => IntegrityChoice::None,
                    "crc32" => IntegrityChoice::Crc32,
                    "crc32_with_header" => IntegrityChoice::Crc32WithHeader,
                    _ => {
                        return Err(syn::Error::new_spanned(
                            value,
                            "expected none, crc32, or crc32_with_header",
                        ));
                    }
                };
            } else if key == "device_flush" {
                if device_flush_os.is_some() {
                    return Err(syn::Error::new_spanned(key, "duplicate device_flush"));
                }
                let value: Ident = content.parse()?;
                device_flush_os = Some(match value.to_string().as_str() {
                    "full" => false,
                    "os" => true,
                    _ => {
                        return Err(syn::Error::new_spanned(
                            value,
                            "expected full (flush the drive cache) or os (the OS's plain sync)",
                        ));
                    }
                });
            } else if key == "liveness" {
                let value: Ident = content.parse()?;
                liveness = match value.to_string().as_str() {
                    "none" => LivenessChoice::None,
                    "footer_flags" => LivenessChoice::FooterFlags,
                    _ => {
                        return Err(syn::Error::new_spanned(
                            value,
                            "expected none or footer_flags",
                        ));
                    }
                };
            } else if key == "recovery" {
                let value: Ident = content.parse()?;
                recovery = match value.to_string().as_str() {
                    "strict" => RecoveryChoice::Strict,
                    "truncate_tail" => RecoveryChoice::TruncateTail,
                    "mark_tail" => RecoveryChoice::MarkTail,
                    _ => {
                        return Err(syn::Error::new_spanned(
                            value,
                            "expected strict, truncate_tail, or mark_tail",
                        ));
                    }
                };
            } else if key == "manifest" {
                let value: Ident = content.parse()?;
                manifest = match value.to_string().as_str() {
                    "none" => ManifestChoice::None,
                    "embedded" => ManifestChoice::Embedded,
                    _ => return Err(syn::Error::new_spanned(value, "expected none or embedded")),
                };
            } else if key == "compression" {
                compression = parse_compression_choice(&content)?;
            } else if key == "limits" {
                let value: Ident = content.parse()?;
                if value != "trusted_unbounded" {
                    return Err(syn::Error::new_spanned(
                        value,
                        "expected trusted_unbounded or limits { ... }",
                    ));
                }
                limits = Some(LimitsChoice::TrustedUnbounded);
            } else if key == "preset" {
                let value: Ident = content.parse()?;
                layout_preset = Some(match value.to_string().as_str() {
                    "varlit_native" => LayoutPresetChoice::VarlitNative,
                    "none" => LayoutPresetChoice::None,
                    "custom" => LayoutPresetChoice::Custom,
                    _ => {
                        return Err(syn::Error::new_spanned(
                            value,
                            "expected varlit_native, none, or custom",
                        ));
                    }
                });
            } else if key == "blocks" {
                let inner;
                bracketed!(inner in content);
                let parsed = Punctuated::<Type, Token![,]>::parse_terminated(&inner)?;
                registry_blocks = Some(parsed.into_iter().collect());
            } else if key == "dims" {
                return Err(syn::Error::new_spanned(
                    key,
                    "expected dims { name: type, ... }",
                ));
            } else if key == "aux" {
                return Err(syn::Error::new_spanned(
                    key,
                    "expected aux { name: byte_len, ... }",
                ));
            } else if key == "layout" {
                return Err(syn::Error::new_spanned(
                    key,
                    "expected layout { file_header ... segment ... }",
                ));
            } else {
                return Err(syn::Error::new_spanned(
                    key,
                    "unsupported varlit_format key",
                ));
            }
            content.parse::<Token![;]>()?;
        }

        let dims = dims.unwrap_or_default();
        let matrix_aux = matrix_aux.unwrap_or_default();
        let registry_blocks = registry_blocks.unwrap_or_default();
        let inline_blocks = inline_blocks.unwrap_or_default();
        if inline_blocks.iter().any(|block| block.finite_key.is_some())
            && !matches!(schema_hash, SchemaHashChoice::Computed)
        {
            return Err(content.error("finite keys require schema_hash: computed so value/code changes cannot silently reinterpret a file"));
        }
        let layout_segments = layout_segments.unwrap_or_default();
        let limits = limits.unwrap_or_else(|| LimitsChoice::Finite(Vec::new()));
        if typed_api && inline_blocks.is_empty() && layout_segments.is_empty() {
            return Err(content.error("format syntax requires inline blocks"));
        }
        if !typed_api && registry_blocks.is_empty() {
            return Err(content.error("missing blocks"));
        }
        validate_matrix_format(&dims, matrix_commit.as_ref(), &matrix_aux, &inline_blocks)?;
        if keyed_storage.is_none()
            && let Some((_, at)) = inline_blocks.iter().find_map(|block| {
                block
                    .keyed_placement
                    .as_ref()
                    .filter(|(placement, _)| *placement == KeyedPlacementDecl::InPlace)
            })
        {
            return Err(syn::Error::new_spanned(
                at,
                "keyed_storage = in_place places a block in keyed storage; this format declares none: add `keyed_storage: in_place;`",
            ));
        }
        if let Some(limit) = &transaction_limit
            && !matches!(
                commit,
                CommitChoice::TransactionMarkerOnFlush
                    | CommitChoice::TransactionMarkerExplicit
                    | CommitChoice::TransactionMarkerOnFlushSingleBarrier
                    | CommitChoice::TransactionMarkerExplicitSingleBarrier
                    | CommitChoice::TransactionMarkerOnFlushLinked
                    | CommitChoice::TransactionMarkerExplicitLinked
            )
        {
            let message = "max_transaction_bytes limits transactions, which only commit: transaction_marker(...) has";
            return Err(match limit {
                TransactionLimitDecl::Bytes(value) => syn::Error::new_spanned(value, message),
                TransactionLimitDecl::Unbounded(value) => syn::Error::new_spanned(value, message),
            });
        }
        // A log-only format has a ring when its log is a region: declared,
        // or the default, which needs `schema_hash: computed` and no
        // `log_storage: linear`.
        let ring = !dims.is_empty()
            || keyed_storage.is_some()
            || log_region.is_some()
            || (log_linear.is_none() && matches!(schema_hash, SchemaHashChoice::Computed));
        if let Some(value) = &ring_bytes
            && !ring
        {
            return Err(syn::Error::new_spanned(
                value,
                "ring_bytes sizes the write-ahead ring of matrix blocks, keyed_storage or a log region; this format has none",
            ));
        }
        if let Some(value) = &ring_growth
            && !ring
        {
            return Err(syn::Error::new_spanned(
                value,
                "ring_growth bounds the write-ahead ring of matrix blocks, keyed_storage or a log region; this format has none",
            ));
        }

        if let Some(value) = &checkpoint_bytes
            && !ring
        {
            return Err(syn::Error::new_spanned(
                value,
                "checkpoint_bytes bounds the checkpoints of matrix blocks, keyed_storage or a log region; this format has none",
            ));
        }

        if let Some(value) = &log_region
            && !matches!(schema_hash, SchemaHashChoice::Computed)
        {
            return Err(syn::Error::new_spanned(
                value,
                "log_storage: region requires schema_hash: computed so a build that reads only the append log refuses the file",
            ));
        }

        if let Some((_, at)) = &hash_chain
            && !matches!(schema_hash, SchemaHashChoice::Computed)
        {
            return Err(syn::Error::new_spanned(
                at,
                "hash_chain requires schema_hash: computed so the chain is bound to the format and a build that cannot check it refuses the file",
            ));
        }

        Ok(Self {
            vis,
            name,
            magic: magic.ok_or_else(|| content.error("missing magic"))?,
            version: version.ok_or_else(|| content.error("missing version"))?,
            endian,
            schema_hash,
            extension,
            index,
            commit,
            integrity,
            liveness,
            header_slots,
            keyed_storage,
            ring_bytes,
            ring_growth,
            checkpoint_bytes,
            transaction_limit,
            log_region,
            log_linear,
            hash_chain,
            device_flush_os: device_flush_os.unwrap_or(false),
            recovery,
            manifest,
            compression,
            limits,
            dims,
            matrix_commit,
            matrix_aux,
            registry_blocks,
            inline_blocks,
            layout_preset,
            layout_file_header,
            layout_segments,
            typed_api,
            crate_path,
        })
    }
}

pub(super) const READ_LIMIT_KEYS: &[&str] = &[
    "file_len",
    "records",
    "index_bytes",
    "scan_bytes",
    "record_payload",
    "logical_payload",
    "materialized_bytes",
    "segments",
    "matrix_dimension",
    "matrix_cells",
    "matrix_bitmap",
    "matrix_crc",
    "matrix_metadata",
    "matrix_slot_region",
    "mmap",
    "keyed_tail",
    "header_extension",
];
