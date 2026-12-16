use crate::common::{strip_field_attr, vec_inner, BufferOffset};
use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::{
    parse::Parser, punctuated::Punctuated, Expr, Fields, Ident, ItemEnum, MetaNameValue, Token,
    Type,
};

/// A tag selects a variant before the payload is read. A length selects it
/// only after the caller supplies the complete payload.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Discriminator {
    /// Each variant starts with its own one-byte wire ID.
    Tag,

    /// Each variant has its own fixed payload length, with no header.
    Len,
}

fn parse_args(attr: TokenStream) -> syn::Result<(BufferOffset, Discriminator)> {
    let args = Punctuated::<MetaNameValue, Token![,]>::parse_terminated.parse2(attr)?;
    let mut buffer_offset = None;
    let mut discriminator = None;
    for arg in args {
        if arg.path.is_ident("buffer_offset") {
            if buffer_offset.is_some() {
                return Err(syn::Error::new_spanned(arg, "duplicate buffer_offset"));
            }
            buffer_offset = Some(BufferOffset::parse(&arg.value)?);
        } else if arg.path.is_ident("discriminator") {
            if discriminator.is_some() {
                return Err(syn::Error::new_spanned(arg, "duplicate discriminator"));
            }
            discriminator = Some(match &arg.value {
                Expr::Path(mode) if mode.path.is_ident("tag") => Discriminator::Tag,
                Expr::Path(mode) if mode.path.is_ident("len") => Discriminator::Len,
                _ => {
                    return Err(syn::Error::new_spanned(
                        arg,
                        "expected discriminator = tag or discriminator = len",
                    ))
                }
            });
        } else {
            return Err(syn::Error::new_spanned(
                arg.path,
                "expected buffer_offset or discriminator",
            ));
        }
    }
    let buffer_offset = buffer_offset.ok_or_else(|| {
        syn::Error::new(
            Span::call_site(),
            "enum_layout requires `buffer_offset = 0..=7` or `buffer_offset = any`",
        )
    })?;
    Ok((buffer_offset, discriminator.unwrap_or(Discriminator::Tag)))
}

/// What follows a variant's discriminator.
#[derive(Clone, Copy)]
enum VariantPayload<'a> {
    /// A unit variant has no payload.
    Unit,

    /// A tuple variant uses its child's layout.
    Layout(&'a Type),

    /// A tagged `#[remainder] Data(Vec<u8>)` borrows the rest of the frame.
    RemainderBytes,
}

impl<'a> VariantPayload<'a> {
    fn layout(self) -> Option<&'a Type> {
        match self {
            Self::Layout(ty) => Some(ty),
            Self::Unit | Self::RemainderBytes => None,
        }
    }
}

/// One wire variant and its payload.
struct Variant<'a> {
    name: &'a Ident,
    payload: VariantPayload<'a>,
    tag: Option<u8>,
    docs: Vec<&'a syn::Attribute>,
}

