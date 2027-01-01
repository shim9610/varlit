// Parsing read limits, policies and the other format settings.

// Included by `format_parse.rs`, whose module it shares.

pub(super) fn parse_read_limits(input: ParseStream<'_>) -> Result<Vec<LimitEntry>> {
    let mut entries = Vec::new();
    while !input.is_empty() {
        let key: Ident = input.parse()?;
        let key_text = key.to_string();
        if !READ_LIMIT_KEYS.contains(&key_text.as_str()) {
            return Err(syn::Error::new_spanned(
                key,
                "unknown Varlit read limit key",
            ));
        }
        if entries.iter().any(|entry: &LimitEntry| entry.key == key) {
            return Err(syn::Error::new_spanned(
                key,
                format!("duplicate Varlit read limit key {key_text:?}"),
            ));
        }
        input.parse::<Token![:]>()?;
        let value: LitInt = input.parse()?;
        entries.push(LimitEntry {
            key,
            value: value.base10_parse::<u64>()?,
        });
        input.parse::<Token![;]>()?;
    }

    Ok(entries)
}

pub(super) fn note_format_key(seen: &mut Vec<String>, key: &Ident) -> Result<()> {
    let key_text = key.to_string();
    if seen.iter().any(|seen| seen == &key_text) {
        return Err(syn::Error::new_spanned(
            key,
            format!("duplicate varlit_format key {key_text:?}"),
        ));
    }
    seen.push(key_text);
    Ok(())
}

pub(super) fn parse_index_choice(input: ParseStream<'_>) -> Result<IndexChoice> {
    if input.peek(syn::token::Bracket) {
        let inner;
        bracketed!(inner in input);
        let mut choice = IndexChoice::empty();
        let mut seen_any = false;
        while !inner.is_empty() {
            choice = parse_index_entry(&inner, choice)?;
            seen_any = true;
            if inner.is_empty() {
                break;
            }
            inner.parse::<Token![,]>()?;
        }
        if !seen_any {
            return Err(inner.error("index list must not be empty"));
        }
        return Ok(choice);
    }
    parse_index_entry(input, IndexChoice::empty())
}

/// One entry of the `index: [...]` list.
///
/// Entries are bare idents (`scan_on_open`) or call-shaped
/// (`offset_sidecar(per_block)`); the list previously parsed as
/// `Punctuated<Ident, Comma>`, which cannot express the second form.
pub(super) fn parse_index_entry(
    input: ParseStream<'_>,
    choice: IndexChoice,
) -> Result<IndexChoice> {
    let value: Ident = input.parse()?;
    apply_index_ident(choice, value)
}

pub(super) fn apply_index_ident(mut choice: IndexChoice, value: Ident) -> Result<IndexChoice> {
    match value.to_string().as_str() {
        "scan_on_open" => {
            choice.scan_on_open = true;
            Ok(choice)
        }
        "checkpoint_on_flush" => {
            choice.scan_on_open = true;
            choice.checkpoint_on_flush = true;
            Ok(choice)
        }
        "block_offset_chain" => Ok(choice.with_block_offset_chain()),
        "keyed_offset_chain" => Ok(choice.with_keyed_offset_chain()),
        "header_tails" => Ok(choice.with_header_tails()),
        _ => Err(syn::Error::new_spanned(
            value,
            "expected scan_on_open, checkpoint_on_flush, block_offset_chain, keyed_offset_chain, or header_tails",
        )),
    }
}

