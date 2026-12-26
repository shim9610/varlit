#![forbid(unsafe_code)]
use proc_macro::TokenStream;
use proc_macro2::{Group, Span, TokenStream as TokenStream2, TokenTree};
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{
    Data, DeriveInput, Fields, Ident, LitBool, LitByteStr, LitInt, LitStr, Result, Token, Type,
    Visibility, braced, bracketed, parenthesized, parse_macro_input,
};

mod finite_key;

/// Derives [`VarlitBlock`] — and the codec impls it needs — for one stored
/// record type.
///
/// Re-exported by the `varlit` facade as `varlit::VarlitBlock`; depend on `varlit`,
/// not on this crate directly.
///
/// # Attributes
///
/// The block itself is configured with `#[varlit(...)]` on the struct:
///
/// | Key | Meaning |
/// | --- | --- |
/// | `id = <u32>` | block id, below `0xFFFF_FF00` (ids at or above that are reserved for internal records) |
/// | `version = <u16>` | block version, non-zero; defaults to `1` |
/// | `kind = "fixed" \| "variable" \| "matrix"` | encoding shape; defaults to `fixed` |
/// | `key = "<field>, .."` | marks the block keyed and names the key fields |
/// | `endian = "little" \| "big"` | per-block byte-order override; otherwise the format's byte order applies |
/// | `durability = "immediate" \| "deferred"` | append/delete durability boundary; defaults to deferred |
/// | `immediate_if = "path::predicate"` | pure `fn(&Self) -> bool` condition on appended values |
/// | `hash_chain = "on" \| "off"` | whether the format's hash chain covers this block's records; defaults to `on`, and a format without `hash_chain` ignores it |
/// | `log_region = "own" \| "shared"` | whether the block's records go into a log region of their own; defaults to `shared`. `FormatSpec::validate` refuses `own` on a keyed or matrix block, on more than seven blocks, and in a format whose log is not a region |
/// | `crate = <path>` | path to the `varlit` facade; defaults to `::varlit` (see below) |
///
/// Each key may be given once. The values also have the bare spellings an
/// inline block of `varlit_format!` uses: `kind = variable`, `key = [id]`,
/// `endian = big`, `durability = immediate`, `immediate_if = path::predicate`.
/// An inline block takes these same settings, with the same checks; see "The
/// same declarations inline and derived" in `docs/format-author-guide.md`.
///
/// Fields of a `variable` block take `#[varlit(field_id = <u32>)]`, which is the
/// wire identity that lets readers skip unknown fields, and
/// `#[varlit(default)]`, which fills a field missing from a record with its
/// `Default`. A field id is non-zero and unique in its block; a field without
/// one takes its position, counted from 1. `fixed` blocks are positional.
///
/// # Facade path
///
/// Generated code names the facade as `::varlit::…`. A crate that depends on
/// `varlit` under another name (`vv = { package = "varlit", … }`) or reaches it
/// through a re-export declares the path once per block with
/// `#[varlit(crate = vv)]` (any path: `::vv`, `crate::deps::varlit`, …). The
/// value is a path, not a string. Alternatively, `extern crate vv as varlit;`
/// at the crate root makes the default `::varlit` resolve.
///
/// ```no_run
/// #[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
/// #[varlit(id = 2, version = 1, kind = "variable", key = "id")]
/// struct User {
///     #[varlit(field_id = 1)]
///     id: u64,
///     #[varlit(field_id = 2)]
///     name: String,
/// }
/// ```
///
/// # Generated schema fingerprint
///
/// The derive computes `VarlitBlock::SCHEMA_FINGERPRINT` deterministically
/// (FNV-1a 64 over the canonical schema: id, version, kind, endian, keyedness,
/// ordered field name/type identities, and each field's resolved codec
/// `SCHEMA_ID`). A manual block that mirrors a derived one must reuse that
/// block's fingerprint constant.
///
/// # Field codec identity
///
/// Every field type must declare a **non-zero** `VarlitEncode::SCHEMA_ID` and
/// `VarlitDecode::SCHEMA_ID`. A field whose codec leaves the trait default `0`
/// fails to compile with a message naming the field. Wrapping the codec in
/// `Option`, `Vec`, an array, a map, or a tuple does not satisfy the rule:
/// container identities fold their elements, so a missing element identity
/// propagates outward. Every built-in codec — including `ChunkedBytes` and
/// `PackedBitmap` — declares one. See `docs/custom-codec-guide.md`.
///
/// # Matrix blocks
///
/// `kind = "matrix"` additionally requires every field to have a width fixed by
/// its type, because a matrix slot needs a compile-time stride. Scalars and
/// fixed arrays of them qualify; anything that owns heap storage does not, and
/// is rejected during const evaluation of the generated `SLOT_STRIDE`.
///
/// [`VarlitBlock`]: https://docs.rs/varlit/latest/varlit/trait.VarlitBlock.html
#[proc_macro_derive(VarlitBlock, attributes(varlit))]
pub fn derive_varlit_block(input: TokenStream) -> TokenStream {
    match expand_varlit_block(parse_macro_input!(input as DeriveInput)) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// Declares a whole binary format: its header identity, resource limits,
/// policies, block set, and a typed API generated from them.
///
/// Re-exported by the `varlit` facade as `varlit::varlit_format!`; depend on
/// `varlit`, not on this crate directly. This is the format-first entry point —
/// the declaration is the single source of truth for the on-disk contract and
/// for the Rust API that reads and writes it.
///
/// ```no_run
/// varlit::varlit_format! {
///     pub format AppFormat {
///         magic: b"APPF";
///         version: 1;
///         limits {
///             file_len: 8_589_934_592;
///             records: 4_000_000;
///             index_bytes: 536_870_912;
///             scan_bytes: 8_589_934_592;
///             record_payload: 67_108_864;
///             logical_payload: 268_435_456;
///             materialized_bytes: 1_073_741_824;
///             segments: 4_000_000;
///             mmap: 8_589_934_592;
/// }
///         endian: little;
///         schema_hash: computed;
///         extension: "appf";
///         blocks {
///             fixed Point(id = 1, version = 1) { x: u32, y: u32 }
///             variable User(id = 2, version = 1, key = [id]) { id: u64, name: String }
/// }
/// }
/// }
///
/// # fn main() {
/// let spec = AppFormat::spec();
/// assert_eq!(spec.magic(), *b"APPF");
/// # }
/// ```
///
/// # Sections
///
/// | Section | Meaning |
/// | --- | --- |
/// | `magic`, `version`, `extension` | file header identity |
/// | `limits { … }` | the resource ceilings every read is checked against |
/// | `endian` | format byte order; a block may override it |
/// | `schema_hash` | `computed` (derived from the declaration) or a pinned literal |
/// | `index`, `commit`, `manifest`, `integrity`, `compression` | policies |
/// | `keyed_storage` | keep keyed blocks once per key in an in-file B-tree, updated in place; a keyed block opts out with `keyed_storage = log` |
/// | `log_storage` | undeclared (the default): a new file keeps its log in a shared region published through the write-ahead ring where the format can hold one (log blocks, `schema_hash: computed`, no policy a region refuses; a log-only format, with no matrix blocks or `keyed_storage`, gets a minimal ring of its own when its record limit fits in it), and in the append log otherwise; an existing file opens in the form it was written in. `linear`: every new file keeps the append log. `region`: always a region, and the format is refused where one cannot hold. A file whose log is a region keeps its log records there, and `sync` publishes them together with matrix and keyed changes; the policies and calls a region does not hold are refused (`docs/design/log-as-matrix.md`) |
/// | `hash_chain` | `sha256`, `hmac_sha256` (both need the `hash-chain` cargo feature) or `custom(N)` with `N` from 128 to 255 (a caller-supplied `ChainHash`): fold every log record into a running hash and keep the head, so a reader can prove the log was not changed (`docs/design/log-hash-chain.md`). Needs `schema_hash: computed`, and `commit: transaction_marker` or a log region (declared, or the one a new file gets by default); a block opts out with `hash_chain = off`, and the calls that rewrite history are refused |
/// | `device_flush` | whether durable syncs flush the drive cache (`full`, the default) or stop at the OS (`os`); runtime policy, not stored in the file |
/// | `dims`, `commit: cell_bitmap`, `aux` | tiled-matrix declarations |
/// | `layout { … }` | custom physical layout, for non-Varlit-native byte shapes |
/// | `blocks { … }` | `fixed` / `variable` / `matrix` block declarations, with the block and field settings of `#[derive(VarlitBlock)]` |
/// | `crate` | path to the `varlit` facade (`crate: vv;`); defaults to `::varlit` |
///
/// # What is generated
///
/// A `FormatSpec` constructor (`AppFormat::spec()`), one block type per
/// declaration with its `VarlitBlock` impl, typed reader/writer handles
/// (`AppFormat::open_reader`, `create_writer_with_dims`, …), and per-block
/// accessors: `push_point`, `points()`, `delete_user`, and for matrix blocks
/// `write_cell`/`commit_cell`/`cell`/`cell_status` plus a key struct such as
/// `CellKey { scan, ch }`.
///
/// Generated code refers to the facade as `::varlit::…`. A crate that depends
/// on `varlit` under another name (`vv = { package = "varlit", … }`) or reaches
/// it through a re-export declares the path with the `crate: vv;` setting,
/// which also applies to the blocks the format declares inline. The value is
/// a path (`vv`, `::vv`, `crate::deps::varlit`), not a string. Alternatively,
/// `extern crate vv as varlit;` at the crate root makes the default resolve.
///
/// See `docs/spec.md` ("Macro Contract") for the normative grammar and
/// `docs/format-author-guide.md` for a clause-by-clause walkthrough of it.
#[proc_macro]
pub fn varlit_format(input: TokenStream) -> TokenStream {
    match syn::parse::<FormatInput>(input) {
        Ok(input) => {
            let facade = input.crate_path.clone();
            rebrand_facade(expand_format(input), facade.as_ref()).into()
        }
        Err(error) => error.to_compile_error().into(),
    }
}

/// Parses the value of the `crate` setting: a path to the `varlit` facade,
/// such as `vv`, `::vv` or `crate::deps::varlit`.
///
/// Only the path form is accepted. A string (`crate = "vv"`) and paths with
/// generic arguments are refused with a message that names the expected form.
fn parse_facade_path(input: ParseStream<'_>) -> Result<syn::Path> {
    const EXPECTED: &str =
        "expected a path to the varlit facade, such as `vv`, `::vv` or `crate::deps::varlit`";
    if input.peek(LitStr) {
        return Err(input.error(format!("{EXPECTED}; the string form is not supported")));
    }
    syn::Path::parse_mod_style(input).map_err(|error| syn::Error::new(error.span(), EXPECTED))
}

/// Rewrites path-leading `::varlit` in generated tokens to the facade path
/// the caller declared with `crate = …`. No-op when none was declared, so the
/// generated code names the facade as `::varlit`.
fn rebrand_facade(tokens: TokenStream2, facade: Option<&syn::Path>) -> TokenStream2 {
    match facade {
        Some(path) => rebrand_facade_tokens(tokens, &quote!(#path)),
        None => tokens,
    }
}

/// Whether `ident` can be a path segment immediately preceding a `::`
/// separator, i.e. whether `ident::…` continues a path rather than beginning
/// an absolute one. Path-prefix keywords (`crate`, `super`, `self`, `Self`)
/// and every non-keyword ident qualify; other keywords (`impl`, `as`, `dyn`,
/// `for`, …) cannot precede a path segment, so a `::` after them is
/// path-leading.
fn ident_can_end_path_prefix(ident: &Ident) -> bool {
    let name = ident.to_string();
    matches!(name.as_str(), "crate" | "super" | "self" | "Self")
        || !matches!(
            name.as_str(),
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "static"
                | "struct"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        )
}

/// Replaces every absolute path root `::varlit` with the `facade` path
/// tokens, recursing into groups. The leading `::` goes with it, so a
/// relative facade path (`vv`, `crate::deps::varlit`) stays relative and an
/// absolute one (`::vv`) brings its own.
///
/// Only generated code produces absolute `::varlit` paths: a user crate that
/// declares another facade path normally cannot name `::varlit` in the field
/// types or attributes the macros embed, and where it can, `::varlit` is the
/// same crate the declared path names.
/// Idents preceded by a path prefix (`crate::varlit`, `<T as Tr>::varlit`) or
/// with no leading `::` (`self.varlit`) are left alone.
///
/// A leading `::` is recognized in two shapes:
/// - a 2-colon run whose first colon does not follow a path prefix
///   (statement/expression position: `= ::varlit::…`, `(::varlit::…)`), and
/// - the tail of a 3-or-more-colon run: Rust has no `:::` token, so a run of
///   three or more colons is always a lone `:` (type ascription, struct
///   field, trait bound, …) followed by an absolute-path `::` — the pervasive
///   generated shape `IDENT: ::varlit::__core::…`. `run_is_leading` is latched
///   at the run's first colon (the ascription colon, which follows an ident),
///   so this shape must be accepted by run length rather than by the latch.
fn rebrand_facade_tokens(tokens: TokenStream2, facade: &TokenStream2) -> TokenStream2 {
    let mut output: Vec<TokenTree> = Vec::new();
    // Consecutive `:` puncts seen immediately before the current token, and
    // whether that colon run begins a path rather than continuing one.
    let mut colon_run = 0usize;
    let mut run_is_leading = false;
    // Whether the previous non-colon token can end a path prefix (an ident
    // or the closing `>` of a qualified path).
    let mut prev_ends_path = false;
    // Char of the immediately preceding punct token, to tell the `>` of a
    // qualified path apart from the second half of `->` / `=>`.
    let mut prev_punct: Option<char> = None;
    for tree in tokens {
        match tree {
            TokenTree::Punct(punct) if punct.as_char() == ':' => {
                if colon_run == 0 {
                    run_is_leading = !prev_ends_path;
                }
                colon_run += 1;
                prev_punct = Some(':');
                output.push(TokenTree::Punct(punct));
            }
            TokenTree::Ident(ident) => {
                prev_ends_path = ident_can_end_path_prefix(&ident);
                if colon_run >= 2 && (run_is_leading || colon_run >= 3) && ident == "varlit" {
                    // Drop the `::` that rooted `varlit`; the facade path
                    // carries its own root, if it has one.
                    output.truncate(output.len() - 2);
                    output.extend(facade.clone());
                } else {
                    output.push(TokenTree::Ident(ident));
                }
                colon_run = 0;
                prev_punct = None;
            }
            TokenTree::Group(group) => {
                let rebranded = rebrand_facade_tokens(group.stream(), facade);
                let mut rebuilt = Group::new(group.delimiter(), rebranded);
                rebuilt.set_span(group.span());
                output.push(TokenTree::Group(rebuilt));
                colon_run = 0;
                prev_ends_path = false;
                prev_punct = None;
            }
            TokenTree::Punct(punct) => {
                let char = punct.as_char();
                prev_ends_path = char == '>' && !matches!(prev_punct, Some('-') | Some('='));
                prev_punct = Some(char);
                colon_run = 0;
                output.push(TokenTree::Punct(punct));
            }
            literal @ TokenTree::Literal(_) => {
                colon_run = 0;
                prev_ends_path = false;
                prev_punct = None;
                output.push(literal);
            }
        }
    }
    output.into_iter().collect()
}

fn parse_key_fields(value: &LitStr) -> Result<Vec<Ident>> {
    let raw = value.value();
    if raw.trim().is_empty() {
        return Err(syn::Error::new(
            value.span(),
            "varlit key must name at least one field",
        ));
    }
    let mut fields = Vec::new();
    for part in raw.split(',') {
        let name = part.trim();
        if name.is_empty() {
            return Err(syn::Error::new(
                value.span(),
                "varlit key contains an empty field name",
            ));
        }
        let mut ident = syn::parse_str::<Ident>(name).map_err(|_| {
            syn::Error::new(
                value.span(),
                format!("invalid varlit key field {name:?}; expected a Rust identifier"),
            )
        })?;
        // Re-span in place rather than rebuilding through `Ident::new`, which
        // panics on a raw identifier ("r#type" is not a valid identifier).
        // `set_span` preserves the raw flag and emits a bit-identical token for
        // an ordinary identifier.
        ident.set_span(value.span());
        fields.push(ident);
    }
    Ok(fields)
}

struct FieldDescriptor {
    name: Ident,
    ty: Type,
    field_id: u32,
    default: bool,
}

include!("tests.rs");

#[path = "modules/block_decl.rs"]
mod block_decl;
use block_decl::*;

#[path = "modules/block_derive.rs"]
mod block_derive;
use block_derive::*;

#[path = "modules/format_parse.rs"]
mod format_parse;
use format_parse::*;

#[path = "modules/format_emit.rs"]
mod format_emit;
use format_emit::*;
