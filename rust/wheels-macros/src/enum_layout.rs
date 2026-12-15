use std::collections::BTreeSet;

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Expr, ExprLit, Fields, Ident, ItemEnum, Lit, Type};

/// A tag selects a variant before the payload is read. A length selects it
/// only after the caller supplies the complete payload.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Discriminator {
    /// Each variant starts with its own one-byte wire ID.
    Tag,

    /// Each variant has its own fixed payload length, with no header.
    Len,
}

impl Discriminator {
    fn parse(attr: TokenStream) -> syn::Result<Self> {
        if attr.is_empty() {
            return Ok(Self::Tag);
        }
        let value: syn::MetaNameValue = syn::parse2(attr)?;
        if value.path.is_ident("discriminator") {
            if let Expr::Path(mode) = &value.value {
                if mode.path.is_ident("len") {
                    return Ok(Self::Len);
                }
                if mode.path.is_ident("tag") {
                    return Ok(Self::Tag);
                }
            }
        }
        Err(syn::Error::new_spanned(
            value,
            "expected discriminator = tag or discriminator = len",
        ))
    }
}

/// One wire variant and the layout whose bytes follow its discriminator.
struct Variant<'a> {
    name: &'a Ident,
    payload: Option<&'a Type>,
    tag: Option<u8>,
    remainder: bool,
    docs: Vec<&'a syn::Attribute>,
}