pub(super) fn parse_commit_choice(input: ParseStream<'_>) -> Result<ParsedCommitChoice> {
    let value: Ident = input.parse()?;
    match value.to_string().as_str() {
        "none" => Ok(ParsedCommitChoice::Append(CommitChoice::None)),
        "record_footer" => Ok(ParsedCommitChoice::Append(CommitChoice::RecordFooter)),
        "transaction_marker" => {
            let args;
            parenthesized!(args in input);
            let mode: Ident = args.parse()?;
            // `transaction_marker(mode, single_barrier)`: one storage barrier
            // per durable commit (requires crc32_with_header integrity).
            // `transaction_marker(mode, linked)`: markers carry the CRC of
            // the bytes since the previous marker; opens check a bounded
            // window.
            let mut barrier = None;
            if !args.is_empty() {
                args.parse::<Token![,]>()?;
                let ident: Ident = args.parse()?;
                if ident != "single_barrier" && ident != "linked" {
                    return Err(syn::Error::new_spanned(
                        ident,
                        "expected single_barrier or linked",
                    ));
                }
                barrier = Some(ident.to_string());
            }
            if !args.is_empty() {
                return Err(args.error(
                    "transaction_marker accepts a mode and an optional single_barrier or linked",
                ));
            }
            let on_flush = match mode.to_string().as_str() {
                "on_flush" => true,
                "explicit" => false,
                _ => {
                    return Err(syn::Error::new_spanned(
                        mode,
                        "expected on_flush or explicit",
                    ));
                }
            };
            Ok(ParsedCommitChoice::Append(match (on_flush, barrier.as_deref()) {
                (true, None) => CommitChoice::TransactionMarkerOnFlush,
                (false, None) => CommitChoice::TransactionMarkerExplicit,
                (true, Some("single_barrier")) => {
                    CommitChoice::TransactionMarkerOnFlushSingleBarrier
                }
                (false, Some("single_barrier")) => {
                    CommitChoice::TransactionMarkerExplicitSingleBarrier
                }
                (true, _) => CommitChoice::TransactionMarkerOnFlushLinked,
                (false, _) => CommitChoice::TransactionMarkerExplicitLinked,
            }))
        }
        "cell_bitmap" => {
            let body;
            braced!(body in input);
            parse_matrix_commit(&body).map(ParsedCommitChoice::Matrix)
        }
        _ => Err(syn::Error::new_spanned(
            value,
            "expected none, record_footer, transaction_marker(...), or cell_bitmap { ... }",
        )),
    }
}

pub(super) struct LayoutDecl {
    pub(super) file_header: Option<LayoutFileHeader>,
    pub(super) segments: Vec<LayoutSegment>,
}

/// `header_slots { capacity: N; integrity: none|rolling|sealed; blocks: [..]; }`
///
/// `capacity` and `blocks` are both required, and neither has a defensible
/// default: a region with no declared blocks can hold nothing, and a capacity
/// picked by the macro would be a size the caller has to discover from a
/// failure rather than choose. `integrity` defaults to `none`, which is the
/// setting that costs nothing.
pub(super) fn parse_header_slots(input: ParseStream<'_>) -> Result<HeaderSlotsChoice> {
    let mut capacity: Option<u32> = None;
    let mut integrity = HeaderSlotIntegrityChoice::None;
    let mut blocks: Option<Vec<Type>> = None;

    while !input.is_empty() {
        let key: Ident = input.parse()?;
        input.parse::<Token![:]>()?;
        if key == "capacity" {
            let value: LitInt = input.parse()?;
            capacity = Some(value.base10_parse()?);
        } else if key == "integrity" {
            let value: Ident = input.parse()?;
            integrity = match value.to_string().as_str() {
                "none" => HeaderSlotIntegrityChoice::None,
                "rolling" => HeaderSlotIntegrityChoice::Rolling,
                "sealed" => HeaderSlotIntegrityChoice::Sealed,
                _ => {
                    return Err(syn::Error::new_spanned(
                        value,
                        "expected none, rolling, or sealed",
                    ));
                }
            };
        } else if key == "blocks" {
            let inner;
            bracketed!(inner in input);
            let parsed = Punctuated::<Type, Token![,]>::parse_terminated(&inner)?;
            blocks = Some(parsed.into_iter().collect());
        } else {
            return Err(syn::Error::new_spanned(
                key,
                "expected capacity, integrity, or blocks",
            ));
        }
        if input.peek(Token![;]) {
            input.parse::<Token![;]>()?;
        }
    }

    let capacity = capacity
        .ok_or_else(|| syn::Error::new(input.span(), "header_slots requires a capacity"))?;
    let blocks = blocks
        .ok_or_else(|| syn::Error::new(input.span(), "header_slots requires a blocks list"))?;
    Ok(HeaderSlotsChoice {
        capacity,
        integrity,
        blocks,
    })
}

