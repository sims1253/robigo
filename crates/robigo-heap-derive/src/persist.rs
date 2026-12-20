//! `#[derive(Persist)]` for `robigo_heap::Persist` (G6 start image, stage 2:
//! `docs/namespace-snapshot.md`, "The design"): generates `persist_encode`,
//! `persist_decode`, and `persist_diff` so every field of `Isolate`, `Roots`,
//! and every persisted extension is explicitly accounted for at compile time.
//!
//! Field attributes:
//! - (none): field type implements `::robigo_heap::Persist`.
//! - `#[persist(rebuild = "expr")]`: skipped during encode and diff; on decode
//!   the expression `expr` is evaluated (with `dec` not required, e.g.
//!   `"Default::default()"` or `"rebuild_foo()"`).
//! - `#[persist(skip = "reason")]`: skipped during encode and diff; on decode
//!   uses `::core::default::Default::default()` (the field type must implement
//!   `Default`). A non-empty reason is required.
//! - `#[persist(with = "path")]`: delegates to `path::encode(field, enc)`,
//!   `path::decode(dec)`, and `path::diff(a, b, cmp)`.

use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Expr, Fields, LitStr, Path, parse_quote};

enum FieldMode {
    Normal,
    Rebuild(Expr),
    Skip,
    With(Path),
}

