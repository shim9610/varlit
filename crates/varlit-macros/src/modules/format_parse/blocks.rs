// Parsing inline blocks and compression choices.

// Included by `format_parse.rs`, whose module it shares.

/// The doc comments in front of an inline block or one of its fields, and
/// the `#[varlit(...)]` attributes among them.
///
/// Nothing else is passed on to the generated struct: the struct's derives and
/// visibility are chosen by the format declaration.
fn split_inline_attrs(
    attrs: Vec<syn::Attribute>,
    other: &str,
) -> Result<(Vec<syn::Attribute>, Vec<syn::Attribute>)> {
    let mut docs = Vec::new();
    let mut settings = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("doc") {
            docs.push(attr);
        } else if attr.path().is_ident("varlit") {
            settings.push(attr);
        } else {
            return Err(syn::Error::new_spanned(attr, other));
        }
    }
    Ok((docs, settings))
}

pub(super) fn parse_inline_block(input: ParseStream<'_>) -> Result<InlineBlock> {
    let (docs, settings) = split_inline_attrs(
        input.call(syn::Attribute::parse_outer)?,
        "only doc comments are supported on an inline block",
    )?;
    if let Some(attr) = settings.first() {
        return Err(syn::Error::new_spanned(
            attr,
            "an inline block takes its settings in the parentheses after its name: \
             `fixed Name(id = 1, ...)`",
        ));
    }
    let kind_ident: Ident = input.parse()?;
    let kind_name = kind_ident.to_string();
    let mut matrix_dims = Vec::new();
    let mut matrix_category = None;
    let mut matrix_tile: Option<(Ident, [u64; 2])> = None;
    let kind = match kind_name.as_str() {
        "fixed" => InlineBlockKind::Fixed,
        "variable" => InlineBlockKind::Variable,
        "matrix" => InlineBlockKind::Matrix(MatrixBlockMeta {
            dims: Vec::new(),
            category: Ident::new("__varlit_missing_category", kind_ident.span()),
            tile: None,
        }),
        _ => {
            return Err(syn::Error::new_spanned(
                kind_ident,
                "expected fixed, variable, or matrix",
            ));
        }
    };
    let name: Ident = input.parse()?;
    let meta;
    parenthesized!(meta in input);
    let mut id = None;
    let mut version = 1u16;
    let mut key_fields = Vec::new();
    let mut finite_key_decl = None;
    let mut durability = None;
    let mut immediate_if = None;
    let mut endian = None;
    let mut keyed_placement = None;
    let mut hash_chain = None;
    let mut own_log_region = None;
    let mut seen = Vec::new();
    while !meta.is_empty() {
        let key: Ident = meta.parse()?;
        meta.parse::<Token![=]>()?;
        match key.to_string().as_str() {
            "id" => {
                note_block_setting(&mut seen, "id", &key)?;
                let value: LitInt = meta.parse()?;
                id = Some(value.base10_parse::<u32>()?);
            }
            "version" => {
                note_block_setting(&mut seen, "version", &key)?;
                version = parse_version_decl(&meta)?;
            }
            "key" => {
                note_block_setting(&mut seen, "key", &key)?;
                key_fields = parse_key_decl(&meta, &key)?;
            }
            "endian" => {
                note_block_setting(&mut seen, "endian", &key)?;
                endian = Some(parse_endian_decl(&meta)?);
            }
            "key_values" | "key_domain" => {
                if finite_key_decl.is_some() {
                    return Err(syn::Error::new_spanned(
                        key,
                        "declare key_values or key_domain exactly once",
                    ));
                }
                finite_key_decl = Some(if key == "key_values" {
                    finite_key::parse_values(&meta)?
                } else {
                    finite_key::parse_domain(&meta)?
                });
            }
            "durability" => {
                note_block_setting(&mut seen, "durability", &key)?;
                durability = Some(parse_durability_decl(&meta)?);
            }
            "immediate_if" => {
                note_block_setting(&mut seen, "immediate_if", &key)?;
                immediate_if = Some(parse_immediate_if_decl(&meta)?);
            }
            "keyed_storage" => {
                note_block_setting(&mut seen, "keyed_storage", &key)?;
                keyed_placement = Some((parse_keyed_placement_decl(&meta)?, key));
            }
            "hash_chain" => {
                note_block_setting(&mut seen, "hash_chain", &key)?;
                hash_chain = Some(parse_hash_chain_member_decl(&meta)?);
            }
            "log_region" => {
                note_block_setting(&mut seen, "log_region", &key)?;
                own_log_region = Some(parse_log_region_decl(&meta)?);
            }
            "key_index" => {
                return Err(syn::Error::new_spanned(
                    key,
                    "key_index was removed: keyed records no longer keep a disk \
                     index sidecar; see docs/design/bounded-keyed-storage.md",
                ));
            }
            "dims" => {
                note_block_setting(&mut seen, "dims", &key)?;
                let inner;
                bracketed!(inner in meta);
                let parsed = Punctuated::<Ident, Token![,]>::parse_terminated(&inner)?;
                if parsed.is_empty() {
                    return Err(syn::Error::new_spanned(key, "dims list must not be empty"));
                }
                matrix_dims = parsed.into_iter().collect();
            }
            "category" => {
                note_block_setting(&mut seen, "category", &key)?;
                matrix_category = Some(meta.parse()?);
            }
            "tile" => {
                if matrix_tile.is_some() {
                    return Err(syn::Error::new_spanned(key, "duplicate tile"));
                }
                let inner;
                bracketed!(inner in meta);
                let parsed = Punctuated::<LitInt, Token![,]>::parse_terminated(&inner)?;
                let values = parsed
                    .iter()
                    .map(|value| value.base10_parse::<u64>())
                    .collect::<Result<Vec<_>>>()?;
                let [rows, cols] = values[..] else {
                    return Err(syn::Error::new_spanned(
                        key,
                        "tile takes exactly two extents: tile = [rows, cols]",
                    ));
                };
                if rows == 0 || cols == 0 {
                    return Err(syn::Error::new_spanned(
                        key,
                        "tile extents must be non-zero",
                    ));
                }
                matrix_tile = Some((key, [rows, cols]));
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    key,
                    "expected id, version, key, key_values, key_domain, keyed_storage, hash_chain, log_region, endian, durability, immediate_if, dims, category, or tile",
                ));
            }
        }
        if meta.peek(Token![,]) {
            meta.parse::<Token![,]>()?;
        }
    }
    let kind = if matches!(&kind, InlineBlockKind::Matrix(_)) {
        if !key_fields.is_empty() {
            return Err(syn::Error::new_spanned(
                &name,
                "matrix blocks use dims for their keyspace, not key",
            ));
        }
        InlineBlockKind::Matrix(MatrixBlockMeta {
            dims: matrix_dims,
            category: matrix_category
                .ok_or_else(|| syn::Error::new_spanned(&name, "missing matrix category"))?,
            tile: matrix_tile.map(|(_, tile)| tile),
        })
    } else {
        if let Some((key, _)) = &matrix_tile {
            return Err(syn::Error::new_spanned(
                key,
                "tile is only supported on matrix blocks",
            ));
        }
        if !matrix_dims.is_empty() {
            return Err(syn::Error::new_spanned(
                &name,
                "dims is only supported on matrix blocks",
            ));
        }
        if matrix_category.is_some() {
            return Err(syn::Error::new_spanned(
                &name,
                "category is only supported on matrix blocks",
            ));
        }
        kind
    };
    let body;
    braced!(body in input);
    let mut fields = Vec::new();
    while !body.is_empty() {
        let (docs, settings) = split_inline_attrs(
            body.call(syn::Attribute::parse_outer)?,
            "only doc comments and #[varlit(...)] are supported on an inline field",
        )?;
        let mut decl = FieldDecl::default();
        for attr in &settings {
            parse_field_attr(attr, &mut decl)?;
        }
        let name: Ident = body.parse()?;
        body.parse::<Token![:]>()?;
        let ty: Type = body.parse()?;
        let mut default = decl.default;
        if body.peek(Token![=]) {
            body.parse::<Token![=]>()?;
            let value: Ident = body.parse()?;
            if value != "default" {
                return Err(syn::Error::new_spanned(value, "expected default"));
            }
            if default {
                return Err(syn::Error::new_spanned(value, "duplicate default"));
            }
            default = true;
        }
        if matches!(&kind, InlineBlockKind::Fixed | InlineBlockKind::Matrix(_)) && default {
            return Err(syn::Error::new_spanned(
                &name,
                "field defaults are only supported on variable blocks",
            ));
        }
        let field_id = decl.field_id.unwrap_or(fields.len() as u32 + 1);
        fields.push(InlineField {
            docs,
            name,
            ty,
            field_id,
            default,
        });
        if body.peek(Token![,]) {
            body.parse::<Token![,]>()?;
        }
    }
    let id = id.ok_or_else(|| syn::Error::new_spanned(&name, "missing block id"))?;
    if id >= 0xFFFF_FF00 {
        return Err(syn::Error::new_spanned(
            &name,
            "varlit block id is reserved; use an id below 0xFFFF_FF00",
        ));
    }
    check_field_ids(fields.iter().map(|field| (&field.name, field.field_id)))?;
    check_key_fields(&key_fields, "duplicate key field")?;
    if let Some((_, at)) = &keyed_placement
        && key_fields.is_empty()
    {
        return Err(syn::Error::new_spanned(at, KEYED_PLACEMENT_NEEDS_KEY));
    }
    for key in &key_fields {
        if !fields.iter().any(|field| field.name == *key) {
            return Err(syn::Error::new_spanned(key, "key field does not exist"));
        }
    }
    if let InlineBlockKind::Matrix(meta) = &kind {
        for (index, dim) in meta.dims.iter().enumerate() {
            if meta.dims[(index + 1)..].iter().any(|other| other == dim) {
                return Err(syn::Error::new_spanned(dim, "duplicate matrix dimension"));
            }
        }
    }
    let finite_key = if let Some(decl) = finite_key_decl {
        let finite = finite_key::FiniteKey::build(decl, &key_fields, &fields, name.span())?;
        if fields
            .iter()
            .any(|field| field.name == "key" && !key_fields.contains(&field.name))
        {
            return Err(syn::Error::new_spanned(
                &name,
                "finite keys reserve the generated field name `key`",
            ));
        }
        let position = fields
            .iter()
            .position(|field| key_fields.contains(&field.name))
            .unwrap();
        let field_id = fields[position].field_id;
        fields.retain(|field| !key_fields.contains(&field.name));
        let enum_name = format_ident!("{name}Key");
        let key_name = Ident::new("key", name.span());
        fields.insert(
            position,
            InlineField {
                docs: Vec::new(),
                name: key_name.clone(),
                ty: syn::parse_quote!(#enum_name),
                field_id,
                default: false,
            },
        );
        key_fields = vec![key_name];
        Some(finite)
    } else {
        None
    };
    Ok(InlineBlock {
        docs,
        kind,
        name,
        id,
        version,
        key_fields,
        finite_key,
        endian,
        durability,
        immediate_if,
        keyed_placement,
        hash_chain,
        own_log_region,
        fields,
    })
}

pub(super) fn parse_compression_choice(input: ParseStream<'_>) -> Result<CompressionChoice> {
    let value: Ident = input.parse()?;
    match value.to_string().as_str() {
        "none" => Ok(CompressionChoice::None),
        "variable_blocks" => {
            let args;
            parenthesized!(args in input);
            parse_variable_compression_choice(&args).map(CompressionChoice::VariableBlocks)
        }
        _ => Err(syn::Error::new_spanned(
            value,
            "expected none or variable_blocks(...)",
        )),
    }
}