pub(super) fn parse_layout(input: ParseStream<'_>) -> Result<LayoutDecl> {
    let mut file_header = None;
    let mut segments = Vec::new();
    while !input.is_empty() {
        let keyword: Ident = input.parse()?;
        match keyword.to_string().as_str() {
            "file_header" => {
                if file_header.is_some() {
                    return Err(syn::Error::new_spanned(
                        keyword,
                        "layout can declare at most one file_header",
                    ));
                }
                let name: Ident = input.parse()?;
                let inner;
                braced!(inner in input);
                file_header = Some(LayoutFileHeader {
                    name,
                    fields: parse_layout_fields(&inner)?,
                });
            }
            "segment" => {
                let name: Ident = input.parse()?;
                let mut repeat = SegmentRepeatChoice::Once;
                if input.peek(Ident) {
                    let repeat_keyword: Ident = input.parse()?;
                    if repeat_keyword != "repeat" {
                        return Err(syn::Error::new_spanned(repeat_keyword, "expected repeat"));
                    }
                    let repeat_value: Ident = input.parse()?;
                    repeat = match repeat_value.to_string().as_str() {
                        "once" => SegmentRepeatChoice::Once,
                        "until_eof" => SegmentRepeatChoice::UntilEof,
                        _ => {
                            return Err(syn::Error::new_spanned(
                                repeat_value,
                                "expected once or until_eof",
                            ));
                        }
                    };
                }
                let inner;
                braced!(inner in input);
                segments.push(parse_layout_segment_body(name, repeat, &inner)?);
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    keyword,
                    "expected file_header or segment",
                ));
            }
        }
        if input.peek(Token![;]) {
            input.parse::<Token![;]>()?;
        }
    }
    Ok(LayoutDecl {
        file_header,
        segments,
    })
}

pub(super) fn parse_layout_segment_body(
    name: Ident,
    repeat: SegmentRepeatChoice,
    input: ParseStream<'_>,
) -> Result<LayoutSegment> {
    let mut lead_in = None;
    let mut metadata = None;
    let mut raw_region = None;
    let mut footer = None;
    while !input.is_empty() {
        let keyword: Ident = input.parse()?;
        match keyword.to_string().as_str() {
            "lead_in" => {
                let lead_name: Ident = input.parse()?;
                let inner;
                braced!(inner in input);
                lead_in = Some(LayoutLeadIn {
                    name: lead_name,
                    fields: parse_layout_fields(&inner)?,
                });
            }
            "metadata" => {
                metadata = Some(input.parse()?);
                input.parse::<Token![;]>()?;
            }
            "raw_region" => {
                raw_region = Some(input.parse()?);
                input.parse::<Token![;]>()?;
            }
            "footer" => {
                let footer_name: Ident = input.parse()?;
                let inner;
                braced!(inner in input);
                footer = Some(LayoutFooter {
                    name: footer_name,
                    fields: parse_layout_fields(&inner)?,
                });
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    keyword,
                    "expected lead_in, metadata, raw_region, or footer",
                ));
            }
        }
    }
    Ok(LayoutSegment {
        name,
        repeat,
        lead_in: lead_in.ok_or_else(|| input.error("layout segment requires lead_in"))?,
        metadata: metadata.ok_or_else(|| input.error("layout segment requires metadata"))?,
        raw_region: raw_region.ok_or_else(|| input.error("layout segment requires raw_region"))?,
        footer,
    })
}

pub(super) fn parse_layout_fields(input: ParseStream<'_>) -> Result<Vec<LayoutField>> {
    let mut fields = Vec::new();
    while !input.is_empty() {
        let ty_ident: Ident = input.parse()?;
        let name: Ident = input.parse()?;
        let mut source = LayoutFieldSourceChoice::Caller;
        let ty = match ty_ident.to_string().as_str() {
            "bytes" => {
                input.parse::<Token![=]>()?;
                let bytes: LitByteStr = input.parse()?;
                let len = bytes.value().len() as u64;
                source = LayoutFieldSourceChoice::LiteralBytes(bytes);
                LayoutFieldTypeChoice::Bytes(len)
            }
            "u8" => LayoutFieldTypeChoice::U8,
            "u16" => LayoutFieldTypeChoice::U16,
            "u32" => LayoutFieldTypeChoice::U32,
            "u64" => LayoutFieldTypeChoice::U64,
            "i64" => LayoutFieldTypeChoice::I64,
            _ => {
                return Err(syn::Error::new_spanned(
                    ty_ident,
                    "expected bytes, u8, u16, u32, u64, or i64",
                ));
            }
        };
        if !matches!(ty, LayoutFieldTypeChoice::Bytes(_)) && input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            if input.peek(Ident) {
                source = LayoutFieldSourceChoice::Finalize(parse_layout_finalize(input)?);
            } else {
                let value: LitInt = input.parse()?;
                source = match ty {
                    LayoutFieldTypeChoice::I64 => {
                        LayoutFieldSourceChoice::LiteralI64(value.base10_parse::<i64>()?)
                    }
                    _ => LayoutFieldSourceChoice::LiteralU64(value.base10_parse::<u64>()?),
                };
            }
        }
        input.parse::<Token![;]>()?;
        fields.push(LayoutField { name, ty, source });
    }
    Ok(fields)
}