pub(crate) fn expand(mut input: DeriveInput) -> syn::Result<TokenStream> {
    if let Some(lt) = input.generics.lifetimes().next() {
        return Err(syn::Error::new(
            lt.span(),
            "Persist cannot be derived for types with lifetime parameters: persisted state must own its data \
             (use `#[persist(with = \"...\")]` or `#[persist(rebuild = \"...\")]` on an owned wrapper)",
        ));
    }
    let krate = container_crate(&input.attrs)?;
    let enc = Ident::new("__robigo_enc", Span::mixed_site());
    let dec = Ident::new("__robigo_dec", Span::mixed_site());
    let cmp = Ident::new("__robigo_cmp", Span::mixed_site());

    let (encode_body, decode_body, diff_body) = match &input.data {
        Data::Struct(s) => {
            let enc_ts = gen_encode_fields(&s.fields, &enc, &krate)?;
            let dec_ts = gen_decode_fields(&s.fields, &dec, &krate)?;
            let diff_ts = gen_diff_fields(&s.fields, &cmp, &krate)?;
            (enc_ts, dec_ts, diff_ts)
        }
        Data::Enum(e) => {
            if e.variants.is_empty() {
                (
                    quote! { match *self {} },
                    quote! { ::core::result::Result::Err(#krate::PersistError::InvalidTag { what: "empty enum", got: 0 }) },
                    quote! { match *self {} },
                )
            } else {
                let mut enc_arms = Vec::new();
                let mut dec_arms = Vec::new();
                let mut diff_arms = Vec::new();
                let mut name_arms = Vec::new();
                let mut seen_tags = std::collections::HashMap::<u32, String>::new();
                let type_name = input.ident.to_string();
                for var in &e.variants {
                    no_persist_attribute(&var.attrs, "an enum variant")?;
                    let vident = &var.ident;
                    let tag_u32 = enum_variant_tag(&type_name, var)?;
                    if let Some(prev) = seen_tags.insert(tag_u32, vident.to_string()) {
                        return Err(syn::Error::new(
                            vident.span(),
                            format!(
                                "Persist enum tag hash collision (0x{tag_u32:08x}) between variants `{prev}` and `{vident}` of `{type_name}`"
                            ),
                        ));
                    }
                    let (pat_enc, calls_enc) = destructure_encode(&var.fields, &enc, &krate)?;
                    enc_arms.push(quote! {
                        Self::#vident #pat_enc => {
                            #enc.write_u32(#tag_u32);
                            #calls_enc
                        }
                    });
                    let dec_ctor = gen_decode_ctor(&var.fields, &dec, quote! { Self::#vident }, &krate)?;
                    dec_arms.push(quote! {
                        #tag_u32 => ::core::result::Result::Ok(#dec_ctor),
                    });
                    let (pat_a, pat_b, calls_diff) = destructure_diff(&var.fields, &cmp, &vident.to_string(), &krate)?;
                    diff_arms.push(quote! {
                        (Self::#vident #pat_a, Self::#vident #pat_b) => { #calls_diff }
                    });
                    let wild = match &var.fields {
                        Fields::Named(_) => quote! { { .. } },
                        Fields::Unnamed(_) => quote! { (..) },
                        Fields::Unit => quote! {},
                    };
                    name_arms.push(quote! { Self::#vident #wild => ::core::stringify!(#vident), });
                }
                let enc_ts = quote! { match self { #(#enc_arms)* } };
                let dec_ts = quote! {
                    match #dec.read_u32()? {
                        #(#dec_arms)*
                        tag => ::core::result::Result::Err(
                            #krate::PersistError::InvalidTag { what: #type_name, got: tag },
                        ),
                    }
                };
                let diff_ts = if e.variants.len() > 1 {
                    quote! {
                        match (self, other) {
                            #(#diff_arms)*
                            _ => {
                                let __robigo_vname = |v: &Self| -> &'static str {
                                    match v { #(#name_arms)* }
                                };
                                #cmp.record_diff(::std::format!(
                                    "enum variants differ ({}): {} vs {}",
                                    #type_name,
                                    __robigo_vname(self),
                                    __robigo_vname(other),
                                ));
                            }
                        }
                    }
                } else {
                    quote! { match (self, other) { #(#diff_arms)* } }
                };
                (enc_ts, dec_ts, diff_ts)
            }
        }
        Data::Union(u) => {
            return Err(syn::Error::new(
                u.union_token.span(),
                "Persist cannot be derived for a union: which field holds a value is not known",
            ));
        }
    };

    for p in input.generics.type_params_mut() {
        p.bounds.push(parse_quote!(#krate::Persist));
    }
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    Ok(quote! {
        impl #impl_generics #krate::Persist for #name #ty_generics #where_clause {
            #[cold]
            #[inline(never)]
            fn persist_encode(&self, #enc: &mut #krate::PersistEncoder) {
                let _ = &#enc;
                #encode_body
            }

            #[cold]
            #[inline(never)]
            fn persist_decode(#dec: &mut #krate::PersistDecoder<'_>) -> ::core::result::Result<Self, #krate::PersistError> {
                let _ = &#dec;
                #decode_body
            }

            #[cold]
            #[inline(never)]
            fn persist_diff(&self, other: &Self, #cmp: &mut #krate::PersistDiff) {
                let _ = (self, other, &#cmp);
                #diff_body
            }
        }
    })
}

/// Deterministic 32-bit FNV-1a wire tag for an enum variant, incorporating the
/// enum name, variant identifier, field shape/arity, field names, field types,
/// field persist modes, and any explicit discriminant expression so reordering,
/// renaming, or changing field types/names cannot silently alias stale
/// persisted images.
fn enum_variant_tag(type_name: &str, variant: &syn::Variant) -> syn::Result<u32> {
    let mut h: u32 = 0x811c_9dc5;
    let feed = |h: &mut u32, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u32::from(b);
            *h = h.wrapping_mul(0x0100_0193);
        }
    };
    feed(&mut h, type_name.as_bytes());
    feed(&mut h, b"::");
    feed(&mut h, variant.ident.to_string().as_bytes());
    feed(&mut h, b":");
    match &variant.fields {
        Fields::Named(n) => {
            feed(&mut h, format!("named:{}", n.named.len()).as_bytes());
            for f in &n.named {
                feed(&mut h, b";");
                if let Some(id) = &f.ident {
                    feed(&mut h, id.to_string().as_bytes());
                }
                feed(&mut h, b":");
                let ty = &f.ty;
                feed(&mut h, quote!(#ty).to_string().as_bytes());
                match field_mode(&f.attrs)? {
                    FieldMode::Normal => feed(&mut h, b"@n"),
                    FieldMode::With(p) => {
                        feed(&mut h, b"@w");
                        feed(&mut h, quote!(#p).to_string().as_bytes());
                    }
                    FieldMode::Rebuild(_) => feed(&mut h, b"@r"),
                    FieldMode::Skip => feed(&mut h, b"@s"),
                }
            }
        }
        Fields::Unnamed(u) => {
            feed(&mut h, format!("unnamed:{}", u.unnamed.len()).as_bytes());
            for f in &u.unnamed {
                feed(&mut h, b";");
                let ty = &f.ty;
                feed(&mut h, quote!(#ty).to_string().as_bytes());
                match field_mode(&f.attrs)? {
                    FieldMode::Normal => feed(&mut h, b"@n"),
                    FieldMode::With(p) => {
                        feed(&mut h, b"@w");
                        feed(&mut h, quote!(#p).to_string().as_bytes());
                    }
                    FieldMode::Rebuild(_) => feed(&mut h, b"@r"),
                    FieldMode::Skip => feed(&mut h, b"@s"),
                }
            }
        }
        Fields::Unit => {
            feed(&mut h, b"unit:0");
        }
    }
    if let Some((_, disc)) = &variant.discriminant {
        feed(&mut h, b"=");
        feed(&mut h, quote!(#disc).to_string().as_bytes());
    }
    Ok(h)
}

fn container_crate(attrs: &[syn::Attribute]) -> syn::Result<Path> {
    let mut krate: Option<Path> = None;
    for a in attrs {
        if !a.path().is_ident("persist") {
            continue;
        }
        a.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                if krate.is_some() {
                    return Err(meta.error("duplicate `crate` attribute"));
                }
                let s: LitStr = meta.value()?.parse()?;
                krate = Some(s.parse()?);
                Ok(())
            } else {
                Err(meta.error("only `#[persist(crate = \"...\")]` is allowed on a type; mark each field explicitly"))
            }
        })?;
    }
    Ok(krate.unwrap_or_else(|| parse_quote!(::robigo_heap)))
}

fn no_persist_attribute(attrs: &[syn::Attribute], what: &str) -> syn::Result<()> {
    match attrs.iter().find(|a| a.path().is_ident("persist")) {
        Some(a) => Err(syn::Error::new(
            a.span(),
            format!("`#[persist(...)]` goes on fields, not on {what}: mark each field explicitly"),
        )),
        None => Ok(()),
    }
}

fn field_mode(attrs: &[syn::Attribute]) -> syn::Result<FieldMode> {
    let mut mode: Option<FieldMode> = None;
    let mut reason_span: Option<Span> = None;
    for a in attrs {
        if !a.path().is_ident("persist") {
            continue;
        }
        match &a.meta {
            syn::Meta::Path(_) => {
                return Err(syn::Error::new(
                    a.span(),
                    "an empty `#[persist]` does nothing: write `#[persist(rebuild = \"expr\")]`, \
                     `#[persist(skip = \"reason\")]`, or `#[persist(with = \"mod\")]`",
                ));
            }
            syn::Meta::NameValue(_) => {
                return Err(syn::Error::new(
                    a.span(),
                    "`#[persist = ...]` is not valid: write `#[persist(rebuild = \"expr\")]`, \
                     `#[persist(skip = \"reason\")]`, or `#[persist(with = \"mod\")]`",
                ));
            }
            syn::Meta::List(_) => {}
        }
        let mut items = 0;
        a.parse_nested_meta(|meta| {
            items += 1;
            if meta.path.is_ident("rebuild") {
                if mode.is_some() {
                    return Err(meta.error("at most one of `rebuild`, `skip`, or `with` per field"));
                }
                let s: LitStr = meta.value()?.parse()?;
                if s.value().trim().is_empty() {
                    return Err(syn::Error::new(s.span(), "`rebuild` expression must not be empty"));
                }
                let expr: Expr = s.parse()?;
                mode = Some(FieldMode::Rebuild(expr));
                Ok(())
            } else if meta.path.is_ident("skip") {
                if mode.is_some() {
                    return Err(meta.error("at most one of `rebuild`, `skip`, or `with` per field"));
                }
                if meta.input.is_empty() || meta.input.peek(syn::Token![,]) {
                    return Err(meta.error(
                        "`#[persist(skip)]` needs its reason: `#[persist(skip = \"why this field is default-rebuilt\")]`",
                    ));
                }
                let reason: LitStr = meta.value()?.parse()?;
                if reason.value().trim().is_empty() {
                    return Err(syn::Error::new(reason.span(), "the reason for a skipped field must not be empty"));
                }
                mode = Some(FieldMode::Skip);
                Ok(())
            } else if meta.path.is_ident("with") {
                if mode.is_some() {
                    return Err(meta.error("at most one of `rebuild`, `skip`, or `with` per field"));
                }
                let s: LitStr = meta.value()?.parse()?;
                let path: Path = s.parse()?;
                mode = Some(FieldMode::With(path));
                Ok(())
            } else if meta.path.is_ident("reason") {
                // Optional documentation alongside `rebuild = "..."` only.
                if reason_span.is_some() {
                    return Err(meta.error("duplicate `reason` attribute"));
                }
                let reason: LitStr = meta.value()?.parse()?;
                if reason.value().trim().is_empty() {
                    return Err(syn::Error::new(reason.span(), "the reason must not be empty"));
                }
                reason_span = Some(a.span());
                Ok(())
            } else {
                Err(meta.error(
                    "unknown persist attribute: expected `rebuild = \"expr\"`, `skip = \"reason\"`, or `with = \"mod\"`",
                ))
            }
        })?;
        if items == 0 {
            return Err(syn::Error::new(a.span(), "an empty `#[persist()]` does nothing"));
        }
    }
    if let Some(span) = reason_span
        && !matches!(mode, Some(FieldMode::Rebuild(_)))
    {
        return Err(syn::Error::new(
            span,
            "`#[persist(reason = \"...\")]` is only valid alongside `rebuild = \"expr\"` \
             (`skip = \"reason\"` already carries its own reason)",
        ));
    }
    Ok(mode.unwrap_or(FieldMode::Normal))
}

fn gen_encode_fields(fields: &Fields, enc: &Ident, krate: &Path) -> syn::Result<TokenStream> {
    let (pat, calls) = destructure_encode(fields, enc, krate)?;
    Ok(quote! {
        let Self #pat = self;
        #calls
    })
}

fn destructure_encode(fields: &Fields, enc: &Ident, krate: &Path) -> syn::Result<(TokenStream, TokenStream)> {
    let mut calls = Vec::new();
    let pat = match fields {
        Fields::Named(named) => {
            let mut binds = Vec::new();
            for f in &named.named {
                let id = f.ident.as_ref().expect("named field");
                match field_mode(&f.attrs)? {
                    FieldMode::Normal => {
                        binds.push(quote! { #id });
                        calls.push(quote! { #krate::Persist::persist_encode(#id, #enc); });
                    }
                    FieldMode::With(path) => {
                        binds.push(quote! { #id });
                        calls.push(quote! { #path::encode(#id, #enc); });
                    }
                    FieldMode::Rebuild(_) | FieldMode::Skip => {}
                }
            }
            quote! { { #(#binds,)* .. } }
        }
        Fields::Unnamed(unnamed) => {
            let mut binds = Vec::new();
            for (i, f) in unnamed.unnamed.iter().enumerate() {
                match field_mode(&f.attrs)? {
                    FieldMode::Normal => {
                        let id = Ident::new(&format!("__robigo_e{i}"), Span::mixed_site());
                        binds.push(quote! { #id });
                        calls.push(quote! { #krate::Persist::persist_encode(#id, #enc); });
                    }
                    FieldMode::With(path) => {
                        let id = Ident::new(&format!("__robigo_e{i}"), Span::mixed_site());
                        binds.push(quote! { #id });
                        calls.push(quote! { #path::encode(#id, #enc); });
                    }
                    FieldMode::Rebuild(_) | FieldMode::Skip => {
                        binds.push(quote! { _ });
                    }
                }
            }
            quote! { ( #(#binds),* ) }
        }
        Fields::Unit => quote! {},
    };
    Ok((pat, quote! { #(#calls)* }))
}

fn gen_decode_fields(fields: &Fields, dec: &Ident, krate: &Path) -> syn::Result<TokenStream> {
    let ctor = gen_decode_ctor(fields, dec, quote! { Self }, krate)?;
    Ok(quote! { ::core::result::Result::Ok(#ctor) })
}

fn gen_decode_ctor(fields: &Fields, dec: &Ident, path: TokenStream, krate: &Path) -> syn::Result<TokenStream> {
    match fields {
        Fields::Named(named) => {
            let mut inits = Vec::new();
            for f in &named.named {
                let id = f.ident.as_ref().expect("named field");
                let ty = &f.ty;
                let expr = match field_mode(&f.attrs)? {
                    FieldMode::Normal => quote! { #krate::Persist::persist_decode(#dec)? },
                    FieldMode::With(w) => quote! { #w::decode(#dec)? },
                    FieldMode::Rebuild(e) => quote! { #e },
                    FieldMode::Skip => quote_spanned! { ty.span() => <#ty as ::core::default::Default>::default() },
                };
                inits.push(quote! { #id: #expr });
            }
            Ok(quote! { #path { #(#inits),* } })
        }
        Fields::Unnamed(unnamed) => {
            let mut inits = Vec::new();
            for f in &unnamed.unnamed {
                let ty = &f.ty;
                let expr = match field_mode(&f.attrs)? {
                    FieldMode::Normal => quote! { #krate::Persist::persist_decode(#dec)? },
                    FieldMode::With(w) => quote! { #w::decode(#dec)? },
                    FieldMode::Rebuild(e) => quote! { #e },
                    FieldMode::Skip => quote_spanned! { ty.span() => <#ty as ::core::default::Default>::default() },
                };
                inits.push(expr);
            }
            Ok(quote! { #path ( #(#inits),* ) })
        }
        Fields::Unit => Ok(quote! { #path }),
    }
}

fn gen_diff_fields(fields: &Fields, cmp: &Ident, krate: &Path) -> syn::Result<TokenStream> {
    let (pat_a, pat_b, calls) = destructure_diff(fields, cmp, "", krate)?;
    Ok(quote! {
        let Self #pat_a = self;
        let Self #pat_b = other;
        #calls
    })
}

fn destructure_diff(
    fields: &Fields,
    cmp: &Ident,
    variant: &str,
    krate: &Path,
) -> syn::Result<(TokenStream, TokenStream, TokenStream)> {
    let mut calls = Vec::new();
    let label = |name: String| {
        if variant.is_empty() { name } else { format!("{variant}.{name}") }
    };
    let (pat_a, pat_b) = match fields {
        Fields::Named(named) => {
            let mut binds_a = Vec::new();
            let mut binds_b = Vec::new();
            for (i, f) in named.named.iter().enumerate() {
                let id = f.ident.as_ref().expect("named field");
                let a = format_ident!("__robigo_da{i}", span = Span::mixed_site());
                let b = format_ident!("__robigo_db{i}", span = Span::mixed_site());
                let lbl = label(id.to_string());
                match field_mode(&f.attrs)? {
                    FieldMode::Normal => {
                        binds_a.push(quote! { #id: #a });
                        binds_b.push(quote! { #id: #b });
                        calls.push(quote! {
                            #cmp.push_field(#lbl);
                            #krate::Persist::persist_diff(#a, #b, #cmp);
                            #cmp.pop();
                        });
                    }
                    FieldMode::With(path) => {
                        binds_a.push(quote! { #id: #a });
                        binds_b.push(quote! { #id: #b });
                        calls.push(quote! {
                            #cmp.push_field(#lbl);
                            #path::diff(#a, #b, #cmp);
                            #cmp.pop();
                        });
                    }
                    FieldMode::Rebuild(_) | FieldMode::Skip => {}
                }
            }
            (quote! { { #(#binds_a,)* .. } }, quote! { { #(#binds_b,)* .. } })
        }
        Fields::Unnamed(unnamed) => {
            let mut binds_a = Vec::new();
            let mut binds_b = Vec::new();
            for (i, f) in unnamed.unnamed.iter().enumerate() {
                let lbl = label(i.to_string());
                match field_mode(&f.attrs)? {
                    FieldMode::Normal => {
                        let a = format_ident!("__robigo_da{i}", span = Span::mixed_site());
                        let b = format_ident!("__robigo_db{i}", span = Span::mixed_site());
                        binds_a.push(quote! { #a });
                        binds_b.push(quote! { #b });
                        calls.push(quote! {
                            #cmp.push_field(#lbl);
                            #krate::Persist::persist_diff(#a, #b, #cmp);
                            #cmp.pop();
                        });
                    }
                    FieldMode::With(path) => {
                        let a = format_ident!("__robigo_da{i}", span = Span::mixed_site());
                        let b = format_ident!("__robigo_db{i}", span = Span::mixed_site());
                        binds_a.push(quote! { #a });
                        binds_b.push(quote! { #b });
                        calls.push(quote! {
                            #cmp.push_field(#lbl);
                            #path::diff(#a, #b, #cmp);
                            #cmp.pop();
                        });
                    }
                    FieldMode::Rebuild(_) | FieldMode::Skip => {
                        binds_a.push(quote! { _ });
                        binds_b.push(quote! { _ });
                    }
                }
            }
            (quote! { ( #(#binds_a),* ) }, quote! { ( #(#binds_b),* ) })
        }
        Fields::Unit => (quote! {}, quote! {}),
    };
    Ok((pat_a, pat_b, quote! { #(#calls)* }))
}