impl<'a> Variant<'a> {
    fn parse(variant: &'a syn::Variant, discriminator: Discriminator) -> syn::Result<Self> {
        let payload = match &variant.fields {
            Fields::Unit => None,
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => Some(&fields.unnamed[0].ty),
            fields => {
                return Err(syn::Error::new_spanned(
                    fields,
                    "use a unit variant or wrap one layout in a tuple variant",
                ))
            }
        };
        if let Some((_, expr)) = &variant.discriminant {
            return Err(syn::Error::new_spanned(
                expr,
                "use #[tag = N] to assign a wire tag",
            ));
        }
        let mut tag = None;
        let mut remainder = false;
        for attr in &variant.attrs {
            if attr.path().is_ident("tag") {
                if discriminator == Discriminator::Len || tag.is_some() {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "only one #[tag = N] is allowed, on a tagged variant",
                    ));
                }
                let Expr::Lit(ExprLit {
                    lit: Lit::Int(value),
                    ..
                }) = &attr.meta.require_name_value()?.value
                else {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "expected #[tag = N] with an integer in 0..=255",
                    ));
                };
                tag = Some(value.base10_parse::<u8>()?);
            } else if attr.path().is_ident("remainder") {
                attr.meta.require_path_only()?;
                if discriminator == Discriminator::Len || payload.is_none() || remainder {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "use #[remainder] once on a tagged variant with a payload",
                    ));
                }
                remainder = true;
            } else if attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr") {
                return Err(syn::Error::new_spanned(
                    attr,
                    "conditional enum layout variants are unsupported",
                ));
            }
        }
        if discriminator == Discriminator::Tag && tag.is_none() {
            return Err(syn::Error::new_spanned(
                &variant.ident,
                "assign a stable one-byte wire ID with #[tag = N]",
            ));
        }
        Ok(Self {
            name: &variant.ident,
            payload,
            tag,
            remainder,
            docs: variant
                .attrs
                .iter()
                .filter(|a| a.path().is_ident("doc"))
                .collect(),
        })
    }

    fn decode(&self, view: &Ident, prefix: bool) -> TokenStream {
        let id = self.name;
        match (prefix, self.payload) {
            (true, Some(ty)) => quote! {
                let (value, remaining) = <#ty as ::wheels::layout::PrefixDecodable>::decode_prefix(payload)?;
                Ok((#view::#id(value), remaining))
            },
            (true, None) => quote!(Ok((#view::#id, payload))),
            (false, Some(ty)) if self.tag.is_some() && !self.remainder => quote! {
                let (value, remaining) = <#ty as ::wheels::layout::PrefixDecodable>::decode_prefix(payload)?;
                if !remaining.is_empty() { return Err(::wheels::DataLayoutError::InvalidDataLength); }
                Ok(#view::#id(value))
            },
            (false, Some(ty)) => {
                quote!(<#ty as ::wheels::layout::Decodable>::decode(payload).map(#view::#id))
            }
            (false, None) if self.tag.is_some() => quote! {
                if payload.is_empty() { Ok(#view::#id) } else { Err(::wheels::DataLayoutError::InvalidDataLength) }
            },
            (false, None) => quote!(Ok(#view::#id)),
        }
    }
}

/// Generates the owned encoder and the matching enum of borrowed payload views.
pub(crate) fn expand(attr: TokenStream, input: ItemEnum) -> syn::Result<TokenStream> {
    let discriminator = Discriminator::parse(attr)?;
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "enum_layout requires a concrete enum",
        ));
    }
    if input.variants.is_empty() {
        return Err(syn::Error::new_spanned(
            input,
            "enum_layout requires at least one variant",
        ));
    }
    let mut tags = BTreeSet::new();
    let variants = input
        .variants
        .iter()
        .map(|variant| {
            let parsed = Variant::parse(variant, discriminator)?;
            if let Some(tag) = parsed.tag {
                if !tags.insert(tag) {
                    return Err(syn::Error::new_spanned(
                        &variant.ident,
                        format!("duplicate enum wire tag {tag}"),
                    ));
                }
            }
            Ok(parsed)
        })
        .collect::<syn::Result<Vec<_>>>()?;

    let name = &input.ident;
    let view = format_ident!("{}View", name);
    let vis = &input.vis;
    let tagged = discriminator == Discriminator::Tag;
    let prefix = tagged && !variants.iter().any(|v| v.remainder);
    let header = usize::from(tagged);
    let payloads: Vec<_> = variants.iter().filter_map(|v| v.payload).collect();
    let lifetime = (!payloads.is_empty()).then(|| quote!(<'a>));
    let mut owned = input.clone();
    for variant in &mut owned.variants {
        variant
            .attrs
            .retain(|a| !a.path().is_ident("tag") && !a.path().is_ident("remainder"));
    }

    let mut view_variants = Vec::new();
    let mut encoded_lens = Vec::new();
    let mut encoders = Vec::new();
    let mut decoders = Vec::new();
    let mut min_lens = Vec::new();
    let mut max_lens = Vec::new();
    let mut lengths = Vec::new();
    for variant in &variants {
        let id = variant.name;
        let binding = variant.payload.map(|_| quote!((value)));
        let view_payload = variant
            .payload
            .map(|ty| quote!((<#ty as ::wheels::layout::Decodable>::View<'a>)));
        let docs = &variant.docs;
        view_variants.push(quote!(#(#docs)* #id #view_payload));
        let child_len = variant.payload.map_or(quote!(0usize), |_| {
            quote!(::wheels::layout::Encodable::encoded_len(value)?)
        });
        encoded_lens.push(quote! {
            Self::#id #binding => (#child_len).checked_add(#header)
                .ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)
        });
        let write_tag = variant.tag.map(|tag| quote! {
            let (first, out) = out.split_first_mut().ok_or(::wheels::DataLayoutError::OutputBufferTooSmall)?;
            *first = #tag;
        });
        let write_payload = variant.payload.map_or(quote!(Ok(out)), |_| {
            quote!(::wheels::layout::Encodable::encode_to(value, out))
        });
        encoders.push(quote!(Self::#id #binding => { #write_tag #write_payload }));

        let min = variant.payload.map_or(
            quote!(0usize),
            |ty| quote!(<#ty as ::wheels::layout::LayoutBounds>::MIN_DATA_LEN),
        );
        let max = variant.payload.map_or(
            quote!(0usize),
            |ty| quote!(<#ty as ::wheels::layout::LayoutBounds>::MAX_DATA_LEN),
        );
        min_lens.push(min);
        max_lens.push(max);

        let key = if let Some(tag) = variant.tag {
            quote!(#tag)
        } else {
            let len = variant.payload.map_or(
                quote!(0usize),
                |ty| quote!(<#ty as ::wheels::layout::FixedSizeLayout>::DATA_LEN),
            );
            lengths.push(len.clone());
            len
        };
        let decode = variant.decode(&view, prefix);
        decoders.push(quote!(#key => { #decode }));
    }
    let dispatch = if tagged {
        let unknown =
            (tags.len() < 256).then(|| quote!(_ => Err(::wheels::DataLayoutError::InvalidEnumTag)));
        quote! {
            let (&tag, payload) = bytes.split_first().ok_or(::wheels::DataLayoutError::TruncatedPayload)?;
            match tag { #(#decoders,)* #unknown }
        }
    } else {
        quote! {
            let payload = bytes;
            match bytes.len() { #(#decoders,)* _ => Err(::wheels::DataLayoutError::InvalidDataLength) }
        }
    };
    let check_offset = quote! {
        if let ::core::option::Option::Some(offset) = <Self as ::wheels::layout::LayoutPlacement>::BUFFER_OFFSET {
            if bytes.as_ptr() as usize % 8 != offset {
                return Err(::wheels::DataLayoutError::InvalidBufferOffset);
            }
        }
    };
    let decoder = if prefix {
        quote! {
            impl ::wheels::layout::PrefixDecodable for #name {
                type View<'a> = #view #lifetime;
                fn decode_prefix<'a>(
                    bytes: &'a [u8],
                ) -> ::core::result::Result<(#view #lifetime, &'a [u8]), ::wheels::DataLayoutError> {
                    use ::core::result::Result::{Err, Ok};
                    #check_offset
                    #dispatch
                }
            }
        }
    } else {
        quote! {
            impl ::wheels::layout::Decodable for #name {
                type View<'a> = #view #lifetime;
                fn decode<'a>(bytes: &'a [u8]) -> ::core::result::Result<#view #lifetime, ::wheels::DataLayoutError> {
                    use ::core::result::Result::{Err, Ok};
                    #check_offset
                    #dispatch
                }
            }
        }
    };
    let len_check = (!tagged).then(|| {
        quote! {
            ::wheels::layout::__check_variant_lengths(&[#(#lengths),*]);
        }
    });
    let bounds = if payloads.is_empty() || (!tagged && variants.len() == 1) {
        let width = lengths.first().cloned().unwrap_or(quote!(#header));
        quote! {
            impl ::wheels::layout::FixedSizeLayout for #name { const DATA_LEN: usize = #width; }
        }
    } else {
        quote! {
            impl ::wheels::layout::LayoutBounds for #name {
                const MIN_DATA_LEN: usize = ::wheels::layout::__variant_len_bound(&[#(#min_lens),*], true).saturating_add(#header);
                const MAX_DATA_LEN: usize = ::wheels::layout::__variant_len_bound(&[#(#max_lens),*], false).saturating_add(#header);
                const FIXED_DATA_LEN: ::core::option::Option<usize> = if Self::MIN_DATA_LEN == Self::MAX_DATA_LEN {
                    ::core::option::Option::Some(Self::MIN_DATA_LEN)
                } else { ::core::option::Option::None };
            }
        }
    };
    let view_doc = format!("Borrowed variants returned when decoding [`{name}`]. Each payload view refers to the original input.");
    Ok(quote! {
        #owned
        #[doc = #view_doc]
        #[derive(::core::fmt::Debug)]
        #vis enum #view #lifetime { #(#view_variants,)* }

        impl ::wheels::layout::LayoutPlacement for #name {
            const BUFFER_OFFSET: ::core::option::Option<usize> = ::wheels::layout::__enum_buffer_offset(
                &[#(<#payloads as ::wheels::layout::LayoutPlacement>::BUFFER_OFFSET),*], #header
            );
        }
        const _: () = {
            let _ = <#name as ::wheels::layout::LayoutPlacement>::BUFFER_OFFSET;
            #len_check
        };
        impl ::wheels::layout::EnumLayout for #name {}
        impl ::wheels::layout::Encodable for #name {
            fn encoded_len(&self) -> ::core::result::Result<usize, ::wheels::DataLayoutError> {
                match self { #(#encoded_lens,)* }
            }
            fn encode_to<'a>(
                &self, out: &'a mut [u8],
            ) -> ::core::result::Result<&'a mut [u8], ::wheels::DataLayoutError> {
                #[allow(unused_imports)]
                use ::core::result::Result::Ok;
                match self { #(#encoders,)* }
            }
        }
        #bounds
        #decoder
    })
}