pub(super) fn parse_layout_finalize(input: ParseStream<'_>) -> Result<LayoutFinalizeChoice> {
    let function: Ident = input.parse()?;
    if function != "finalize" {
        return Err(syn::Error::new_spanned(function, "expected finalize"));
    }
    let args;
    parenthesized!(args in input);
    let mut target = None;
    let mut relative_to = None;
    while !args.is_empty() {
        let key: Ident = args.parse()?;
        args.parse::<Token![=]>()?;
        let value: Ident = args.parse()?;
        match key.to_string().as_str() {
            "target" => target = Some(parse_layout_anchor(value)?),
            "relative_to" => relative_to = Some(parse_layout_anchor(value)?),
            _ => {
                return Err(syn::Error::new_spanned(
                    key,
                    "expected target or relative_to",
                ));
            }
        }
        if args.peek(Token![,]) {
            args.parse::<Token![,]>()?;
        }
    }
    Ok(LayoutFinalizeChoice {
        target: target.ok_or_else(|| args.error("finalize requires target"))?,
        relative_to: relative_to.ok_or_else(|| args.error("finalize requires relative_to"))?,
    })
}

pub(super) fn parse_layout_anchor(value: Ident) -> Result<LayoutAnchorChoice> {
    Ok(match value.to_string().as_str() {
        "segment_start" => LayoutAnchorChoice::SegmentStart,
        "after_lead_in" => LayoutAnchorChoice::AfterLeadIn,
        "metadata_start" => LayoutAnchorChoice::MetadataStart,
        "raw_region_start" => LayoutAnchorChoice::RawRegionStart,
        "segment_end" => LayoutAnchorChoice::SegmentEnd,
        "footer_start" => LayoutAnchorChoice::FooterStart,
        "footer_end" => LayoutAnchorChoice::FooterEnd,
        _ => {
            return Err(syn::Error::new_spanned(
                value,
                "expected a known layout anchor",
            ));
        }
    })
}

pub(super) fn parse_matrix_dims(input: ParseStream<'_>) -> Result<Vec<MatrixDim>> {
    let mut dims = Vec::new();
    while !input.is_empty() {
        let name: Ident = input.parse()?;
        input.parse::<Token![:]>()?;
        let ty: Type = input.parse()?;
        dims.push(MatrixDim { name, ty });
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
    }
    Ok(dims)
}

pub(super) fn parse_matrix_commit(input: ParseStream<'_>) -> Result<MatrixCommit> {
    let mut keyspace = None;
    let mut categories = None;
    let mut singles = None;
    let mut per_channel = None;
    while !input.is_empty() {
        let key: Ident = input.parse()?;
        input.parse::<Token![=]>()?;
        let inner;
        bracketed!(inner in input);
        let parsed = Punctuated::<Ident, Token![,]>::parse_terminated(&inner)?;
        let values: Vec<Ident> = parsed.into_iter().collect();
        match key.to_string().as_str() {
            "keyspace" => keyspace = Some(values),
            "categories" => categories = Some(values),
            "singles" => singles = Some(values),
            "per_channel" => per_channel = Some(values),
            _ => {
                return Err(syn::Error::new_spanned(
                    key,
                    "expected keyspace, categories, singles, or per_channel",
                ));
            }
        }
        if input.peek(Token![;]) {
            input.parse::<Token![;]>()?;
        } else if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
    }
    Ok(MatrixCommit {
        keyspace: keyspace.unwrap_or_default(),
        categories: categories.unwrap_or_default(),
        singles: singles.unwrap_or_default(),
        per_channel: per_channel.unwrap_or_default(),
    })
}

pub(super) fn parse_matrix_aux(input: ParseStream<'_>) -> Result<Vec<MatrixAux>> {
    let mut aux = Vec::new();
    while !input.is_empty() {
        let name: Ident = input.parse()?;
        input.parse::<Token![:]>()?;
        let len: LitInt = input.parse()?;
        aux.push(MatrixAux {
            name,
            byte_len: len.base10_parse::<u64>()?,
        });
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
    }
    Ok(aux)
}

pub(super) fn parse_inline_blocks(input: ParseStream<'_>) -> Result<Vec<InlineBlock>> {
    let mut blocks = Vec::new();
    while !input.is_empty() {
        blocks.push(parse_inline_block(input)?);
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        } else if input.peek(Token![;]) {
            input.parse::<Token![;]>()?;
        }
    }
    Ok(blocks)
}