impl<'a> Variant<'a> {
    fn parse(variant: &'a syn::Variant, tag: Option<u8>) -> syn::Result<Self> {
        let mut payload = match &variant.fields {
            Fields::Unit => VariantPayload::Unit,
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                VariantPayload::Layout(&fields.unnamed[0].ty)
            }
            fields => {
                return Err(syn::Error::new_spanned(
                    fields,
                    "use a unit variant or a tuple variant with one payload",
                ))
            }
        };
        if let Some((_, expr)) = &variant.discriminant {
            return Err(syn::Error::new_spanned(
                expr,
                "enum_layout does not support explicit variant discriminants",
            ));
        }
        for attr in &variant.attrs {
            if attr.path().is_ident("tag") {
                return Err(syn::Error::new_spanned(
                    attr,
                    "wire tags are assigned in declaration order",
                ));
            } else if attr.path().is_ident("remainder") {
                attr.meta.require_path_only()?;
                if tag.is_none() {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "#[remainder] requires a tagged enum",
                    ));
                }
                payload = match payload {
                    // The encoder type-checks the slice as bytes, including aliases for u8.
                    VariantPayload::Layout(ty) if vec_inner(ty, "enum_layout")?.is_some() => {
                        VariantPayload::RemainderBytes
                    }
                    VariantPayload::RemainderBytes => {
                        return Err(syn::Error::new_spanned(attr, "duplicate #[remainder]"))
                    }
                    _ => {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "#[remainder] requires a Vec<u8> variant",
                        ))
                    }
                };
            } else if attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr") {
                return Err(syn::Error::new_spanned(
                    attr,
                    "conditional enum layout variants are unsupported",
                ));
            }
        }
        Ok(Self {
            name: &variant.ident,
            payload,
            tag,
            docs: variant
                .attrs
                .iter()
                .filter(|a| a.path().is_ident("doc"))
                .collect(),
        })
    }

    fn decode(&self, view: &Ident) -> TokenStream {
        let id = self.name;
        match (self.tag, self.payload) {
            (Some(_), VariantPayload::Layout(ty)) => quote! {
                let (value, remaining) = ::wheels::layout::__enum_decode::Payload::<#ty>::read(payload)?;
                Ok((#view::#id(value), remaining))
            },
            (Some(_), VariantPayload::Unit) => quote!(Ok((#view::#id, payload))),
            (_, VariantPayload::RemainderBytes) => {
                quote!(Ok((#view::#id(payload), &payload[payload.len()..])))
            }
            (None, VariantPayload::Layout(ty)) => {
                quote!(<#ty as ::wheels::layout::Decodable>::decode(payload).map(#view::#id))
            }
            (None, VariantPayload::Unit) => quote!(Ok(#view::#id)),
        }
    }
}

/// Generates the owned encoder and the matching enum of borrowed payload views.
pub(crate) fn expand(attr: TokenStream, mut input: ItemEnum) -> syn::Result<TokenStream> {
    let (buffer_offset, discriminator) = parse_args(attr)?;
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
    let tagged = discriminator == Discriminator::Tag;
    let variants = input
        .variants
        .iter()
        .enumerate()
        .map(|(index, variant)| {
            let tag = if tagged {
                Some(u8::try_from(index).map_err(|_| {
                    syn::Error::new_spanned(
                        &variant.ident,
                        "a one-byte tag supports at most 256 variants",
                    )
                })?)
            } else {
                None
            };
            Variant::parse(variant, tag)
        })
        .collect::<syn::Result<Vec<_>>>()?;

    let name = &input.ident;
    let view = format_ident!("{}View", name);
    let vis = &input.vis;
    let header = usize::from(tagged);
    let payloads: Vec<_> = variants.iter().filter_map(|v| v.payload.layout()).collect();
    let has_remainder = variants
        .iter()
        .any(|v| matches!(v.payload, VariantPayload::RemainderBytes));
    let all_unit = payloads.is_empty() && !has_remainder;
    let lifetime = (!all_unit).then(|| quote!(<'a>));

    let layout_placement = buffer_offset.layout_placement_impl(name);
    let (allowed_offset, requirement) = match buffer_offset {
        BufferOffset::Any => (
            quote!(::core::option::Option::None),
            "`buffer_offset = any`".to_owned(),
        ),
        BufferOffset::Fixed(start) => {
            let offset = (start + header) % 8;
            (
                quote!(::core::option::Option::None | ::core::option::Option::Some(#offset)),
                format!("`buffer_offset = any` or `buffer_offset = {offset}`"),
            )
        }
    };
    let placement_checks = variants.iter().filter_map(|variant| {
        let ty = variant.payload.layout()?;
        let id = variant.name;
        let doc = format!("Variant `{id}`");
        let message = format!("variant `{name}::{id}` requires a payload with {requirement}");
        Some(quote_spanned! {id.span()=>
            #[doc = #doc]
            const _: () = assert!(::core::matches!(
                <#ty as ::wheels::layout::LayoutPlacement>::BUFFER_OFFSET, #allowed_offset
            ), #message);
        })
    });

    let mut view_variants = Vec::new();
    let mut encoded_lens = Vec::new();
    let mut encoders = Vec::new();
    let mut decoders = Vec::new();
    let mut min_lens = Vec::new();
    let mut max_lens = Vec::new();
    let mut lengths = Vec::new();
    for variant in &variants {
        let id = variant.name;
        let binding = (!matches!(variant.payload, VariantPayload::Unit)).then(|| quote!((value)));
        let docs = &variant.docs;
        let view_payload = match variant.payload {
            VariantPayload::Unit => quote!(),
            VariantPayload::Layout(ty) => quote!((<#ty as ::wheels::layout::Decodable>::View<'a>)),
            VariantPayload::RemainderBytes => quote!((&'a [u8])),
        };
        view_variants.push(quote!(#(#docs)* #id #view_payload));
        let (child_len, write_payload) = match variant.payload {
            VariantPayload::Unit => (quote!(0usize), quote!(Ok(out))),
            VariantPayload::Layout(_) => (
                quote!(::wheels::layout::Encodable::encoded_len(value)?),
                quote!(::wheels::layout::Encodable::encode_to(value, out)),
            ),
            VariantPayload::RemainderBytes => (
                quote!(value.len()),
                quote! {
                    let (payload, remaining) = out.split_at_mut_checked(value.len())
                        .ok_or(::wheels::DataLayoutError::OutputBufferTooSmall)?;
                    payload.copy_from_slice(value.as_slice());
                    Ok(remaining)
                },
            ),
        };
        encoded_lens.push(quote! {
            Self::#id #binding => (#child_len).checked_add(#header)
                .ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)
        });
        let write_tag = variant.tag.map(|tag| quote! {
            let (first, out) = out.split_first_mut().ok_or(::wheels::DataLayoutError::OutputBufferTooSmall)?;
            *first = #tag;
        });
        encoders.push(quote!(Self::#id #binding => { #write_tag #write_payload }));

        let (min, max) = match variant.payload {
            VariantPayload::Unit => (quote!(0usize), quote!(0usize)),
            VariantPayload::Layout(ty) => (
                quote!(<#ty as ::wheels::layout::LayoutBounds>::MIN_DATA_LEN),
                quote!(<#ty as ::wheels::layout::LayoutBounds>::MAX_DATA_LEN),
            ),
            VariantPayload::RemainderBytes => (quote!(0usize), quote!(usize::MAX)),
        };
        min_lens.push(min);
        max_lens.push(max);

        let key = if let Some(tag) = variant.tag {
            quote!(#tag)
        } else {
            let len = variant.payload.layout().map_or(
                quote!(0usize),
                |ty| quote!(<#ty as ::wheels::layout::FixedSizeLayout>::DATA_LEN),
            );
            lengths.push(len.clone());
            len
        };
        let decode = variant.decode(&view);
        decoders.push(quote!(#key => { #decode }));
    }
    let dispatch = if tagged {
        let unknown = (variants.len() < 256)
            .then(|| quote!(_ => Err(::wheels::DataLayoutError::InvalidEnumTag)));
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
    let check_offset = buffer_offset.value().map(|offset| {
        quote! {
                if bytes.as_ptr() as usize % 8 != #offset {
                    return Err(::wheels::DataLayoutError::InvalidBufferOffset);
                }
        }
    });
    let decoder = if tagged {
        let self_delimiting = if has_remainder {
            quote!(false)
        } else {
            quote!({
                #[allow(unused_imports)]
                use ::wheels::layout::__enum_decode::ExactPayload as _;
                true #(&& ::wheels::layout::__enum_decode::Payload::<#payloads>::SELF_DELIMITING)*
            })
        };
        quote! {
            impl ::wheels::layout::__enum_decode::Tagged for #name {
                type Decoder = ::wheels::layout::__enum_decode::Decoder<Self, #self_delimiting>;
                type View<'a> = #view #lifetime;
                fn read<'a>(
                    bytes: &'a [u8],
                ) -> ::core::result::Result<(#view #lifetime, &'a [u8]), ::wheels::DataLayoutError> {
                    #[allow(unused_imports)]
                    use ::wheels::layout::__enum_decode::ExactPayload as _;
                    use ::core::result::Result::{Err, Ok};
                    #check_offset
                    #dispatch
                }
            }

            // A prefix-decodable enum already gets Decodable from the blanket impl.
            // Supply exact decoding here only when a payload needs the whole frame.
            impl<__WheelsLayout> ::wheels::layout::Decodable for #name
            where
                #name: ::wheels::layout::__enum_decode::Tagged<
                    Decoder = ::wheels::layout::__enum_decode::Decoder<__WheelsLayout, false>,
                >,
            {
                type View<'a> = #view #lifetime;
                fn decode<'a>(bytes: &'a [u8]) -> ::core::result::Result<#view #lifetime, ::wheels::DataLayoutError> {
                    let (value, rest) = <Self as ::wheels::layout::__enum_decode::Tagged>::read(bytes)?;
                    if !rest.is_empty() {
                        return ::core::result::Result::Err(::wheels::DataLayoutError::InvalidDataLength);
                    }
                    ::core::result::Result::Ok(value)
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
            const _: () = ::wheels::layout::__check_variant_lengths(&[#(#lengths),*]);
        }
    });
    let bounds = if all_unit || (!tagged && variants.len() == 1) {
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
    let generated = quote! {
        #[doc = #view_doc]
        #[derive(::core::fmt::Debug)]
        #vis enum #view #lifetime { #(#view_variants,)* }

        #layout_placement
        #(#placement_checks)*
        #len_check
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
    };
    for variant in &mut input.variants {
        strip_field_attr(&mut variant.attrs, &["remainder"]);
    }
    Ok(quote!(#input #generated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_requires_a_valid_buffer_offset() {
        for (attrs, expected) in [
            (quote!(), "enum_layout requires"),
            (quote!(discriminator = len), "enum_layout requires"),
            (
                quote!(buffer_offset = 8),
                "buffer_offset must be in the range 0..=7",
            ),
            (
                quote!(buffer_offset = unknown),
                "buffer_offset must be an integer",
            ),
            (
                quote!(buffer_offset = any, buffer_offset = 1),
                "duplicate buffer_offset",
            ),
            (
                quote!(
                    buffer_offset = any,
                    discriminator = len,
                    discriminator = tag
                ),
                "duplicate discriminator",
            ),
        ] {
            let input = syn::parse_quote!(
                enum Action {
                    Clear,
                }
            );
            let error = expand(attrs, input).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn remainder_vector_requires_a_tag() {
        let input = syn::parse_quote! {
            enum Message { #[remainder] Data(Vec<u8>) }
        };
        let error = expand(quote!(buffer_offset = any, discriminator = len), input).unwrap_err();
        assert_eq!(error.to_string(), "#[remainder] requires a tagged enum");
    }

    #[test]
    fn one_byte_tags_allow_256_variants() {
        let mut input: ItemEnum = syn::parse_quote!(
            enum Action {}
        );
        for i in 0..=u8::MAX {
            let name = format_ident!("V{i}");
            input.variants.push(syn::parse_quote!(#name));
        }
        expand(quote!(buffer_offset = any), input.clone()).unwrap();

        input.variants.push(syn::parse_quote!(OneTooMany));
        let err = expand(quote!(buffer_offset = any), input).unwrap_err();
        assert_eq!(
            err.to_string(),
            "a one-byte tag supports at most 256 variants"
        );
    }
}
