//! Block and field declarations shared by `varlit_format!` inline blocks and
//! `#[derive(VarlitBlock)]`.
//!
//! Both macros read a setting's value through the parser here, so a setting
//! has one set of accepted spellings and one validation wherever a block can
//! be declared. Each value has a bare spelling (`durability = immediate`,
//! `key = [id]`) and a string spelling (`durability = "immediate"`,
//! `key = "id"`); the string form is the one the derive accepted first.
use super::*;

/// A block's `endian = ...` override.
#[derive(Clone, Copy)]
pub(super) enum EndianDecl {
    Little,
    Big,
}

impl EndianDecl {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Little => "little",
            Self::Big => "big",
        }
    }
}

/// The kind a derive names with `kind = ...`; an inline block names it with
/// its leading keyword.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KindDecl {
    Fixed,
    Variable,
    Matrix,
}

impl KindDecl {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Variable => "variable",
            Self::Matrix => "matrix",
        }
    }
}

/// A keyed block's `keyed_storage = ...` placement.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyedPlacementDecl {
    InPlace,
    Log,
}

impl KeyedPlacementDecl {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::InPlace => "in_place",
            Self::Log => "log",
        }
    }
}

/// Records one block setting and refuses a second declaration of it.
pub(super) fn note_block_setting(
    seen: &mut Vec<&'static str>,
    name: &'static str,
    at: &impl quote::ToTokens,
) -> Result<()> {
    if seen.contains(&name) {
        return Err(syn::Error::new_spanned(at, format!("duplicate {name}")));
    }
    seen.push(name);
    Ok(())
}

/// `little` / `big`, bare or as a string.
pub(super) fn parse_endian_decl(input: ParseStream<'_>) -> Result<EndianDecl> {
    if input.peek(LitStr) {
        let value: LitStr = input.parse()?;
        return match value.value().as_str() {
            "little" => Ok(EndianDecl::Little),
            "big" => Ok(EndianDecl::Big),
            other => Err(syn::Error::new_spanned(
                &value,
                format!("unsupported endian {other:?}; use \"little\" or \"big\""),
            )),
        };
    }
    let value: Ident = input.parse()?;
    match value.to_string().as_str() {
        "little" => Ok(EndianDecl::Little),
        "big" => Ok(EndianDecl::Big),
        _ => Err(syn::Error::new_spanned(value, "expected little or big")),
    }
}

/// `fixed` / `variable` / `matrix`, bare or as a string.
pub(super) fn parse_kind_decl(input: ParseStream<'_>) -> Result<KindDecl> {
    if input.peek(LitStr) {
        let value: LitStr = input.parse()?;
        return match value.value().as_str() {
            "fixed" => Ok(KindDecl::Fixed),
            "variable" => Ok(KindDecl::Variable),
            "matrix" => Ok(KindDecl::Matrix),
            other => Err(syn::Error::new_spanned(
                &value,
                format!(
                    "unsupported varlit kind {other:?}; use \"fixed\", \"variable\", or \"matrix\""
                ),
            )),
        };
    }
    let value: Ident = input.parse()?;
    match value.to_string().as_str() {
        "fixed" => Ok(KindDecl::Fixed),
        "variable" => Ok(KindDecl::Variable),
        "matrix" => Ok(KindDecl::Matrix),
        _ => Err(syn::Error::new_spanned(
            value,
            "expected fixed, variable, or matrix",
        )),
    }
}

/// `immediate` / `deferred`, bare or as a string; `true` for `immediate`.
pub(super) fn parse_durability_decl(input: ParseStream<'_>) -> Result<bool> {
    let (name, span) = if input.peek(LitStr) {
        let value: LitStr = input.parse()?;
        (value.value(), value.span())
    } else {
        let value: Ident = input.parse()?;
        (value.to_string(), value.span())
    };
    match name.as_str() {
        "immediate" => Ok(true),
        "deferred" => Ok(false),
        _ => Err(syn::Error::new(span, "expected immediate or deferred")),
    }
}

/// `in_place` / `log`, bare or as a string.
pub(super) fn parse_keyed_placement_decl(input: ParseStream<'_>) -> Result<KeyedPlacementDecl> {
    let (name, span) = if input.peek(LitStr) {
        let value: LitStr = input.parse()?;
        (value.value(), value.span())
    } else {
        let value: Ident = input.parse()?;
        (value.to_string(), value.span())
    };
    match name.as_str() {
        "in_place" => Ok(KeyedPlacementDecl::InPlace),
        "log" => Ok(KeyedPlacementDecl::Log),
        _ => Err(syn::Error::new(span, "expected in_place or log")),
    }
}

