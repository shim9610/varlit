// Validating a parsed matrix format and its field types.

// Included by `format_parse.rs`, whose module it shares.

pub(super) fn validate_matrix_format(
    dims: &[MatrixDim],
    commit: Option<&MatrixCommit>,
    aux: &[MatrixAux],
    blocks: &[InlineBlock],
) -> Result<()> {
    for (index, dim) in dims.iter().enumerate() {
        if dims[(index + 1)..]
            .iter()
            .any(|other| other.name == dim.name)
        {
            return Err(syn::Error::new_spanned(
                &dim.name,
                "duplicate matrix dimension",
            ));
        }
    }

    let matrix_blocks: Vec<_> = blocks
        .iter()
        .filter_map(|block| match &block.kind {
            InlineBlockKind::Matrix(meta) => Some((block, meta)),
            _ => None,
        })
        .collect();
    if matrix_blocks.is_empty() {
        if !dims.is_empty() || commit.is_some() || !aux.is_empty() {
            return Err(syn::Error::new_spanned(
                dims.first()
                    .map(|dim| dim.name.clone())
                    .or_else(|| commit.and_then(|commit| commit.keyspace.first().cloned()))
                    .or_else(|| aux.first().map(|aux| aux.name.clone()))
                    .unwrap_or_else(|| Ident::new("commit", proc_macro2::Span::call_site())),
                "matrix dims/commit/aux require at least one matrix block",
            ));
        }
        return Ok(());
    }

    for (index, item) in aux.iter().enumerate() {
        if item.byte_len == 0 {
            return Err(syn::Error::new_spanned(
                &item.name,
                "matrix aux byte_len must be non-zero",
            ));
        }
        if aux[(index + 1)..]
            .iter()
            .any(|other| other.name == item.name)
        {
            return Err(syn::Error::new_spanned(&item.name, "duplicate matrix aux"));
        }
    }

    let commit = commit.ok_or_else(|| {
        syn::Error::new_spanned(
            &matrix_blocks[0].0.name,
            "matrix blocks require commit: cell_bitmap { ... }",
        )
    })?;
    if dims.is_empty() {
        return Err(syn::Error::new_spanned(
            &matrix_blocks[0].0.name,
            "matrix blocks require dims { ... }",
        ));
    }
    if commit.keyspace.is_empty() {
        return Err(syn::Error::new_spanned(
            &matrix_blocks[0].0.name,
            "matrix commit keyspace must not be empty",
        ));
    }
    if commit.keyspace.len() != 2 {
        return Err(syn::Error::new_spanned(
            &matrix_blocks[0].0.name,
            "P0 matrix commit keyspace must contain exactly two dimensions",
        ));
    }
    validate_ident_list("matrix commit keyspace", &commit.keyspace)?;
    validate_ident_list("matrix commit categories", &commit.categories)?;
    validate_ident_list("matrix commit singles", &commit.singles)?;
    validate_ident_list("matrix commit per_channel", &commit.per_channel)?;

    for key_dim in &commit.keyspace {
        if !dims
            .iter()
            .any(|dim| matrix_dimension_matches_key(&dim.name, key_dim))
        {
            return Err(syn::Error::new_spanned(
                key_dim,
                "matrix commit keyspace dimension is not declared in dims",
            ));
        }
    }
    for (index, (_, meta)) in matrix_blocks.iter().enumerate() {
        if meta.dims.len() != 2 {
            return Err(syn::Error::new_spanned(
                &meta.category,
                "P0 matrix block dims must contain exactly two dimensions",
            ));
        }
        for dim in &meta.dims {
            if !dims
                .iter()
                .any(|declared| matrix_dimension_matches_key(&declared.name, dim))
            {
                return Err(syn::Error::new_spanned(
                    dim,
                    "matrix block dimension is not declared in dims",
                ));
            }
        }
        if !commit
            .categories
            .iter()
            .any(|category| category == &meta.category)
        {
            return Err(syn::Error::new_spanned(
                &meta.category,
                "matrix block category is not declared in commit categories",
            ));
        }
        for (_, other) in &matrix_blocks[(index + 1)..] {
            if meta.category == other.category {
                return Err(syn::Error::new_spanned(
                    &other.category,
                    "matrix cell commit category must be unique per block",
                ));
            }
        }
    }
    for (block, _) in &matrix_blocks {
        for field in &block.fields {
            if !matrix_field_is_fixed_width(&field.ty) {
                return Err(syn::Error::new_spanned(
                    &field.name,
                    "P0 matrix fields must be a named type (or an array of one) whose \
                     codec has a fixed encoded width; references, raw pointers, slices, \
                     tuples, trait objects, `impl Trait` and function pointers can never \
                     occupy a matrix slot",
                ));
            }
        }
    }
    Ok(())
}

