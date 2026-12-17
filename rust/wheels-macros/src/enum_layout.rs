use crate::common::{comptime_checks, strip_field_attr, vec_inner, BufferOffset, StructEncoder};
use crate::{fixed_offset_layout, variable_offset_layout};
use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::{
    ext::IdentExt, parse::Parser, punctuated::Punctuated, Expr, Fields, Ident, ItemEnum,
    MetaNameValue, Token, Type,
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

    /// A tuple or named variant uses the declared or generated payload layout.
    Layout(&'a Type, Option<&'a InlinePayload>),

    /// A tagged `#[remainder] Data(Vec<u8>)` borrows the rest of the frame.
    RemainderBytes,
}

impl<'a> VariantPayload<'a> {
    fn layout(self) -> Option<&'a Type> {
        match self {
            Self::Layout(ty, _) => Some(ty),
            Self::Unit | Self::RemainderBytes => None,
        }
    }
}

/// An inline variant keeps its named fields on the enum. Its generated struct
/// supplies the layout, borrowed view, and encoder for those same fields.
struct InlinePayload {
    ty: Type,
    definition: TokenStream,
    pattern: TokenStream,
    encoder: StructEncoder,
}

impl InlinePayload {
    fn expand(
        parent: &Ident,
        vis: &syn::Visibility,
        variant: &mut syn::Variant,
        offset: Option<usize>,
    ) -> syn::Result<Option<Self>> {
        let is_layout = |attr: &syn::Attribute| {
            attr.path().is_ident("fixed_offset_layout")
                || attr.path().is_ident("variable_offset_layout")
        };
        let mut layouts = variant.attrs.iter().filter(|attr| is_layout(attr));
        let layout = layouts.next();
        let Fields::Named(fields) = &mut variant.fields else {
            return match layout {
                Some(attr) => Err(syn::Error::new_spanned(
                    attr,
                    "only named variants take a layout attribute",
                )),
                None => Ok(None),
            };
        };
        if variant.ident.unraw() == "View" {
            return Err(syn::Error::new_spanned(
                &variant.ident,
                format!("an inline variant named `View` would also generate `{parent}View`. Use `View(ViewArgs)` with a separate payload type"),
            ));
        }
        let layout =
            layout.ok_or_else(|| {
                syn::Error::new_spanned(&variant.ident,
            "choose #[fixed_offset_layout] or #[variable_offset_layout] for this named variant")
            })?;
        if let Some(second) = layouts.next() {
            return Err(syn::Error::new_spanned(
                second,
                "choose exactly one layout for this variant",
            ));
        }
        let mut options = Punctuated::<MetaNameValue, Token![,]>::new();
        if !matches!(layout.meta, syn::Meta::Path(_)) {
            options = layout.parse_args_with(Punctuated::parse_terminated)?;
        }
        if let Some(arg) = options
            .iter()
            .find(|arg| arg.path.is_ident("buffer_offset"))
        {
            return Err(syn::Error::new_spanned(
                arg,
                "the enum determines the inline payload's buffer_offset",
            ));
        }
        let offset = offset.map_or_else(|| quote!(any), |n| quote!(#n));
        let options = quote!(buffer_offset = #offset, #options).to_string();

        let name = format_ident!("{}{}", parent, variant.ident);
        let doc = format!("Payload of [`{parent}::{}`].", variant.ident);
        let mut item: syn::ItemStruct = syn::parse_quote!(#[doc = #doc] #vis struct #name #fields);
        for field in &mut item.fields {
            field.vis = vis.clone();
        }
        let ((definition, encoder), attributes) = if layout.path().is_ident("fixed_offset_layout") {
            (
                fixed_offset_layout::expand_with_encoder(&options, &item)?,
                fixed_offset_layout::FIELD_ATTRIBUTES,
            )
        } else {
            (
                variable_offset_layout::expand_with_encoder(&options, &item)?,
                variable_offset_layout::FIELD_ATTRIBUTES,
            )
        };
        for field in &mut fields.named {
            strip_field_attr(&mut field.attrs, attributes);
        }
        variant.attrs.retain(|attr| !is_layout(attr));
        Ok(Some(Self {
            ty: syn::parse_quote!(#name),
            definition,
            pattern: StructEncoder::pattern(fields),
            encoder,
        }))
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
    fn parse(
        variant: &'a syn::Variant,
        tag: Option<u8>,
        inline: Option<&'a InlinePayload>,
    ) -> syn::Result<Self> {
        let mut payload = match (inline, &variant.fields) {
            (Some(inline), _) => VariantPayload::Layout(&inline.ty, Some(inline)),
            (None, Fields::Unit) => VariantPayload::Unit,
            (None, Fields::Unnamed(fields)) if fields.unnamed.len() == 1 => {
                VariantPayload::Layout(&fields.unnamed[0].ty, None)
            }
            (_, fields) => {
                return Err(syn::Error::new_spanned(
                    fields,
                    "a tuple variant must wrap exactly one layout",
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
                    VariantPayload::Layout(ty, None) if vec_inner(ty, "enum_layout")?.is_some() => {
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

    fn binding(&self) -> TokenStream {
        match self.payload {
            VariantPayload::Layout(_, Some(inline)) => inline.pattern.clone(),
            VariantPayload::Unit => quote!(),
            _ => quote!((value)),
        }
    }

    fn decode(&self, view: &Ident, read_prefix: bool) -> TokenStream {
        let id = self.name;
        match self.payload {
            VariantPayload::Layout(ty, _) if read_prefix => quote! {
                let (value, remaining) = ::wheels::layout::__enum_decode::Payload::<#ty>::read(payload)?;
                Ok((#view::#id(value), remaining))
            },
            VariantPayload::Layout(ty, _) => {
                quote!(<#ty as ::wheels::layout::Decodable>::decode(payload).map(#view::#id))
            }
            VariantPayload::RemainderBytes => quote!(Ok(#view::#id(payload))),
            VariantPayload::Unit if read_prefix => quote!(Ok((#view::#id, payload))),
            VariantPayload::Unit if self.tag.is_some() => quote! {
                if payload.is_empty() { Ok(#view::#id) }
                else { Err(::wheels::DataLayoutError::InvalidDataLength) }
            },
            VariantPayload::Unit => quote!(Ok(#view::#id)),
        }
    }
}

/// A single variant can bind its payload directly. Only a choice of variants needs a match.
fn select_variant(
    variants: &[Variant<'_>],
    body: impl Fn(&Variant<'_>) -> TokenStream,
) -> TokenStream {
    if let [variant] = variants {
        let name = variant.name;
        let binding = variant.binding();
        let bind = (!matches!(variant.payload, VariantPayload::Unit))
            .then(|| quote!(let Self::#name #binding = self;));
        let body = body(variant);
        return quote!(#bind #body);
    }
    let cases = variants.iter().map(|variant| {
        let name = variant.name;
        let binding = variant.binding();
        let body = body(variant);
        quote!(Self::#name #binding => { #body },)
    });
    quote!(match self { #(#cases)* })
}

/// Generates the enum's encoder and decoder. Payload variants also get a borrowed view.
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
    let header = usize::from(tagged);
    let payload_offset = buffer_offset.value().map(|n| (n + header) % 8);
    let inline_payloads = input
        .variants
        .iter_mut()
        .map(|variant| InlinePayload::expand(&input.ident, &input.vis, variant, payload_offset))
        .collect::<syn::Result<Vec<_>>>()?;
    let variants = input
        .variants
        .iter()
        .zip(&inline_payloads)
        .enumerate()
        .map(|(index, (variant, inline))| {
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
            Variant::parse(variant, tag, inline.as_ref())
        })
        .collect::<syn::Result<Vec<_>>>()?;

    let name = &input.ident;
    let vis = &input.vis;
    let payloads: Vec<_> = variants.iter().filter_map(|v| v.payload.layout()).collect();
    let has_remainder = variants
        .iter()
        .any(|v| matches!(v.payload, VariantPayload::RemainderBytes));
    let all_unit = payloads.is_empty() && !has_remainder;
    let view = if all_unit {
        format_ident!("Self")
    } else {
        format_ident!("{}View", name)
    };
    let read_prefix = tagged && !has_remainder;
    let lifetime = (!all_unit).then(|| quote!(<'a>));

    let layout_placement = buffer_offset.layout_placement_impl(name);
    let (offset, requirement) = match payload_offset {
        None => (
            quote!(::core::option::Option::None),
            "`buffer_offset = any`".to_owned(),
        ),
        Some(offset) => (
            quote!(::core::option::Option::Some(#offset)),
            format!("`buffer_offset = any` or `buffer_offset = {offset}`"),
        ),
    };
    let placement_checks = variants.iter().filter_map(|variant| {
        let ty = variant.payload.layout()?;
        let id = variant.name;
        let doc = format!("Variant `{id}`");
        let message = format!("variant `{name}::{id}` requires a payload with {requirement}");
        Some(quote_spanned! {id.span()=>
            #[doc = #doc]
            const _: () = assert!(accepts_offset::<#ty>(#offset), #message);
        })
    });

    let mut decoders = Vec::new();
    let mut min_lens = Vec::new();
    let mut max_lens = Vec::new();
    let mut lengths = Vec::new();
    for variant in &variants {
        let (min, max) = match variant.payload {
            VariantPayload::Unit => (quote!(0usize), quote!(0usize)),
            VariantPayload::Layout(ty, _) => (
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
                |ty| quote!(::wheels::layout::__enum_decode::Payload::<#ty>::FIXED_LEN),
            );
            lengths.push(len.clone());
            len
        };
        let decode = variant.decode(&view, read_prefix);
        decoders.push(quote!(#key => { #decode }));
    }
    let encoded_len = if all_unit {
        quote!(::core::result::Result::Ok(#header))
    } else {
        let add_tag_to_payload = tagged && !payloads.is_empty();
        let finish = add_tag_to_payload.then(|| quote!(return));
        let len = select_variant(&variants, |variant| match variant.payload {
            VariantPayload::Unit => quote!(#finish ::core::result::Result::Ok(#header)),
            // A byte Vec fits in isize::MAX, so its one-byte tag always fits in usize.
            VariantPayload::RemainderBytes => {
                quote!(#finish ::core::result::Result::Ok(1 + value.len()))
            }
            VariantPayload::Layout(_, Some(inline)) => inline.encoder.encoded_len.clone(),
            VariantPayload::Layout(_, None) => {
                quote!(::wheels::layout::Encodable::encoded_len(value))
            }
        });
        if add_tag_to_payload {
            quote! {
                let payload_len: ::core::result::Result<usize, ::wheels::DataLayoutError> = { #len };
                let payload_len = payload_len?;
                payload_len.checked_add(1).ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)
            }
        } else {
            len
        }
    };
    let split_tag = tagged.then(|| quote! {
        let (first, out) = out.split_first_mut().ok_or(::wheels::DataLayoutError::OutputBufferTooSmall)?;
    });
    let encode = if all_unit && tagged {
        let tag = select_variant(&variants, |variant| {
            let tag = variant.tag;
            quote!(#tag)
        });
        quote! { *first = #tag; ::core::result::Result::Ok(out) }
    } else {
        select_variant(&variants, |variant| {
            let write_tag = variant.tag.map(|tag| quote!(*first = #tag;));
            let write_payload = match variant.payload {
                VariantPayload::Unit => quote!(::core::result::Result::Ok(out)),
                VariantPayload::Layout(_, Some(inline)) => {
                    inline.encoder.encode_to(&inline.encoder.encoded_len)
                }
                VariantPayload::Layout(_, None) => {
                    quote!(::wheels::layout::Encodable::encode_to(value, out))
                }
                VariantPayload::RemainderBytes => quote! {
                    let (payload, remaining) = out.split_at_mut_checked(value.len())
                        .ok_or(::wheels::DataLayoutError::OutputBufferTooSmall)?;
                    payload.copy_from_slice(value.as_slice());
                    ::core::result::Result::Ok(remaining)
                },
            };
            quote!(#write_tag #write_payload)
        })
    };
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
    let decoder = if read_prefix {
        let self_delimiting = if all_unit {
            quote!(true)
        } else {
            quote!({
                #[allow(unused_imports)]
                use ::wheels::layout::__enum_decode::ExactPayload as _;
                #(::wheels::layout::__enum_decode::Payload::<#payloads>::SELF_DELIMITING)&&*
            })
        };
        let tagged_decoder = quote! {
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
        };
        // Unit variants always support prefix decoding. A layout payload may need an exact frame.
        let exact_decoder = (!all_unit).then(|| quote! {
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
        });
        quote!(#tagged_decoder #exact_decoder)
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
    let len_check = (!tagged && variants.len() > 1).then(|| {
        quote! {
            const _: () = check_variant_lengths(&[#(#lengths),*]);
        }
    });
    let checks = comptime_checks(quote!(#(#placement_checks)* #len_check));
    let bounds = if all_unit || (!tagged && variants.len() == 1) {
        let width = lengths.first().cloned().unwrap_or(quote!(#header));
        quote! {
            impl ::wheels::layout::FixedSizeLayout for #name { const DATA_LEN: usize = #width; }
        }
    } else {
        let bound = |lengths: &[TokenStream], minimum: bool| {
            let len = if let [len] = lengths {
                len.clone()
            } else {
                quote!(::wheels::layout::__variant_len_bound(&[#(#lengths),*], #minimum))
            };
            if tagged {
                quote!((#len).saturating_add(1))
            } else {
                len
            }
        };
        let min = if payloads.len() < variants.len() {
            quote!(#header)
        } else {
            bound(&min_lens, true)
        };
        let max = if has_remainder {
            quote!(usize::MAX)
        } else {
            bound(&max_lens, false)
        };
        let residues = if has_remainder {
            quote!(::wheels::layout::LengthResidues::ANY)
        } else {
            let payloads = variants
                .iter()
                .map(|variant| match variant.payload.layout() {
                    Some(ty) => quote!(<#ty as ::wheels::layout::LayoutBounds>::LEN_RESIDUES),
                    None => quote!(::wheels::layout::LengthResidues::of(0)),
                });
            quote!(::wheels::layout::LengthResidues::union(&[#(#payloads),*]).shifted(#header))
        };
        quote! {
            impl ::wheels::layout::LayoutBounds for #name {
                const MIN_DATA_LEN: usize = #min;
                const MAX_DATA_LEN: usize = #max;
                const LEN_RESIDUES: ::wheels::layout::LengthResidues = #residues;
            }
        }
    };
    let view_definition = (!all_unit).then(|| {
        let doc = format!("Variants returned when decoding [`{name}`]. Borrowed payloads refer to the original input.");
        let non_exhaustive = input.attrs.iter().find(|attr| attr.path().is_ident("non_exhaustive"));
        let view_variants = variants.iter().map(|variant| {
            let id = variant.name;
            let docs = &variant.docs;
            let payload = match variant.payload {
                VariantPayload::Unit => quote!(),
                VariantPayload::Layout(ty, _) => quote!((<#ty as ::wheels::layout::Decodable>::View<'a>)),
                VariantPayload::RemainderBytes => quote!((&'a [u8])),
            };
            quote!(#(#docs)* #id #payload)
        });
        quote! {
            #[doc = #doc]
            #[derive(::core::fmt::Debug)]
            #non_exhaustive
            #vis enum #view<'a> { #(#view_variants,)* }
        }
    });
    let definitions = inline_payloads
        .iter()
        .flatten()
        .map(|inline| &inline.definition);
    let generated = quote! {
        #(#definitions)*
        #view_definition

        #layout_placement
        #checks
        impl ::wheels::layout::EnumLayout for #name {}
        impl ::wheels::layout::Encodable for #name {
            #[inline]
            fn encoded_len(&self) -> ::core::result::Result<usize, ::wheels::DataLayoutError> {
                #encoded_len
            }
            fn encode_to<'a>(
                &self, out: &'a mut [u8],
            ) -> ::core::result::Result<&'a mut [u8], ::wheels::DataLayoutError> {
                #split_tag
                #encode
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
    fn view_inherits_non_exhaustive_only_when_requested() {
        for attr in [quote!(), quote!(#[non_exhaustive])] {
            let input = syn::parse_quote!(#attr enum Request { Read(Index) });
            let output = expand(quote!(buffer_offset = any), input).unwrap();
            let file: syn::File = syn::parse2(output).unwrap();
            let view = file
                .items
                .iter()
                .find_map(|item| match item {
                    syn::Item::Enum(view) if view.ident == "RequestView" => Some(view),
                    _ => None,
                })
                .expect("generated RequestView");
            assert_eq!(
                view.attrs
                    .iter()
                    .any(|a| a.path().is_ident("non_exhaustive")),
                !attr.is_empty()
            );
        }
    }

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
    fn named_variants_require_one_layout_and_inherit_the_enum_offset() {
        for (variant, expected) in [
            (
                quote!(
                    #[fixed_offset_layout]
                    View { id: u8 }
                ),
                "would also generate `ActionView`",
            ),
            (
                quote!(
                    #[variable_offset_layout]
                    r#View { id: u8 }
                ),
                "would also generate `ActionView`",
            ),
            (
                quote!(Read { byte: u8 }),
                "choose #[fixed_offset_layout] or #[variable_offset_layout]",
            ),
            (
                quote!(
                    #[fixed_offset_layout]
                    #[fixed_offset_layout]
                    Read { byte: u8 }
                ),
                "choose exactly one layout",
            ),
            (
                quote!(
                    #[variable_offset_layout]
                    #[fixed_offset_layout]
                    Read { byte: u8 }
                ),
                "choose exactly one layout",
            ),
            (
                quote!(
                    #[variable_offset_layout(buffer_offset = any)]
                    Read { byte: u8 }
                ),
                "the enum determines",
            ),
            (
                quote!(
                    #[fixed_offset_layout]
                    Read(Byte)
                ),
                "only named variants",
            ),
            (
                quote!(#[fixed_offset_layout] Read { #[capacity = 0] items: Vec<u8> }),
                "requires a capacity",
            ),
            (
                quote!(#[variable_offset_layout] Read { items: Vec<u8> }),
                "require `#[flexible = N]`",
            ),
        ] {
            let input = syn::parse_quote!(enum Action { #variant });
            let err = expand(quote!(buffer_offset = any), input).unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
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
