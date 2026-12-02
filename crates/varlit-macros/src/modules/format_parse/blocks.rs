// Parsing inline blocks and compression choices.

// Included by `format_parse.rs`, whose module it shares.

pub(super) fn parse_inline_block(input: ParseStream<'_>) -> Result<InlineBlock> {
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
    while !meta.is_empty() {
        let key: Ident = meta.parse()?;
        meta.parse::<Token![=]>()?;
        match key.to_string().as_str() {
            "id" => {
                let value: LitInt = meta.parse()?;
                id = Some(value.base10_parse::<u32>()?);
            }
            "version" => {
                let value: LitInt = meta.parse()?;
                version = value.base10_parse::<u16>()?;
            }
            "key" => {
                let inner;
                bracketed!(inner in meta);
                let parsed = Punctuated::<Ident, Token![,]>::parse_terminated(&inner)?;
                if parsed.is_empty() {
                    return Err(syn::Error::new_spanned(key, "key list must not be empty"));
                }
                key_fields = parsed.into_iter().collect();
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
                if durability.is_some() {
                    return Err(syn::Error::new_spanned(key, "duplicate durability"));
                }
                let value: Ident = meta.parse()?;
                if value != "immediate" && value != "deferred" {
                    return Err(syn::Error::new_spanned(
                        value,
                        "expected immediate or deferred",
                    ));
                }
                durability = Some(LitStr::new(&value.to_string(), value.span()));
            }
            "immediate_if" => {
                if immediate_if.is_some() {
                    return Err(syn::Error::new_spanned(key, "duplicate immediate_if"));
                }
                let value: syn::Path = meta.parse()?;
                immediate_if = Some(LitStr::new(&quote!(#value).to_string(), key.span()));
            }
            "key_index" => {
                return Err(syn::Error::new_spanned(
                    key,
                    "key_index was removed: keyed records no longer keep a disk \
                     index sidecar; see docs/design/bounded-keyed-storage.md",
                ));
            }
            "dims" => {
                let inner;
                bracketed!(inner in meta);
                let parsed = Punctuated::<Ident, Token![,]>::parse_terminated(&inner)?;
                if parsed.is_empty() {
                    return Err(syn::Error::new_spanned(key, "dims list must not be empty"));
                }
                matrix_dims = parsed.into_iter().collect();
            }
            "category" => {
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
                    "expected id, version, key, key_values, key_domain, durability, immediate_if, dims, category, or tile",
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
        let name: Ident = body.parse()?;
        body.parse::<Token![:]>()?;
        let ty: Type = body.parse()?;
        let mut default = false;
        if body.peek(Token![=]) {
            body.parse::<Token![=]>()?;
            let value: Ident = body.parse()?;
            if value != "default" {
                return Err(syn::Error::new_spanned(value, "expected default"));
            }
            default = true;
        }
        if matches!(&kind, InlineBlockKind::Fixed | InlineBlockKind::Matrix(_)) && default {
            return Err(syn::Error::new_spanned(
                &name,
                "field defaults are only supported on variable blocks",
            ));
        }
        let field_id = fields.len() as u32 + 1;
        fields.push(InlineField {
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
    if version == 0 {
        return Err(syn::Error::new_spanned(
            &name,
            "block version must be non-zero",
        ));
    }
    for (index, key) in key_fields.iter().enumerate() {
        if key_fields[(index + 1)..].iter().any(|other| other == key) {
            return Err(syn::Error::new_spanned(key, "duplicate key field"));
        }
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
        kind,
        name,
        id,
        version,
        key_fields,
        finite_key,
        durability,
        immediate_if,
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