/// Permissive syntactic shape check for matrix field types.
///
/// A matrix slot needs a stride the compiler knows. Deciding *which* types have
/// one is a question about types, and a proc macro sees only spellings, so this
/// function deliberately does **not** answer it. It rejects exactly the source
/// shapes that can never denote a `VarlitEncode` type with a fixed encoded width
/// no matter what they resolve to — references, raw pointers, slices, tuples,
/// trait objects, `impl Trait`, function pointers, `dyn`/`!`/`_` and macro
/// invocations — and admits every named path plus arrays of an admitted
/// element.
///
/// The authority on the classification is the generated `SLOT_STRIDE`, which
/// resolves each element type's `VarlitEncode::WIRE_TYPE` and fails to compile
/// for anything without a fixed encoded width — see
/// [`matrix_slot_stride_tokens`].
///
/// The previous revision whitelisted the literal primitive spellings
/// (`"u32"`, `"f64"`, …). That made a *spelling* authoritative over a *type*
/// in both directions: `type Word = u32;` was rejected even though the alias
/// resolves to a perfectly good 4-byte slot (contradicting
/// `docs/api-reference.md`), while a user struct named `u32` in scope would
/// have been waved through to the const check anyway. Only the const check can
/// tell those apart, so only the const check decides. `PackedBitmap` — built-in
/// or user-defined — now fails there rather than here: the built-in owns a
/// `Vec<u8>` and encodes a `bit_len` plus a variable byte string, so it has no
/// fixed encoded width, and a same-named user type has no `VarlitEncode` impl at
/// all. It remains usable as an ordinary variable field.
pub(super) fn matrix_field_is_fixed_width(ty: &Type) -> bool {
    match ty {
        // A named path may be a primitive, an alias for one, or a user type
        // with a fixed-width codec. `SLOT_STRIDE` decides.
        Type::Path(_) => true,
        Type::Array(array) => matrix_field_is_fixed_width(&array.elem),
        Type::Group(group) => matrix_field_is_fixed_width(&group.elem),
        Type::Paren(paren) => matrix_field_is_fixed_width(&paren.elem),
        _ => false,
    }
}

/// The compile-time slot stride of an inline matrix block.
///
/// Every field contributes the encoded width of its own codec, resolved through
/// `VarlitEncode::WIRE_TYPE` rather than taken from `size_of`. The two disagree
/// for any type that owns heap storage — `size_of::<PackedBitmap>()` is the
/// width of a `Vec` plus a `u64`, not the width of the bytes it emits — so
/// deriving the stride from the Rust object size could publish a matrix whose
/// slots do not match the values written into them. A wire type with no fixed
/// width has no stride, and the const evaluation of this expression is what
/// rejects it, whatever the field type is spelled.
pub(super) fn matrix_slot_stride_tokens(fields: &[InlineField]) -> TokenStream2 {
    let terms = fields.iter().map(|field| {
        let mut ty = &field.ty;
        let mut count = quote!(1u64);
        while let Type::Array(array) = ty {
            let len = &array.len;
            count = quote!(#count * ((#len) as u64));
            ty = &array.elem;
        }
        quote!(#count * __varlit_matrix_encoded_width(
            <#ty as ::varlit::__core::VarlitEncode>::WIRE_TYPE
        ))
    });
    quote! {
        {
            const fn __varlit_matrix_encoded_width(wire: ::varlit::__core::WireType) -> u64 {
                match wire {
                    ::varlit::__core::WireType::Bool
                    | ::varlit::__core::WireType::U8
                    | ::varlit::__core::WireType::I8 => 1,
                    ::varlit::__core::WireType::U16 | ::varlit::__core::WireType::I16 => 2,
                    ::varlit::__core::WireType::U32
                    | ::varlit::__core::WireType::I32
                    | ::varlit::__core::WireType::F32 => 4,
                    ::varlit::__core::WireType::U64
                    | ::varlit::__core::WireType::I64
                    | ::varlit::__core::WireType::F64 => 8,
                    ::varlit::__core::WireType::U128 | ::varlit::__core::WireType::I128 => 16,
                    _ => panic!(
                        "matrix fields must have a width fixed by their type; this codec does not"
                    ),
                }
            }
            0u64 #( + #terms )*
        }
    }
}

pub(super) fn matrix_dimension_matches_key(dim: &Ident, key: &Ident) -> bool {
    matrix_storage_dimension_name_from_str(key.to_string().as_str(), &[dim.to_string()]).is_some()
}

pub(super) fn matrix_storage_dimension_name(key: &Ident, dims: &[MatrixDim]) -> Option<String> {
    let names = dims
        .iter()
        .map(|dim| dim.name.to_string())
        .collect::<Vec<_>>();
    matrix_storage_dimension_name_from_str(&key.to_string(), &names)
}

pub(super) fn matrix_storage_dimension_name_from_str(key: &str, dims: &[String]) -> Option<String> {
    let candidates = [
        key.to_string(),
        format!("n_{key}"),
        format!("n_{key}s"),
        if key == "ch" {
            "n_channels".to_string()
        } else {
            String::new()
        },
    ];
    candidates
        .into_iter()
        .filter(|candidate| !candidate.is_empty())
        .find(|candidate| dims.iter().any(|dim| dim == candidate))
}