/// `on` / `off`, bare or as a string: whether a format's hash chain covers
/// the block's records.
pub(super) fn parse_hash_chain_member_decl(input: ParseStream<'_>) -> Result<bool> {
    let (name, span) = if input.peek(LitStr) {
        let value: LitStr = input.parse()?;
        (value.value(), value.span())
    } else {
        let value: Ident = input.parse()?;
        (value.to_string(), value.span())
    };
    match name.as_str() {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(syn::Error::new(span, "expected on or off")),
    }
}

/// `own` / `shared`, bare or as a string: whether the block's records go into
/// a log region of their own. `true` for `own`.
pub(super) fn parse_log_region_decl(input: ParseStream<'_>) -> Result<bool> {
    let (name, span) = if input.peek(LitStr) {
        let value: LitStr = input.parse()?;
        (value.value(), value.span())
    } else {
        let value: Ident = input.parse()?;
        (value.to_string(), value.span())
    };
    match name.as_str() {
        "own" => Ok(true),
        "shared" => Ok(false),
        _ => Err(syn::Error::new(span, "expected own or shared")),
    }
}

/// The message for a `keyed_storage` placement on a block without a key.
pub(super) const KEYED_PLACEMENT_NEEDS_KEY: &str =
    "keyed_storage places a keyed block; this block declares no key";

/// The predicate of `immediate_if = ...`: a path, bare or inside a string.
pub(super) fn parse_immediate_if_decl(input: ParseStream<'_>) -> Result<syn::Path> {
    if input.peek(LitStr) {
        let value: LitStr = input.parse()?;
        return value.parse();
    }
    input.parse()
}

/// The fields of `key = ...`: `[a, b]`, or the string `"a, b"`.
///
/// `at` is what an empty list is reported against (the setting's name).
pub(super) fn parse_key_decl(
    input: ParseStream<'_>,
    at: &impl quote::ToTokens,
) -> Result<Vec<Ident>> {
    if input.peek(LitStr) {
        let value: LitStr = input.parse()?;
        return parse_key_fields(&value);
    }
    let inner;
    bracketed!(inner in input);
    let parsed = Punctuated::<Ident, Token![,]>::parse_terminated(&inner)?;
    if parsed.is_empty() {
        return Err(syn::Error::new_spanned(at, "key list must not be empty"));
    }
    Ok(parsed.into_iter().collect())
}

/// The `#[varlit(...)]` settings of one field.
#[derive(Default)]
pub(super) struct FieldDecl {
    pub(super) field_id: Option<u32>,
    pub(super) default: bool,
}

/// Reads one `#[varlit(...)]` field attribute into `decl`.
pub(super) fn parse_field_attr(attr: &syn::Attribute, decl: &mut FieldDecl) -> Result<()> {
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("field_id") {
            if decl.field_id.is_some() {
                return Err(meta.error("duplicate field_id"));
            }
            let value: LitInt = meta.value()?.parse()?;
            decl.field_id = Some(value.base10_parse::<u32>()?);
            Ok(())
        } else if meta.path.is_ident("default") {
            if decl.default {
                return Err(meta.error("duplicate default"));
            }
            decl.default = true;
            Ok(())
        } else {
            Err(meta.error("unsupported varlit field attribute"))
        }
    })
}

/// Field ids are non-zero and unique within a block.
pub(super) fn check_field_ids<'a>(
    fields: impl Iterator<Item = (&'a Ident, u32)> + Clone,
) -> Result<()> {
    for (index, (name, field_id)) in fields.clone().enumerate() {
        if field_id == 0 {
            return Err(syn::Error::new_spanned(
                name,
                "varlit field_id must be non-zero",
            ));
        }
        if fields
            .clone()
            .skip(index + 1)
            .any(|(_, other)| other == field_id)
        {
            return Err(syn::Error::new_spanned(name, "duplicate varlit field_id"));
        }
    }
    Ok(())
}

/// Key fields are named once each.
pub(super) fn check_key_fields(key_fields: &[Ident], duplicate: &str) -> Result<()> {
    for (index, key) in key_fields.iter().enumerate() {
        if key_fields[(index + 1)..].iter().any(|other| other == key) {
            return Err(syn::Error::new_spanned(key, duplicate));
        }
    }
    Ok(())
}

/// A block version is non-zero: `FormatSpec` validation refuses zero, so a
/// block declared with it could never be registered.
pub(super) fn parse_version_decl(input: ParseStream<'_>) -> Result<u16> {
    let value: LitInt = input.parse()?;
    let version = value.base10_parse::<u16>()?;
    if version == 0 {
        return Err(syn::Error::new_spanned(
            value,
            "block version must be non-zero",
        ));
    }
    Ok(version)
}