pub(super) fn validate_ident_list(label: &str, values: &[Ident]) -> Result<()> {
    for (index, value) in values.iter().enumerate() {
        if values[(index + 1)..].iter().any(|other| other == value) {
            return Err(syn::Error::new_spanned(
                value,
                format!("duplicate {label} entry"),
            ));
        }
    }
    Ok(())
}

pub(super) fn parse_variable_compression_choice(
    input: ParseStream<'_>,
) -> Result<VariableCompressionChoice> {
    let algorithm: Ident = input.parse()?;
    let algorithm = match algorithm.to_string().as_str() {
        "zstd" => CompressionAlgorithmChoice::Zstd,
        _ => return Err(syn::Error::new_spanned(algorithm, "expected zstd")),
    };
    let mut level = CompressionLevelChoice::Default;
    let mut header = CompressionHeaderChoice::RecordExplicit;
    let mut min_len = 0u64;
    let mut only_if_smaller = true;
    let mut max_len = 64 * 1024 * 1024;

    while !input.is_empty() {
        input.parse::<Token![,]>()?;
        if input.is_empty() {
            break;
        }
        let key: Ident = input.parse()?;
        input.parse::<Token![=]>()?;
        match key.to_string().as_str() {
            "level" => {
                level = if input.peek(LitInt) {
                    let value: LitInt = input.parse()?;
                    CompressionLevelChoice::Exact(value.base10_parse::<i32>()?)
                } else {
                    let value: Ident = input.parse()?;
                    match value.to_string().as_str() {
                        "fast" => CompressionLevelChoice::Fast,
                        "default" => CompressionLevelChoice::Default,
                        "best" => CompressionLevelChoice::Best,
                        _ => {
                            return Err(syn::Error::new_spanned(
                                value,
                                "expected fast, default, best, or an integer level",
                            ));
                        }
                    }
                };
            }
            "header" => {
                let value: Ident = input.parse()?;
                header = match value.to_string().as_str() {
                    "record_explicit" => CompressionHeaderChoice::RecordExplicit,
                    "file_explicit" => CompressionHeaderChoice::FileExplicit,
                    "format_contract" => CompressionHeaderChoice::FormatContract,
                    _ => {
                        return Err(syn::Error::new_spanned(
                            value,
                            "expected record_explicit, file_explicit, or format_contract",
                        ));
                    }
                };
            }
            "min_len" => {
                let value: LitInt = input.parse()?;
                min_len = value.base10_parse::<u64>()?;
            }
            "only_if_smaller" => {
                let value: LitBool = input.parse()?;
                only_if_smaller = value.value;
            }
            "max_len" => {
                let value: LitInt = input.parse()?;
                max_len = value.base10_parse::<u64>()?;
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    key,
                    "expected level, header, min_len, only_if_smaller, or max_len",
                ));
            }
        }
    }

    Ok(VariableCompressionChoice {
        algorithm,
        level,
        header,
        min_len,
        only_if_smaller,
        max_len,
    })
}

/// `in_place` or `in_place(free_space = N%, change_budget = B)`, each option
/// at most once and in any order: N from 1 to 5 (5 when not given), B from
/// 1 MiB to 1 TiB (the default when not given).
pub(super) fn parse_keyed_storage(input: ParseStream<'_>) -> Result<KeyedStorageChoice> {
    let kind: Ident = input.parse()?;
    if kind != "in_place" {
        return Err(syn::Error::new_spanned(
            kind,
            "expected in_place: keyed blocks stored once per key and updated in place",
        ));
    }
    let mut free_space = None;
    let mut change_budget = None;
    if input.peek(syn::token::Paren) {
        let inner;
        parenthesized!(inner in input);
        while !inner.is_empty() {
            let name: Ident = inner.parse()?;
            inner.parse::<Token![=]>()?;
            if name == "free_space" {
                if free_space.is_some() {
                    return Err(syn::Error::new_spanned(name, "duplicate free_space"));
                }
                let value: LitInt = inner.parse()?;
                inner.parse::<Token![%]>()?;
                let percent = value.base10_parse::<u16>()?;
                if !(1..=5).contains(&percent) {
                    return Err(syn::Error::new_spanned(
                        value,
                        "free_space must be 1% to 5%",
                    ));
                }
                free_space = Some(percent);
            } else if name == "change_budget" {
                if change_budget.is_some() {
                    return Err(syn::Error::new_spanned(name, "duplicate change_budget"));
                }
                let value: LitInt = inner.parse()?;
                let bytes = value.base10_parse::<u64>()?;
                if !(1 << 20..=1 << 40).contains(&bytes) {
                    return Err(syn::Error::new_spanned(
                        value,
                        "change_budget must be 1 MiB to 1 TiB (1_048_576 to 1_099_511_627_776 bytes)",
                    ));
                }
                change_budget = Some(value);
            } else {
                return Err(syn::Error::new_spanned(
                    name,
                    "expected free_space = N% or change_budget = BYTES",
                ));
            }
            if inner.is_empty() {
                break;
            }
            inner.parse::<Token![,]>()?;
        }
    }
    Ok(KeyedStorageChoice {
        free_space: free_space.unwrap_or(5),
        change_budget,
    })
}
