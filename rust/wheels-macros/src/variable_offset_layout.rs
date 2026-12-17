use std::collections::{BTreeMap, BTreeSet};

use crate::common::{
    any_child_placement_assertion, comptime_checks, ensure_allow_dead_code, impl_where_clause,
    is_bool, is_string, option_inner, parse_value_kind, strip_field_attr, usize_lit, vec_inner,
    AccessMode, BufferOffset, FixedValueKind, StructEncoder, MAX_SUPPORTED_VEC_LEN,
};
use proc_macro2::Span;
use quote::{format_ident, quote};
use syn::{
    parse::Parser, punctuated::Punctuated, spanned::Spanned, Expr, ExprLit, Fields, Ident,
    ItemStruct, Lit, Meta, Token, Type,
};

pub(crate) const FIELD_ATTRIBUTES: &[&str] = &[
    "capacity",
    "extendable",
    "flexible",
    "remainder",
    "element_size",
];
const LAYOUT_NAME: &str = "variable_offset_layout";
const UNSUPPORTED_FIELD_MESSAGE: &str =
    "variable_offset_layout fields must be bool, Pubkey, integer primitives, fixed-size arrays of integer primitives, or Option<T> with a fixed-width payload";
const MAX_LEN_WIDTH: usize = 8;

/// Builds the encoder, decoder, and read-only view for a variable-offset layout.
pub(crate) fn expand_variable_offset_layout(
    attr: &str,
    input: &ItemStruct,
) -> syn::Result<proc_macro2::TokenStream> {
    expand_with_encoder(attr, input).map(|(layout, _)| layout)
}

pub(crate) fn expand_with_encoder(
    attr: &str,
    input: &ItemStruct,
) -> syn::Result<(proc_macro2::TokenStream, StructEncoder)> {
    let args = parse_args(attr)?;
    let mut emitted_input = input.clone();
    emitted_input
        .attrs
        .retain(|attr| !attr.path().is_ident("variable_offset_layout"));

    ensure_allow_dead_code(&mut emitted_input.attrs);

    let struct_name = &emitted_input.ident;
    let layout_placement = args.buffer_offset.layout_placement_impl(struct_name);
    let view_name = format_ident!("{}View", struct_name);
    let buffer_offset_validation = match args.buffer_offset {
        BufferOffset::Fixed(buffer_offset) => {
            let buffer_offset_lit = usize_lit(buffer_offset);
            quote! {
                if (bytes.as_ptr() as usize) % 8 != #buffer_offset_lit {
                    ::pinocchio_log::log!(
                        "bytes [ptr_mod_8={}] cannot be deserialized to {} which requires buffer_offset = {} from an 8-byte aligned base",
                        (bytes.as_ptr() as usize) % 8,
                        stringify!(#struct_name),
                        #buffer_offset_lit,
                    );
                    return Err(
                        ::wheels::DataLayoutError::InvalidBufferOffset,
                    );
                }
            }
        }
        BufferOffset::Any => quote!(),
    };

    let Fields::Named(fields) = &mut emitted_input.fields else {
        return Err(syn::Error::new_spanned(
            &emitted_input.fields,
            "variable_offset_layout requires named fields",
        ));
    };

    let mut offset = 0usize;

    let mut where_bounds = Vec::<proc_macro2::TokenStream>::new();
    let mut view_methods = Vec::new();
    let mut schema_checks = Vec::new();
    let mut validate_steps = Vec::new();
    let mut encoded_len_steps = Vec::new();
    let mut encode_steps = Vec::new();

    let mut min_datalen: Option<usize> = Some(0);
    let mut max_datalen: Option<usize> = Some(0);
    let mut min_datalen_expr = quote!();
    let mut max_datalen_expr = quote!();
    let mut update_maxmin_datalen =
        |(slot_min_len_expr, slot_min_len): SlotLen, (slot_max_len_expr, slot_max_len): SlotLen| {
            min_datalen = min_datalen.and_then(|len| slot_min_len.map(|slot_len| len + slot_len));
            max_datalen = max_datalen
                .and_then(|len| slot_max_len.map(|slot_len| len.saturating_add(slot_len)));
            if min_datalen_expr.is_empty() {
                min_datalen_expr = slot_min_len_expr;
                max_datalen_expr = slot_max_len_expr;
            } else {
                min_datalen_expr = quote!(#min_datalen_expr + #slot_min_len_expr);
                max_datalen_expr =
                    quote!(usize::saturating_add(#max_datalen_expr, #slot_max_len_expr));
            }
        };

    let mut field_offsets = vec![];
    let mut seen_variable_sized_field = false;
    let mut fixed_prefix_len = None;
    let mut variable_offset_count = 0usize;

    let mut implicit_option_index = 0usize;
    let field_layouts = fields
        .named
        .iter()
        .enumerate()
        .map(|(index, field)| {
            parse_field_layout(
                field,
                index + 1 == fields.named.len(),
                args.option_encoding,
                &mut implicit_option_index,
            )
        })
        .collect::<syn::Result<Vec<_>>>()?;
    let remainder_child = match field_layouts.last() {
        Some(FieldLayout::RemainderLayoutVec { ty }) => Some(ty),
        _ => None,
    };
    let has_remainder_vec = remainder_child.is_some()
        || matches!(field_layouts.last(), Some(FieldLayout::RemainderVec { .. }));
    let has_remainder_field = has_remainder_vec
        || matches!(
            field_layouts.last(),
            Some(
                FieldLayout::Value {
                    optional: OptionalKind::Remainder,
                    ..
                } | FieldLayout::FixedLayoutOption { tagged: false, .. }
                    | FieldLayout::NestedLayout {
                        remainder: true,
                        ..
                    }
            )
        );

    validate_struct_options(struct_name, &fields.named, &field_layouts, &args)?;
    validate_borrowed_field_alignment(&fields.named, &field_layouts, &args, &mut schema_checks)?;

    for (index, (field, field_layout)) in fields
        .named
        .iter_mut()
        .zip(field_layouts.iter())
        .enumerate()
    {
        let field_ident = field.ident.as_ref().expect("named field");
        let is_last = index + 1 == field_layouts.len();

        if let FieldLayout::FixedLayoutOption { ty, .. }
        | FieldLayout::Vec {
            elem: VecElementKind::FixedSizeLayout { ty },
            ..
        } = field_layout
        {
            let doc = format!("Field `{field_ident}`");
            let check = if matches!(
                field_layout,
                FieldLayout::FixedLayoutOption { tagged: true, .. }
            ) {
                quote!(let _ = ::wheels::layout::fixed_data_len::<#ty>();)
            } else {
                let message =
                    format!("field `{field_ident}` requires a nonzero encoded payload size");
                quote!(assert!(::wheels::layout::fixed_data_len::<#ty>() > 0, #message);)
            };
            schema_checks.push(quote! {
                #[doc = #doc]
                const _: () = { #check };
            });
        }
        if let FieldLayout::RemainderLayoutVec { ty } = field_layout {
            let doc = format!("Field `{field_ident}`");
            let message = format!("remainder vector `{field_ident}` requires elements with a positive minimum encoded length");
            schema_checks.push(quote! {
                #[doc = #doc]
                const _: () = assert!(<#ty as ::wheels::layout::LayoutBounds>::MIN_DATA_LEN > 0, #message);
            });
        }
        if args.buffer_offset == BufferOffset::Any {
            match field_layout {
                FieldLayout::FixedLayoutOption { ty, .. }
                | FieldLayout::NestedLayout { ty, .. }
                | FieldLayout::RemainderLayoutVec { ty }
                | FieldLayout::Vec {
                    elem:
                        VecElementKind::FixedSizeLayout { ty }
                        | VecElementKind::VariableSizeLayout { ty },
                    ..
                } => schema_checks.push(any_child_placement_assertion(ty, field_ident)),
                _ => {}
            }
        } else if let (
            BufferOffset::Fixed(base),
            FieldLayout::FixedLayoutOption { ty, .. }
            | FieldLayout::NestedLayout { ty, .. }
            | FieldLayout::RemainderLayoutVec { ty }
            | FieldLayout::Vec {
                elem:
                    VecElementKind::FixedSizeLayout { ty } | VecElementKind::VariableSizeLayout { ty },
                ..
            },
        ) = (args.buffer_offset, field_layout)
        {
            let (header_bytes, is_vector) = match field_layout {
                FieldLayout::Vec { flexible, .. } => (flexible.len_width, true),
                FieldLayout::RemainderLayoutVec { .. } => (0, true),
                FieldLayout::FixedLayoutOption { tagged, .. } => (usize::from(*tagged), false),
                _ => (0, false),
            };
            let message = if is_vector {
                format!("field `{field_ident}` cannot guarantee the declared buffer offset of its first entry")
            } else {
                format!("field `{field_ident}` places its child at an incompatible buffer offset")
            };
            let stride_check = is_vector.then(|| {
                let child = quote!(#ty);
                let bounds = quote!(<#ty as ::wheels::layout::LayoutBounds>);
                let (valid, reason) = if matches!(field_layout, FieldLayout::RemainderLayoutVec { .. }) {
                    (quote!(matches!(#bounds::FIXED_DATA_LEN, ::core::option::Option::Some(width) if width.is_multiple_of(8))),
                        "a remainder vector requires a known encoded width divisible by 8")
                } else {
                    (quote!(matches!(#bounds::LEN_RESIDUES.single_modulo(8), ::core::option::Option::Some(0))),
                        "every possible encoded row width must be divisible by 8")
                };
                let message = format!("field `{field_ident}` cannot preserve the buffer offset of `{child}` for the second entry: {reason}");
                quote!(assert!(#valid, #message);)
            });
            let (field_starts, children) = possible_start_residues(&field_layouts[..index], 8);
            let child_offsets = field_starts.iter().map(|start| {
                offset_after_children(base + start + header_bytes, &children, 8, &message)
            });
            let doc = format!("Field `{field_ident}`");
            schema_checks.push(quote! {
                #[doc = #doc]
                const _: () = {
                    if let ::core::option::Option::Some(required) = <#ty as ::wheels::layout::LayoutPlacement>::BUFFER_OFFSET {
                        assert!(#(required == #child_offsets)&&*, #message);
                        #stride_check
                    }
                };
            });
        }

        strip_field_attr(&mut field.attrs, FIELD_ATTRIBUTES);

        if seen_variable_sized_field {
            field_offsets.push(FieldOffset::VariableOffset {
                index: variable_offset_count,
            });
            variable_offset_count += 1;
        } else {
            field_offsets.push(FieldOffset::FixedOffset { offset });
        }

        let slot_minmax_len = field_layout.slot_minmax_len();
        let requires_runtime_validation = seen_variable_sized_field || slot_minmax_len.is_err();
        match slot_minmax_len {
            Ok((slot_len_expr, slot_len)) => {
                offset += slot_len.expect("fixed fields have known lengths");
                update_maxmin_datalen((slot_len_expr.clone(), slot_len), (slot_len_expr, slot_len));
            }
            Err(((slot_min_len_expr, slot_min_len), (slot_max_len_expr, slot_max_len))) => {
                fixed_prefix_len.get_or_insert(offset);
                seen_variable_sized_field = true;
                update_maxmin_datalen(
                    (slot_min_len_expr, slot_min_len),
                    (slot_max_len_expr, slot_max_len),
                );
            }
        }

        let cache_offset = match field_offsets.last().expect("current field offset") {
            FieldOffset::FixedOffset { .. } => quote!(),
            FieldOffset::VariableOffset { index, .. } => {
                let index = usize_lit(*index);
                quote!(field_offsets[#index] = offset;)
            }
        };
        if requires_runtime_validation {
            let validate_step = field_layout.gen_validate_step(struct_name, field_ident);
            validate_steps.push(quote! {
                #cache_offset
                #validate_step
            });
        }
        let binding = StructEncoder::binding(index);
        encoded_len_steps.push(field_layout.gen_encoded_len_step(field_ident, &binding));
        encode_steps.push(field_layout.gen_field_encode_step(&binding));
        view_methods.push(field_layout.gen_view_methods(
            struct_name,
            field_ident,
            field_offsets.last().expect("current field offset"),
            (!is_last).then_some(variable_offset_count),
        )?);

        if let Some(bound) = field_layout.bound() {
            where_bounds.push(bound);
        }
    }

    if fields.named.is_empty() {
        min_datalen_expr = quote!(0usize);
        max_datalen_expr = quote!(0usize);
    }
    if has_remainder_vec {
        max_datalen = None;
        max_datalen_expr = quote!(usize::MAX);
    }

    let where_clause = impl_where_clause(&where_bounds);
    let fixed_prefix_len = fixed_prefix_len.unwrap_or(offset);
    let fixed_prefix_len_lit = usize_lit(fixed_prefix_len);
    let fixed_prefix_validation = if fixed_prefix_len == 0 {
        quote!()
    } else {
        quote! {
            if bytes.len() < #fixed_prefix_len_lit {
                ::pinocchio_log::log!(
                    "Truncated fixed prefix for {}: need {} bytes, have {}",
                    stringify!(#struct_name),
                    #fixed_prefix_len_lit,
                    bytes.len(),
                );
                return Err(::wheels::DataLayoutError::TruncatedPayload);
            }
        }
    };
    let implicit_len_helpers =
        implicit_len_helpers(min_datalen.unwrap_or(0), &fields.named, &field_layouts)?;
    let implicit_len_validation = implicit_len_validation(
        struct_name,
        min_datalen.unwrap_or(0),
        &fields.named,
        &field_layouts,
    )?;

    let public_len_const = public_len_const(
        min_datalen_expr.clone(),
        min_datalen,
        max_datalen_expr.clone(),
        max_datalen,
        &field_layouts,
    )?;
    let data_len_validation =
        data_len_validation(struct_name, min_datalen, max_datalen, &field_layouts)?;
    // Implicit options infer presence from total length, so prefix decoding
    // remains exact-slice only until a framing policy is chosen.
    let implicit_options = args.option_encoding == StructOptionEncoding::Implicit;
    let prefix_len_validation = if implicit_options {
        quote! {
            #data_len_validation
            #implicit_len_validation
        }
    } else {
        quote!()
    };
    let remainder_count_field = remainder_child.map(|_| quote!(remainder_count: usize,));
    // When the view stores only bytes, the parent's validated frame is enough to rebuild it.
    let validated_view = (variable_offset_count == 0 && remainder_child.is_none()).then(|| {
        let method = if implicit_options || has_remainder_field {
            quote!(view_from_validated)
        } else {
            quote!(view_from_validated_frame)
        };
        quote! {
            #[inline(always)]
            unsafe fn #method(bytes: &[u8]) -> Self::View<'_> {
                #view_name { bytes, field_offsets: [] }
            }
        }
    });
    let variable_offset_count = usize_lit(variable_offset_count);
    let decodable_impl = if implicit_options {
        quote! {
            impl ::wheels::layout::Decodable for #struct_name {
                type View<'a> = #view_name<'a>;

                #[inline(always)]
                fn decode<'a>(
                    bytes: &'a [u8]
                ) -> core::result::Result<Self::View<'a>, ::wheels::DataLayoutError> {
                    let (encoded_len, field_offsets) = Self::__validate_prefix(bytes)?;
                    if encoded_len != bytes.len() {
                        return Err(::wheels::DataLayoutError::InvalidDataLength);
                    }
                    Ok(#view_name { bytes, field_offsets })
                }

                #validated_view
            }
        }
    } else if has_remainder_field {
        let remainder_count = remainder_child.map(|ty| quote! {
            remainder_count: ::wheels::layout::VariableLayoutSlice::<#ty>::count_remainder(&bytes[_prefix_len..])?,
        });
        quote! {
            impl ::wheels::layout::Decodable for #struct_name {
                type View<'a> = #view_name<'a>;

                #[inline(always)]
                fn decode<'a>(
                    bytes: &'a [u8]
                ) -> core::result::Result<Self::View<'a>, ::wheels::DataLayoutError> {
                    let (_prefix_len, field_offsets) = Self::__validate_prefix(bytes)?;
                    Ok(#view_name { bytes, field_offsets, #remainder_count })
                }

                #validated_view
            }
        }
    } else {
        quote! {
            impl ::wheels::layout::PrefixDecodable for #struct_name {
                type View<'a> = #view_name<'a>;

                #[inline(always)]
                fn decode_prefix<'a>(
                    bytes: &'a [u8]
                ) -> core::result::Result<(Self::View<'a>, &'a [u8]), ::wheels::DataLayoutError> {
                    let (encoded_len, field_offsets) = Self::__validate_prefix(bytes)?;
                    // SAFETY: validation guarantees that the complete encoded
                    // prefix is within `bytes`.
                    let (bytes, remaining) = unsafe {
                        bytes.split_at_unchecked(encoded_len)
                    };
                    Ok((#view_name { bytes, field_offsets }, remaining))
                }

                #validated_view
            }
        }
    };
    let fixed_size_layout_impl = match exact_data_lens(&field_layouts) {
        Some(exact_lens) if exact_lens.len() == 1 => quote! {
            impl ::wheels::layout::FixedSizeLayout for #struct_name {
                const DATA_LEN: usize = #struct_name::DATA_LEN;
                const ALLOWS_FIXED_OFFSET_SLOT: bool = <Self as ::wheels::layout::DataLayoutKind>::IS_FIXED;
            }
        },
        _ => quote!(),
    };
    let layout_bounds_impl = match exact_data_lens(&field_layouts) {
        Some(exact_lens) if exact_lens.len() == 1 => quote!(),
        _ => {
            let (residues, children) = possible_start_residues(&field_layouts, 8);
            let set = quote!(::wheels::layout::LengthResidues);
            let lengths = if residues.len() == 8 {
                quote!(#set::ANY)
            } else {
                quote!(#set::union(&[#(#set::of(#residues)),*]) #(.plus(#children))*)
            };
            quote! {
                impl ::wheels::layout::LayoutBounds for #struct_name {
                    const MIN_DATA_LEN: usize = #struct_name::__MIN_DATA_LEN;
                    const MAX_DATA_LEN: usize = #struct_name::__MAX_DATA_LEN;
                    const LEN_RESIDUES: #set = #lengths;
                }
            }
        }
    };

    let checks = comptime_checks(quote!(#(#schema_checks)*));
    let encoder = StructEncoder::new(
        struct_name,
        quote! {
            let mut len = 0usize;
            #(#encoded_len_steps)*
            Ok(len)
        },
        quote! {
            let mut offset = 0usize;
            #(#encode_steps)*
        },
    );
    let encodable_impl = encoder.impl_for_struct(fields);
    let layout = quote! {
        #emitted_input
        #layout_placement
        impl ::wheels::layout::DataLayoutKind for #struct_name {
            const IS_FIXED: bool = false;
        }
        #checks

        impl #struct_name {
            const __MIN_DATA_LEN: usize = #min_datalen_expr;
            const __MAX_DATA_LEN: usize = #max_datalen_expr;

            #public_len_const

            #[inline(always)]
            fn __validate_prefix(
                bytes: &[u8],
            ) -> core::result::Result<
                (usize, [usize; #variable_offset_count]),
                ::wheels::DataLayoutError,
            > {
                #buffer_offset_validation

                #prefix_len_validation
                #fixed_prefix_validation

                let mut offset = #fixed_prefix_len_lit;
                let mut field_offsets = [0usize; #variable_offset_count];
                #(#validate_steps)*

                Ok((offset, field_offsets))
            }

            fn __prefix_list_end<T>(
                bytes: &[u8],
                data_offset: usize,
                len: usize,
            ) -> core::result::Result<usize, ::wheels::DataLayoutError>
            where
                T: ::wheels::layout::PrefixDecodable,
            {
                let mut remaining = &bytes[data_offset..];
                for _ in 0..len {
                    let before_len = remaining.len();
                    let (_, next) = T::decode_prefix(remaining)?;
                    if next.len() >= before_len {
                        return Err(::wheels::DataLayoutError::InvalidDataLength);
                    }
                    remaining = next;
                }
                Ok(bytes.len() - remaining.len())
            }

            #implicit_len_helpers
        }

        #encodable_impl

        #decodable_impl

        #fixed_size_layout_impl

        #layout_bounds_impl

        #[allow(dead_code)]
        #[derive(Debug)]
        pub struct #view_name<'a> {
            bytes: &'a [u8],
            field_offsets: [usize; #variable_offset_count],
            #remainder_count_field
        }

        impl<'a> #view_name<'a> #where_clause {
            pub fn bytes(&self) -> &'a [u8] {
                self.bytes
            }

            #(#view_methods)*
        }
    };
    Ok((layout, encoder))
}

/// How the generated view finds a field in the encoded record.
enum FieldOffset {
    /// Every earlier field has a fixed size, so the macro knows the starting byte.
    /// For example, a vector immediately after an initial `version: u8` starts at byte 1.
    FixedOffset { offset: usize },

    /// An earlier field can change size, so the decoder works out how many bytes to skip.
    /// For example, the offset of `amount: u64` after a `Vec<u8>` depends on the element count.
    VariableOffset { index: usize },
}

impl FieldOffset {
    fn fixed_offset(&self) -> Option<usize> {
        match self {
            Self::FixedOffset { offset } => Some(*offset),
            Self::VariableOffset { .. } => None,
        }
    }

    fn view_expr(&self) -> proc_macro2::TokenStream {
        match self {
            Self::FixedOffset { offset } => {
                let offset = usize_lit(*offset);
                quote!(#offset)
            }
            Self::VariableOffset { index } => {
                let index = usize_lit(*index);
                quote!(self.field_offsets[#index])
            }
        }
    }
}

/// What a field stores in a variable-offset layout.
#[derive(Clone)]
enum FieldLayout {
    /// A built-in value, possibly wrapped in `Option`.
    ///
    /// - `enabled: bool`
    /// - `delegate: Option<Pubkey>`
    Value {
        value: FixedValueKind,
        optional: OptionalKind,
    },

    /// A child struct or enum, such as `header: Header`. A final
    /// `#[remainder]` field supplies the child with its exact frame.
    NestedLayout { ty: Type, remainder: bool },

    /// An option containing a fixed-size child layout. In the tagged form,
    /// `Some` stores the child immediately after the tag. A final `#[remainder]`
    /// option omits the tag.
    ///
    /// - `config: Option<AccountConfig>`
    FixedLayoutOption { ty: Type, tagged: bool },

    /// A vector that stores a count followed by exactly that many elements.
    ///
    /// - `#[flexible = 1] payload: Vec<u8>` uses a one-byte count.
    Vec {
        elem: VecElementKind,
        flexible: Flexible,
    },

    /// A final vector whose elements occupy the complete remaining buffer.
    ///
    /// - `#[remainder] payload: Vec<u8>` stores no length header.
    RemainderVec { elem: FixedValueKind },

    /// A final headerless vector of self-delimiting child records.
    RemainderLayoutVec { ty: Type },
}

/// How a variable-offset layout reads the elements of a vector.
#[derive(Clone)]
enum VecElementKind {
    /// A built-in type. For example, the getter for `samples: Vec<u16>` returns `&[u16]`.
    FixedValue(FixedValueKind),

    /// A child layout whose entries each occupy `T::DATA_LEN` bytes.
    ///
    /// - `#[flexible = 1] #[element_size = fixed] entries: Vec<FixedVerifierEntry>`
    FixedSizeLayout { ty: Type },

    /// A child layout whose entries can differ in size. Decoding one entry finds the next.
    ///
    /// - `#[flexible = 1] #[element_size = variable] entries: Vec<PrefixEntry>`
    VariableSizeLayout { ty: Type },
}

impl VecElementKind {
    fn ty(&self) -> &Type {
        match self {
            Self::FixedValue(value) => value.ty(),
            Self::FixedSizeLayout { ty } | Self::VariableSizeLayout { ty } => ty,
        }
    }

    fn size_expr(&self) -> proc_macro2::TokenStream {
        match self {
            Self::FixedValue(value) => value.size_expr(),
            Self::FixedSizeLayout { ty } => {
                quote!(::wheels::layout::fixed_data_len::<#ty>())
            }
            Self::VariableSizeLayout { ty } => {
                quote!(<#ty as ::wheels::layout::LayoutBounds>::MAX_DATA_LEN)
            }
        }
    }

    fn known_size(&self) -> Option<usize> {
        match self {
            Self::FixedValue(value) => Some(value.size()),
            Self::FixedSizeLayout { .. } | Self::VariableSizeLayout { .. } => None,
        }
    }

    fn borrowed_slice_alignment(&self) -> Option<usize> {
        match self {
            Self::FixedValue(value) => Some(value.align()),
            Self::FixedSizeLayout { .. } | Self::VariableSizeLayout { .. } => None,
        }
    }

    fn needs_pod_bound(&self) -> bool {
        match self {
            Self::FixedValue(value) => value.needs_pod_bound(),
            Self::FixedSizeLayout { .. } | Self::VariableSizeLayout { .. } => false,
        }
    }
}

/// How the decoder knows whether a built-in field is present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptionalKind {
    /// A required field, such as `amount: u64`, is always present.
    No,

    /// The first byte is `0` for `None` or `1` followed by the value for `Some`.
    Tagged,

    /// The decoder infers which options are present from the record length.
    /// The index identifies this field's bit in the mask computed by the decoder.
    Implicit(usize),

    /// A final `#[remainder]` field is present when bytes remain after the preceding fields.
    Remainder,
}

type SlotLen = (proc_macro2::TokenStream, Option<usize>);
type SlotMinMaxLen = Result<SlotLen, (SlotLen, SlotLen)>;

impl FieldLayout {
    fn slot_minmax_len(&self) -> SlotMinMaxLen {
        match self {
            Self::Value { value, optional } => {
                let value_size_expr = value.size_expr();
                match optional {
                    OptionalKind::No => Ok((value_size_expr, Some(value.size()))),
                    OptionalKind::Tagged => Err((
                        (quote!(1), Some(1)),
                        (quote!((1 + #value_size_expr)), Some(1 + value.size())),
                    )),
                    OptionalKind::Implicit(_) | OptionalKind::Remainder => {
                        Err(((quote!(0), Some(0)), (value_size_expr, Some(value.size()))))
                    }
                }
            }
            Self::NestedLayout { ty, .. } => Err((
                (
                    quote!(<#ty as ::wheels::layout::LayoutBounds>::MIN_DATA_LEN),
                    None,
                ),
                (
                    quote!(<#ty as ::wheels::layout::LayoutBounds>::MAX_DATA_LEN),
                    None,
                ),
            )),
            Self::FixedLayoutOption { ty, tagged } => {
                let header = usize::from(*tagged);
                let width = quote!(::wheels::layout::fixed_data_len::<#ty>());
                Err((
                    (quote!(#header), Some(header)),
                    (quote!(#header + #width), None),
                ))
            }
            Self::Vec { elem, flexible } => {
                let elem_size_expr = elem.size_expr();
                let len_width_lit = usize_lit(flexible.len_width);
                let capacity = flexible.capacity();
                let capacity_lit = usize_lit(capacity);
                Err((
                    (quote!(#len_width_lit), Some(flexible.len_width)),
                    (
                        quote!(usize::saturating_mul(#capacity_lit, #elem_size_expr).saturating_add(#len_width_lit)),
                        elem.known_size().map(|size| {
                            capacity
                                .saturating_mul(size)
                                .saturating_add(flexible.len_width)
                        }),
                    ),
                ))
            }
            Self::RemainderVec { .. } | Self::RemainderLayoutVec { .. } => {
                Err(((quote!(0usize), Some(0)), (quote!(usize::MAX), None)))
            }
        }
    }

    fn gen_encoded_len_step(
        &self,
        field_ident: &Ident,
        binding: &Ident,
    ) -> proc_macro2::TokenStream {
        match self {
            Self::Value { value, optional } => {
                let value_size = usize_lit(value.size());
                match optional {
                    OptionalKind::No => quote! {
                        len += #value_size;
                    },
                    OptionalKind::Tagged => quote! {
                        len += if #binding.is_some() { 1 + #value_size } else { 1 };
                    },
                    OptionalKind::Implicit(_) | OptionalKind::Remainder => quote! {
                        len += if #binding.is_some() { #value_size } else { 0 };
                    },
                }
            }
            Self::NestedLayout { .. } => quote! {
                len = len.checked_add(::wheels::layout::Encodable::encoded_len(#binding)?)
                    .ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)?;
            },
            Self::FixedLayoutOption { ty, tagged } => {
                let header = usize::from(*tagged);
                quote! {
                    len += #header;
                    if #binding.is_some() {
                        len += ::wheels::layout::fixed_data_len::<#ty>();
                    }
                }
            }
            Self::Vec { elem, flexible } => {
                let len_width = usize_lit(flexible.len_width);
                let capacity = usize_lit(flexible.capacity());
                match elem {
                    VecElementKind::VariableSizeLayout { .. } => quote! {
                        let field_len = #binding.len();
                        if field_len > #capacity {
                            ::pinocchio_log::log!(
                                "Cannot encode field {}: len {} exceeds max {}",
                                stringify!(#field_ident),
                                field_len,
                                #capacity,
                            );
                            return Err(::wheels::DataLayoutError::LengthExceedsCapacity);
                        }
                        len = len
                            .checked_add(#len_width)
                            .ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)?;
                        for value in #binding.iter() {
                            len = len
                                .checked_add(::wheels::layout::Encodable::encoded_len(value)?)
                                .ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)?;
                        }
                    },
                    _ => {
                        let elem_size = elem.size_expr();
                        quote! {
                            let field_len = #binding.len();
                            if field_len > #capacity {
                                ::pinocchio_log::log!(
                                    "Cannot encode field {}: len {} exceeds max {}",
                                    stringify!(#field_ident),
                                    field_len,
                                    #capacity,
                                );
                                return Err(::wheels::DataLayoutError::LengthExceedsCapacity);
                            }
                            len += #len_width + field_len * #elem_size;
                        }
                    }
                }
            }
            Self::RemainderLayoutVec { .. } => quote! {
                for value in #binding {
                    len = len.checked_add(::wheels::layout::Encodable::encoded_len(value)?)
                        .ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)?;
                }
            },
            Self::RemainderVec { elem } => {
                let elem_size = elem.size_expr();
                quote! {
                    len = len
                        .checked_add(
                            #binding
                                .len()
                                .checked_mul(#elem_size)
                                .ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)?,
                        )
                        .ok_or(::wheels::DataLayoutError::LengthExceedsCapacity)?;
                }
            }
        }
    }

    fn gen_validate_step(
        &self,
        struct_name: &Ident,
        field_ident: &Ident,
    ) -> proc_macro2::TokenStream {
        let field_name = field_ident.to_string();

        match self {
            Self::Value { value, optional } => {
                let value_size = usize_lit(value.size());
                let value_align = usize_lit(value.align());
                let alignment_check = if matches!(value.access_mode(), AccessMode::Ref)
                    && value.align() > 1
                {
                    quote! {
                        if !bytes.as_ptr().wrapping_add(data_offset).addr().is_multiple_of(#value_align) {
                            ::pinocchio_log::log!(
                                "Invalid alignment for field {}: payload starts at offset {}, expected {}-byte alignment",
                                #field_name,
                                data_offset,
                                #value_align,
                            );
                            return Err(::wheels::DataLayoutError::InvalidFieldAlignment);
                        }
                    }
                } else {
                    quote!()
                };

                match optional {
                    OptionalKind::No => quote! {
                        let data_offset = offset;
                        #alignment_check
                        let end = data_offset + #value_size;
                        if end > bytes.len() {
                            ::pinocchio_log::log!(
                                "Truncated payload for field {}: need {} bytes, have {}",
                                #field_name,
                                end,
                                bytes.len(),
                            );
                            return Err(::wheels::DataLayoutError::TruncatedPayload);
                        }
                        offset = end;
                    },
                    OptionalKind::Tagged => quote! {
                        if offset >= bytes.len() {
                            ::pinocchio_log::log!(
                                "Missing Option tag for field {} at offset {}",
                                #field_name,
                                offset,
                            );
                            return Err(::wheels::DataLayoutError::MissingOptionTag);
                        }

                        match bytes[offset] {
                            0 => {
                                offset += 1;
                            }
                            1 => {
                                let data_offset = offset + 1;
                                #alignment_check
                                let end = data_offset + #value_size;
                                if end > bytes.len() {
                                    ::pinocchio_log::log!(
                                        "Truncated payload for field {}: need {} bytes, have {}",
                                        #field_name,
                                        end,
                                        bytes.len(),
                                    );
                                    return Err(::wheels::DataLayoutError::TruncatedPayload);
                                }
                                offset = end;
                            }
                            tag => {
                                ::pinocchio_log::log!(
                                    "Invalid Option tag for field {}: tag = {}",
                                    #field_name,
                                    tag,
                                );
                                return Err(::wheels::DataLayoutError::InvalidOptionTag);
                            }
                        }
                    },
                    OptionalKind::Remainder => {
                        validate_remainder_option(quote!(#value_size), quote!())
                    }
                    OptionalKind::Implicit(bit_index) => {
                        let bit_index = usize_lit(*bit_index);
                        quote! {
                            if #struct_name::__implicit_option_present_for_len(bytes.len(), #bit_index) {
                                // The layout's placement check already proves alignment for this untagged payload.
                                let data_offset = offset;
                                let end = data_offset + #value_size;
                                if end > bytes.len() {
                                    ::pinocchio_log::log!(
                                        "Truncated payload for field {}: need {} bytes, have {}",
                                        #field_name,
                                        end,
                                        bytes.len(),
                                    );
                                    return Err(::wheels::DataLayoutError::TruncatedPayload);
                                }
                                offset = end;
                            }
                        }
                    }
                }
            }
            Self::NestedLayout {
                ty,
                remainder: true,
            } => quote! {
                <#ty as ::wheels::layout::Decodable>::decode(&bytes[offset..])?;
                offset = bytes.len();
            },
            Self::NestedLayout {
                ty,
                remainder: false,
            } => quote! {
                let payload = &bytes[offset..];
                let (_, remaining) = <#ty as ::wheels::layout::PrefixDecodable>::decode_prefix(payload)?;
                if remaining.len() > payload.len() {
                    return Err(::wheels::DataLayoutError::InvalidDataLength);
                }
                offset = bytes.len() - remaining.len();
            },
            Self::FixedLayoutOption { ty, tagged: false } => validate_remainder_option(
                quote!(::wheels::layout::fixed_data_len::<#ty>()),
                quote!(<#ty as ::wheels::layout::Decodable>::decode(&bytes[offset..])?;),
            ),
            Self::FixedLayoutOption { ty, tagged: true } => quote! {
                if offset >= bytes.len() {
                    ::pinocchio_log::log!(
                        "Missing Option tag for field {} at offset {}",
                        #field_name,
                        offset,
                    );
                    return Err(::wheels::DataLayoutError::MissingOptionTag);
                }

                match bytes[offset] {
                    0 => {
                        offset += 1;
                    }
                    1 => {
                        let data_offset = offset + 1;
                        let end = data_offset
                            + ::wheels::layout::fixed_data_len::<#ty>();
                        if end > bytes.len() {
                            ::pinocchio_log::log!(
                                "Truncated payload for field {}: need {} bytes, have {}",
                                #field_name,
                                end,
                                bytes.len(),
                            );
                            return Err(::wheels::DataLayoutError::TruncatedPayload);
                        }
                        let _ = <#ty as ::wheels::layout::Decodable>::decode(
                            &bytes[data_offset..end],
                        )?;
                        offset = end;
                    }
                    tag => {
                        ::pinocchio_log::log!(
                            "Invalid Option tag for field {}: tag = {}",
                            #field_name,
                            tag,
                        );
                        return Err(::wheels::DataLayoutError::InvalidOptionTag);
                    }
                }
            },
            Self::Vec { elem, flexible } => {
                let len_width_lit = usize_lit(flexible.len_width);
                let len_expr = read_len_expr(quote!(bytes), quote!(offset), flexible.len_width);
                match elem {
                    VecElementKind::VariableSizeLayout { ty } => quote! {
                        let data_offset = offset + #len_width_lit;
                        if data_offset > bytes.len() {
                            ::pinocchio_log::log!(
                                "Missing length header for field {} at offset {}",
                                #field_name,
                                offset,
                            );
                            return Err(::wheels::DataLayoutError::MissingLengthHeader);
                        }

                        let len = #len_expr;
                        if len > bytes.len() - data_offset {
                            ::pinocchio_log::log!(
                                "Truncated Vec payload for field {}: declared {} entries but only {} payload bytes remain",
                                #field_name,
                                len,
                                bytes.len() - data_offset,
                            );
                            return Err(::wheels::DataLayoutError::TruncatedVectorPayload);
                        }
                        offset = Self::__prefix_list_end::<#ty>(bytes, data_offset, len)?;
                    },
                    _ => {
                        let elem_size = elem.size_expr();
                        let available_len = if elem.known_size() == Some(1) {
                            quote!(bytes.len() - data_offset)
                        } else {
                            quote!((bytes.len() - data_offset) / #elem_size)
                        };
                        let alignment_check = match elem.borrowed_slice_alignment() {
                            Some(align) if align > 1 => {
                                let elem_align = usize_lit(align);
                                quote! {
                                    if len != 0 && !bytes.as_ptr().wrapping_add(data_offset).addr().is_multiple_of(#elem_align) {
                                        ::pinocchio_log::log!(
                                            "Invalid alignment for field {}: element data starts at offset {}, expected {}-byte alignment",
                                            #field_name,
                                            data_offset,
                                            #elem_align,
                                        );
                                        return Err(::wheels::DataLayoutError::InvalidFieldAlignment);
                                    }
                                }
                            }
                            _ => quote!(),
                        };
                        let element_validation = match elem {
                            VecElementKind::FixedValue(_) => quote!(),
                            VecElementKind::FixedSizeLayout { ty } => quote! {
                                let _ = ::wheels::layout::FixedLayoutSlice::<#ty>::new(
                                    &bytes[data_offset..end],
                                )?;
                            },
                            VecElementKind::VariableSizeLayout { .. } => unreachable!(),
                        };
                        quote! {
                            let data_offset = offset + #len_width_lit;
                            if data_offset > bytes.len() {
                                ::pinocchio_log::log!(
                                    "Missing length header for field {} at offset {}",
                                    #field_name,
                                    offset,
                                );
                                return Err(::wheels::DataLayoutError::MissingLengthHeader);
                            }

                            let len = #len_expr;
                            #alignment_check

                            let available_len = #available_len;
                            if len > available_len {
                                ::pinocchio_log::log!(
                                    "Truncated Vec payload for field {}: declared {} elements but only {} fit",
                                    #field_name,
                                    len,
                                    available_len,
                                );
                                return Err(::wheels::DataLayoutError::TruncatedVectorPayload);
                            }
                            let end = data_offset + len * #elem_size;

                            #element_validation
                            offset = end;
                        }
                    }
                }
            }
            // Exact decoding validates the tail and saves its element count in the view.
            Self::RemainderLayoutVec { .. } => quote!(),
            Self::RemainderVec { elem } => {
                let elem_size = usize_lit(elem.size());
                let alignment_check = if elem.align() > 1 {
                    let elem_align = usize_lit(elem.align());
                    quote! {
                        if offset != bytes.len() && !bytes.as_ptr().wrapping_add(offset).addr().is_multiple_of(#elem_align) {
                            ::pinocchio_log::log!(
                                "Invalid alignment for field {}: element data starts at offset {}, expected {}-byte alignment",
                                #field_name,
                                offset,
                                #elem_align,
                            );
                            return Err(::wheels::DataLayoutError::InvalidFieldAlignment);
                        }
                    }
                } else {
                    quote!()
                };
                let element_width_check = if elem.size() == 1 {
                    quote!()
                } else {
                    quote! {
                        if !(bytes.len() - offset).is_multiple_of(#elem_size) {
                            ::pinocchio_log::log!(
                                "Invalid remainder for field {}: {} bytes do not contain whole {}-byte elements",
                                #field_name,
                                bytes.len() - offset,
                                #elem_size,
                            );
                            return Err(::wheels::DataLayoutError::TruncatedVectorPayload);
                        }
                    }
                };
                quote! {
                    #alignment_check
                    #element_width_check
                    offset = bytes.len();
                }
            }
        }
    }

    fn gen_field_encode_step(&self, binding: &Ident) -> proc_macro2::TokenStream {
        match self {
            Self::Value { value, optional } => {
                let value_size = usize_lit(value.size());
                match optional {
                    OptionalKind::No => match value {
                        FixedValueKind::Bool { .. } => quote! {
                            bytes[offset] = u8::from(*#binding);
                            offset += 1;
                        },
                        FixedValueKind::Pubkey { .. } => quote! {
                            bytes[offset..offset + #value_size]
                                .copy_from_slice(core::convert::AsRef::<[u8]>::as_ref(#binding));
                            offset += #value_size;
                        },
                        _ => quote! {
                            bytes[offset..offset + #value_size]
                                .copy_from_slice(::bytemuck::bytes_of(#binding));
                            offset += #value_size;
                        },
                    },
                    OptionalKind::Tagged => match value {
                        FixedValueKind::Bool { .. } => quote! {
                            if let core::option::Option::Some(value) = #binding {
                                bytes[offset] = 1;
                                bytes[offset + 1] = u8::from(*value);
                                offset += 2;
                            } else {
                                bytes[offset] = 0;
                                offset += 1;
                            }
                        },
                        FixedValueKind::Pubkey { .. } => quote! {
                            if let core::option::Option::Some(value) = #binding {
                                bytes[offset] = 1;
                                bytes[offset + 1..offset + 1 + #value_size]
                                    .copy_from_slice(core::convert::AsRef::<[u8]>::as_ref(value));
                                offset += 1 + #value_size;
                            } else {
                                bytes[offset] = 0;
                                offset += 1;
                            }
                        },
                        _ => quote! {
                            if let core::option::Option::Some(value) = #binding {
                                bytes[offset] = 1;
                                bytes[offset + 1..offset + 1 + #value_size]
                                    .copy_from_slice(::bytemuck::bytes_of(value));
                                offset += 1 + #value_size;
                            } else {
                                bytes[offset] = 0;
                                offset += 1;
                            }
                        },
                    },
                    OptionalKind::Implicit(_) | OptionalKind::Remainder => match value {
                        FixedValueKind::Bool { .. } => quote! {
                            if let core::option::Option::Some(value) = #binding {
                                bytes[offset] = u8::from(*value);
                                offset += 1;
                            }
                        },
                        FixedValueKind::Pubkey { .. } => quote! {
                            if let core::option::Option::Some(value) = #binding {
                                bytes[offset..offset + #value_size]
                                    .copy_from_slice(core::convert::AsRef::<[u8]>::as_ref(value));
                                offset += #value_size;
                            }
                        },
                        _ => quote! {
                            if let core::option::Option::Some(value) = #binding {
                                bytes[offset..offset + #value_size]
                                    .copy_from_slice(::bytemuck::bytes_of(value));
                                offset += #value_size;
                            }
                        },
                    },
                }
            }
            Self::NestedLayout { .. } => quote! {
                let unwritten = ::wheels::layout::Encodable::encode_to(#binding, &mut bytes[offset..])?.len();
                offset = bytes.len() - unwritten;
            },
            Self::FixedLayoutOption { ty, tagged } => {
                let write_tag = tagged.then(|| {
                    quote! {
                        bytes[offset] = u8::from(#binding.is_some());
                        offset += 1;
                    }
                });
                quote! {
                    #write_tag
                    if let core::option::Option::Some(value) = #binding {
                        let end = offset + ::wheels::layout::fixed_data_len::<#ty>();
                        let remaining = ::wheels::layout::Encodable::encode_to(value, &mut bytes[offset..end])?;
                        if !remaining.is_empty() {
                            return Err(::wheels::DataLayoutError::InvalidDataLength);
                        }
                        offset = end;
                    }
                }
            }
            Self::Vec { elem, flexible } => {
                let len_width = usize_lit(flexible.len_width);
                match elem {
                    VecElementKind::VariableSizeLayout { .. } => quote! {
                        let field_len = #binding.len();
                        let len_header = (field_len as u64).to_le_bytes();
                        bytes[offset..offset + #len_width]
                            .copy_from_slice(&len_header[..#len_width]);
                        offset += #len_width;
                        for value in #binding.iter() {
                            let before_offset = offset;
                            let remaining = ::wheels::layout::Encodable::encode_to(
                                value,
                                &mut bytes[offset..],
                            )?;
                            let remaining_len = remaining.len();
                            let next_offset = bytes.len() - remaining_len;
                            if next_offset == before_offset {
                                return Err(::wheels::DataLayoutError::InvalidDataLength);
                            }
                            offset = next_offset;
                        }
                    },
                    _ => {
                        let elem_size = elem.size_expr();
                        match elem {
                            VecElementKind::FixedValue(_) => quote! {
                                let field_len = #binding.len();
                                let len_header = (field_len as u64).to_le_bytes();
                                bytes[offset..offset + #len_width]
                                    .copy_from_slice(&len_header[..#len_width]);
                                let start = offset + #len_width;
                                let end = start + field_len * #elem_size;
                                if field_len != 0 {
                                    bytes[start..end]
                                        .copy_from_slice(::bytemuck::cast_slice(#binding.as_slice()));
                                }
                                offset = end;
                            },
                            VecElementKind::FixedSizeLayout { .. } => quote! {
                                let field_len = #binding.len();
                                let len_header = (field_len as u64).to_le_bytes();
                                bytes[offset..offset + #len_width]
                                    .copy_from_slice(&len_header[..#len_width]);
                                let start = offset + #len_width;
                                let end = start + field_len * #elem_size;
                                for (index, value) in #binding.iter().enumerate() {
                                    let element_start = start + index * #elem_size;
                                    let element_end = element_start + #elem_size;
                                    let remaining = ::wheels::layout::Encodable::encode_to(
                                        value,
                                        &mut bytes[element_start..element_end],
                                    )?;
                                    if !remaining.is_empty() {
                                        return Err(::wheels::DataLayoutError::InvalidDataLength);
                                    }
                                }
                                offset = end;
                            },
                            VecElementKind::VariableSizeLayout { .. } => unreachable!(),
                        }
                    }
                }
            }
            Self::RemainderLayoutVec { .. } => quote! {
                let mut tail = &mut bytes[offset..];
                for value in #binding {
                    let before = tail.len();
                    tail = ::wheels::layout::Encodable::encode_to(value, tail)?;
                    if tail.len() >= before {
                        return Err(::wheels::DataLayoutError::InvalidDataLength);
                    }
                }
                if !tail.is_empty() {
                    return Err(::wheels::DataLayoutError::InvalidDataLength);
                }
            },
            Self::RemainderVec { elem } => {
                let elem_size = elem.size_expr();
                quote! {
                    let end = offset + #binding.len() * #elem_size;
                    if !#binding.is_empty() {
                        bytes[offset..end]
                            .copy_from_slice(::bytemuck::cast_slice(#binding.as_slice()));
                    }
                    offset = end;
                }
            }
        }
    }

    fn bound(&self) -> Option<proc_macro2::TokenStream> {
        match self {
            Self::Value { value, .. } => {
                if value.needs_pod_bound() {
                    let ty = value.ty();
                    Some(quote!(#ty: ::bytemuck::Pod))
                } else {
                    None
                }
            }
            Self::NestedLayout { ty, remainder } => {
                let decode = if *remainder {
                    quote!(::wheels::layout::Decodable)
                } else {
                    quote!(::wheels::layout::PrefixDecodable)
                };
                Some(
                    quote!(#ty: #decode + ::wheels::layout::Encodable + ::wheels::layout::LayoutBounds + ::wheels::layout::LayoutPlacement),
                )
            }
            Self::FixedLayoutOption { ty, .. } => Some(
                quote!(#ty: ::wheels::layout::Encodable + ::wheels::layout::Decodable + ::wheels::layout::LayoutBounds),
            ),
            Self::Vec { elem, .. } => {
                let ty = elem.ty();
                match elem {
                    VecElementKind::FixedValue(_) if elem.needs_pod_bound() => {
                        Some(quote!(#ty: ::bytemuck::Pod))
                    }
                    VecElementKind::FixedSizeLayout { .. } => Some(
                        quote!(#ty: ::wheels::layout::Encodable + ::wheels::layout::Decodable + ::wheels::layout::LayoutBounds),
                    ),
                    VecElementKind::VariableSizeLayout { .. } => Some(
                        quote!(#ty: ::wheels::layout::Encodable + ::wheels::layout::PrefixDecodable + ::wheels::layout::LayoutBounds),
                    ),
                    _ => None,
                }
            }
            Self::RemainderLayoutVec { ty } => Some(quote!(
                #ty: ::wheels::layout::Encodable + ::wheels::layout::PrefixDecodable + ::wheels::layout::LayoutBounds
            )),
            Self::RemainderVec { elem } => {
                if elem.needs_pod_bound() {
                    let ty = elem.ty();
                    Some(quote!(#ty: ::bytemuck::Pod))
                } else {
                    None
                }
            }
        }
    }

    // fn check_ref_alignment(
    //     &self,
    //     offset: usize,
    //     field_ident: &Ident,
    // ) -> syn::Result<Option<PaddingIssue>> {
    //     match self {
    //         Self::Value { value, optional } => {
    //             if matches!(value.access_mode(), AccessMode::Copy) {
    //                 return Ok(None);
    //             }

    //             let align = value.align();
    //             if align > 8 {
    //                 return Err(syn::Error::new(
    //                     field_ident.span(),
    //                     format!(
    //                         "field `{}` cannot be borrowed by variable_offset_layout: size is {} byte(s) but alignment is {} byte(s), and fixed_layout only assumes the input buffer is 8-byte aligned",
    //                         field_ident,
    //                         value.size(),
    //                         align,
    //                     ),
    //                 ));
    //             }

    //             let payload_offset = offset + usize::from(optional.is_some());
    //             let misalignment = payload_offset % align;
    //             if misalignment == 0 {
    //                 return Ok(None);
    //             }

    //             let padding = align - misalignment;
    //             let message = if optional.is_some() {
    //                 format!(
    //                     "field `{}` needs {} byte(s) of padding before it: its Option payload would start at offset {}, but borrowed values of this field must be {}-byte aligned. Insert `_pad: [u8; {}]` before `{}` so the payload starts at offset {}",
    //                     field_ident,
    //                     padding,
    //                     payload_offset,
    //                     align,
    //                     padding,
    //                     field_ident,
    //                     payload_offset + padding,
    //                 )
    //             } else {
    //                 format!(
    //                     "field `{}` needs {} byte(s) of padding before it: it would start at offset {}, but borrowed values of this field must be {}-byte aligned. Insert `_pad: [u8; {}]` before `{}` so it starts at offset {}",
    //                     field_ident,
    //                     padding,
    //                     offset,
    //                     align,
    //                     padding,
    //                     field_ident,
    //                     offset + padding,
    //                 )
    //             };
    //             Ok(Some(PaddingIssue {
    //                 padding,
    //                 error: syn::Error::new(field_ident.span(), message),
    //             }))
    //         }
    //         Self::Vec { elem, capacity } => {
    //             let align = elem.align();
    //             if align > 8 {
    //                 return Err(syn::Error::new(
    //                     field_ident.span(),
    //                     format!(
    //                         "field `{}` cannot expose a slice view in variable_offset_layout: each Vec element is {} byte(s) but alignment is {} byte(s), and fixed_layout only assumes the input buffer is 8-byte aligned, so it cannot support type which requires alignment greater than 8",
    //                         field_ident,
    //                         elem.size(),
    //                         align,
    //                     ),
    //                 ));
    //             }

    //             let len_width = capacity.len_width();
    //             let first_elem_offset = offset + len_width;
    //             let misalignment = first_elem_offset % align;
    //             if misalignment == 0 {
    //                 return Ok(None);
    //             }

    //             let padding = align - misalignment;
    //             Ok(Some(PaddingIssue {
    //                 padding,
    //                 error: syn::Error::new(
    //                     field_ident.span(),
    //                     format!(
    //                     "field `{}` needs {} byte(s) of padding before it: its Vec elements start after a {}-byte length prefix, so element 0 would start at offset {}, but slice views require {}-byte alignment. Insert `_pad: [u8; {}]` before `{}` so element 0 starts at offset {}",
    //                     field_ident,
    //                     padding,
    //                     len_width,
    //                     first_elem_offset,
    //                     align,
    //                     padding,
    //                     field_ident,
    //                     first_elem_offset + padding,
    //                     ),
    //                 ),
    //             }))
    //         }
    //     }
    // }

    // fn gen_validate_vec_len(&self, offset: usize, field_ident: &Ident) -> proc_macro2::TokenStream {
    //     let field_name = field_ident.to_string();
    //     let offset_lit = usize_lit(offset);
    //     let offset_expr = quote!(#offset_lit);
    //     match self {
    //         Self::Value { optional, .. } => {
    //             if optional.is_some() {
    //                 quote! {
    //                     Self::__validate_option(bytes, #offset_expr, #field_name)?;
    //                 }
    //             } else {
    //                 quote! {}
    //             }
    //         }
    //         Self::Vec { capacity, .. } => {
    //             let capacity_lit = capacity
    //                 .comptime_capacity_lit()
    //                 .unwrap_or(usize_lit(MAX_CAPACITY));
    //             let len_width_lit = capacity.len_width_lit();
    //             let expect_msg = format!(
    //                 "validate encoded-len [len_width={}] for field '{}'",
    //                 capacity.len_width(),
    //                 field_name
    //             );
    //             quote! {
    //                 Self::__validate_vec_len(bytes, #offset_expr, #capacity_lit, #len_width_lit, #field_name, #expect_msg)?;
    //             }
    //         }
    //     }
    // }

    // fn gen_field_encode(
    //     &self,
    //     fields_encode_expr: proc_macro2::TokenStream,
    //     offset: usize,
    //     field_ident: &Ident,
    // ) -> proc_macro2::TokenStream {
    //     let offset = usize_lit(offset);
    //     match self {
    //         Self::Value { value, optional } => {
    //             let len = usize_lit(value.size());
    //             match optional {
    //                 Some(Optional::Fixed) => {
    //                     quote! {
    //                         #fields_encode_expr

    //                         if let Some(value) = &self.#field_ident {
    //                             bytes[#offset] = 1;
    //                             bytes[#offset + 1 .. #offset + 1 + #len].copy_from_slice(bytemuck::bytes_of(value));
    //                         } else {
    //                             bytes[#offset] = 0;
    //                             bytes[#offset + 1 .. #offset + 1 + #len].fill(0);
    //                         }
    //                     }
    //                 }
    //                 Some(Optional::Flexible) => {
    //                     quote! {
    //                         #fields_encode_expr

    //                         if let Some(value) = &self.#field_ident {
    //                             bytes[#offset] = 1;
    //                             bytes[#offset + 1 .. #offset + 1 + #len].copy_from_slice(bytemuck::bytes_of(value));
    //                         }
    //                     }
    //                 }
    //                 None => {
    //                     quote! {
    //                         #fields_encode_expr

    //                         bytes[#offset..#offset + #len].copy_from_slice(bytemuck::bytes_of(&self.#field_ident));
    //                     }
    //                 }
    //             }
    //         }
    //         Self::Vec { elem, capacity } => {
    //             let elem_size = usize_lit(elem.size());
    //             let len_width_ty = capacity.len_width_ty();
    //             let len_width = capacity.len_width_lit();
    //             if let Some(cap) = capacity.comptime_capacity_lit() {
    //                 quote! {
    //                     #fields_encode_expr

    //                     if self.#field_ident.len() > #cap {
    //                         return Err(pinocchio::error::ProgramError::InvalidRealloc);
    //                     }

    //                     bytes[#offset..#offset + #len_width].copy_from_slice(bytemuck::bytes_of(&(self.#field_ident.len() as #len_width_ty)));
    //                     bytes[#offset + #len_width..#offset + #len_width + self.#field_ident.len() * #elem_size].copy_from_slice(bytemuck::cast_slice(&self.#field_ident.as_slice()));
    //                     if self.#field_ident.len() < #cap {
    //                          bytes[#offset + #len_width + self.#field_ident.len() * #elem_size..#offset + #len_width + #cap * #elem_size].fill(0);
    //                     }
    //                 }
    //             } else {
    //                 // it must be the last field of Vec type with #[capacity = flexible]
    //                 let max_capacity = usize_lit(MAX_CAPACITY);
    //                 quote! {
    //                     #fields_encode_expr

    //                     if self.#field_ident.len() > #max_capacity {
    //                         return Err(pinocchio::error::ProgramError::InvalidRealloc);
    //                     } else if !self.#field_ident.is_empty() {
    //                         bytes[#offset..#offset + #len_width].copy_from_slice(bytemuck::bytes_of(&(self.#field_ident.len() as #len_width_ty)));
    //                         bytes[#offset + #len_width..#offset + #len_width + self.#field_ident.len() * #elem_size].copy_from_slice(bytemuck::cast_slice(&self.#field_ident.as_slice()));
    //                     } else {
    //                         // Note that it is an empty-vector scenario in which case we do not have any 'buffer' to write anything (even zeroes) to
    //                     }
    //                 }
    //             }
    //         }
    //     }
    // }

    fn gen_view_methods(
        &self,
        struct_name: &Ident,
        field_ident: &Ident,
        field_offset: &FieldOffset,
        next_variable_offset_index: Option<usize>,
    ) -> syn::Result<proc_macro2::TokenStream> {
        match self {
            Self::Value { value, optional } => {
                let ty = value.ty();
                let access_mode = value.access_mode();
                let offset_expr = field_offset.view_expr();
                let data_offset_expr = match optional {
                    OptionalKind::No | OptionalKind::Implicit(_) | OptionalKind::Remainder => {
                        offset_expr.clone()
                    }
                    OptionalKind::Tagged => quote!(#offset_expr + 1usize),
                };
                let return_expr = variable_getter_tokens(value, data_offset_expr)?;
                let tag = quote! {
                    // SAFETY: decoding validated this option tag.
                    unsafe { *self.bytes.as_ptr().add(#offset_expr) }
                };

                match (*optional, access_mode) {
                    (OptionalKind::No, AccessMode::Copy) => Ok(quote! {
                        #[inline(always)]
                        pub fn #field_ident(&self) -> #ty {
                            #return_expr
                        }
                    }),
                    (OptionalKind::No, AccessMode::Ref) => Ok(quote! {
                        #[inline(always)]
                        pub fn #field_ident(&self) -> &#ty {
                            #return_expr
                        }
                    }),
                    (OptionalKind::Tagged, AccessMode::Copy) => Ok(quote! {
                        #[inline(always)]
                        pub fn #field_ident(&self) -> core::option::Option<#ty> {
                            if #tag == 0 { None } else { Some({ #return_expr }) }
                        }
                    }),
                    (OptionalKind::Tagged, AccessMode::Ref) => Ok(quote! {
                        #[inline(always)]
                        pub fn #field_ident(&self) -> core::option::Option<&#ty> {
                            if #tag == 0 { None } else { Some({ #return_expr }) }
                        }
                    }),
                    (OptionalKind::Remainder, mode) => {
                        let ty = match mode {
                            AccessMode::Copy => quote!(#ty),
                            AccessMode::Ref => quote!(&#ty),
                        };
                        Ok(quote! {
                            #[inline(always)]
                            pub fn #field_ident(&self) -> core::option::Option<#ty> {
                                use core::option::Option::{None, Some};
                                if #offset_expr == self.bytes.len() { None } else { Some({ #return_expr }) }
                            }
                        })
                    }
                    (OptionalKind::Implicit(bit_index), AccessMode::Copy) => {
                        let bit_index = usize_lit(bit_index);
                        Ok(quote! {
                            #[inline(always)]
                            pub fn #field_ident(&self) -> core::option::Option<#ty> {
                                if #struct_name::__implicit_option_present_for_len(self.bytes.len(), #bit_index) {
                                    Some({ #return_expr })
                                } else {
                                    None
                                }
                            }
                        })
                    }
                    (OptionalKind::Implicit(bit_index), AccessMode::Ref) => {
                        let bit_index = usize_lit(bit_index);
                        Ok(quote! {
                            #[inline(always)]
                            pub fn #field_ident(&self) -> core::option::Option<&#ty> {
                                if #struct_name::__implicit_option_present_for_len(self.bytes.len(), #bit_index) {
                                    Some({ #return_expr })
                                } else {
                                    None
                                }
                            }
                        })
                    }
                }
            }
            Self::NestedLayout { ty, .. } => {
                let start = field_offset.view_expr();
                let end = next_variable_offset_index.map_or_else(
                    || quote!(self.bytes.len()),
                    |index| quote!(self.field_offsets[#index]),
                );
                Ok(quote! {
                    #[inline(always)]
                    pub fn #field_ident(&self) -> <#ty as ::wheels::layout::Decodable>::View<'a> {
                        // SAFETY: The parent validated the child and recorded its boundaries.
                        unsafe {
                            <#ty as ::wheels::layout::Decodable>::view_from_validated(&self.bytes[#start..#end])
                        }
                    }
                })
            }
            Self::FixedLayoutOption { ty, tagged } => {
                let offset_expr = field_offset.view_expr();
                let header = usize::from(*tagged);
                let absent = if *tagged {
                    quote! {
                        // SAFETY: decoding validated this option tag.
                        unsafe { *self.bytes.as_ptr().add(offset) == 0 }
                    }
                } else {
                    quote!(offset == self.bytes.len())
                };
                Ok(quote! {
                    #[inline(always)]
                    pub fn #field_ident(
                        &self,
                    ) -> core::option::Option<
                        <#ty as ::wheels::layout::Decodable>::View<'a>,
                    > {
                        let offset = #offset_expr;
                        use core::option::Option::{None, Some};
                        if #absent { return None; }
                        let start = offset + #header;
                        let end = start + ::wheels::layout::fixed_data_len::<#ty>();
                        Some(
                            <#ty as ::wheels::layout::Decodable>::decode(
                                &self.bytes[start..end],
                            )
                            .expect("validated nested fixed-layout Option"),
                        )
                    }
                })
            }
            Self::Vec { elem, flexible } => {
                let elem_ty = elem.ty();
                let elem_size = elem.size_expr();
                let len_width_lit = usize_lit(flexible.len_width);
                let offset_expr = field_offset.view_expr();
                let len_expr =
                    read_len_expr(quote!(self.bytes), offset_expr.clone(), flexible.len_width);

                let start_expr = field_offset.fixed_offset().map_or_else(
                    || quote!(#offset_expr + #len_width_lit),
                    |offset| {
                        let start = usize_lit(offset + flexible.len_width);
                        quote!(#start)
                    },
                );
                let end_expr = next_variable_offset_index.map_or_else(
                    || quote!(self.bytes.len()),
                    |index| {
                        let index = usize_lit(index);
                        quote!(self.field_offsets[#index])
                    },
                );
                match elem {
                    VecElementKind::FixedValue(_) => {
                        let payload_len = if elem.known_size() == Some(1) {
                            quote!(end - start)
                        } else {
                            quote!((end - start) / #elem_size)
                        };
                        let empty = match elem.borrowed_slice_alignment() {
                            Some(align) if align > 1 => quote! {
                                if start == end {
                                    return &[];
                                }
                            },
                            _ => quote!(),
                        };
                        Ok(quote! {
                            #[inline(always)]
                            pub fn #field_ident(&self) -> &'a [#elem_ty] {
                                let start = #start_expr;
                                let end = #end_expr;
                                #empty
                                // SAFETY: decoding validated this vector's length,
                                // element alignment, and payload bounds.
                                unsafe {
                                    core::slice::from_raw_parts(
                                        self.bytes.as_ptr().add(start).cast::<#elem_ty>(),
                                        #payload_len,
                                    )
                                }
                            }
                        })
                    }
                    VecElementKind::FixedSizeLayout { .. } => Ok(quote! {
                        #[inline(always)]
                        pub fn #field_ident(
                            &self,
                        ) -> ::wheels::layout::FixedLayoutSlice<'a, #elem_ty> {
                            let start = #start_expr;
                            let end = #end_expr;
                            // SAFETY: the parent decoder validated every child
                            // record and the complete vector boundary.
                            unsafe {
                                ::wheels::layout::FixedLayoutSlice::new_unchecked(
                                    core::slice::from_raw_parts(
                                        self.bytes.as_ptr().add(start),
                                        end - start,
                                    ),
                                )
                            }
                        }
                    }),
                    VecElementKind::VariableSizeLayout { .. } => Ok(quote! {
                        #[inline(always)]
                        pub fn #field_ident(
                            &self,
                        ) -> ::wheels::layout::VariableLayoutSlice<'a, #elem_ty> {
                            let len = #len_expr;
                            let start = #start_expr;
                            let end = #end_expr;
                            // SAFETY: the parent decoder validated exactly `len`
                            // child records and cached the complete vector boundary.
                            unsafe {
                                ::wheels::layout::VariableLayoutSlice::new_unchecked(
                                    core::slice::from_raw_parts(
                                        self.bytes.as_ptr().add(start),
                                        end - start,
                                    ),
                                    len,
                                )
                            }
                        }
                    }),
                }
            }
            Self::RemainderLayoutVec { ty } => {
                let start = field_offset.view_expr();
                Ok(quote! {
                    #[inline(always)]
                    pub fn #field_ident(&self) -> ::wheels::layout::VariableLayoutSlice<'a, #ty> {
                        // SAFETY: exact decoding validated the tail and counted its records.
                        unsafe {
                            ::wheels::layout::VariableLayoutSlice::from_remainder_unchecked(
                                &self.bytes[#start..], self.remainder_count,
                            )
                        }
                    }
                })
            }
            Self::RemainderVec { elem } => {
                let elem_ty = elem.ty();
                let elem_size = elem.size_expr();
                let start_expr = field_offset.view_expr();
                let payload_len = if elem.size() == 1 {
                    quote!(self.bytes.len() - start)
                } else {
                    quote!((self.bytes.len() - start) / #elem_size)
                };
                let empty = if elem.align() > 1 {
                    quote! {
                        if start == self.bytes.len() {
                            return &[];
                        }
                    }
                } else {
                    quote!()
                };
                Ok(quote! {
                    #[inline(always)]
                    pub fn #field_ident(&self) -> &'a [#elem_ty] {
                        let start = #start_expr;
                        #empty
                        // SAFETY: decoding validated the remainder's element
                        // width and alignment.
                        unsafe {
                            core::slice::from_raw_parts(
                                self.bytes.as_ptr().add(start).cast::<#elem_ty>(),
                                #payload_len,
                            )
                        }
                    }
                })
            }
        }
    }
}

/// An empty tail is None. A present value must occupy exactly its fixed encoded width.
fn validate_remainder_option(
    width: proc_macro2::TokenStream,
    validate_value: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    quote! {
        if offset != bytes.len() {
            if bytes.len() - offset != #width {
                return Err(::wheels::DataLayoutError::InvalidDataLength);
            }
            #validate_value
            offset = bytes.len();
        }
    }
}

fn parse_field_layout(
    field: &syn::Field,
    is_last: bool,
    option_encoding: StructOptionEncoding,
    implicit_option_index: &mut usize,
) -> syn::Result<FieldLayout> {
    let ty = &field.ty;
    let attribute = parse_field_attr(field)?;
    if attribute.remainder {
        if !is_last {
            return Err(syn::Error::new_spanned(
                field,
                "#[remainder] is supported only on the final field",
            ));
        }
        if attribute.flexible.is_some() || attribute.element_size.is_some() {
            return Err(syn::Error::new_spanned(
                field,
                "#[remainder] cannot be combined with #[flexible = N] or #[element_size = ...]",
            ));
        }
    }

    if let Some(elem_ty) = vec_inner(ty, LAYOUT_NAME)? {
        if is_bool(elem_ty) {
            return Err(syn::Error::new_spanned(
                field,
                "Vec<bool> is not supported by variable_offset_layout",
            ));
        }
        if vec_inner(elem_ty, LAYOUT_NAME)?.is_some() {
            return Err(syn::Error::new_spanned(
                elem_ty,
                "Vec<Vec<T>> is not supported by variable_offset_layout",
            ));
        }
        if is_string(elem_ty) {
            return Err(syn::Error::new_spanned(
                elem_ty,
                "String is not supported by variable_offset_layout",
            ));
        }
        let value = parse_value_kind(elem_ty, UNSUPPORTED_FIELD_MESSAGE);
        if attribute.remainder {
            return match value {
                Ok(elem) if elem.size() == 0 => Err(syn::Error::new_spanned(
                    elem_ty,
                    "#[remainder] does not support zero-sized Vec elements",
                )),
                Ok(elem) => Ok(FieldLayout::RemainderVec { elem }),
                Err(_) => Ok(FieldLayout::RemainderLayoutVec {
                    ty: elem_ty.clone(),
                }),
            };
        }
        let len_width = attribute.flexible.ok_or_else(|| {
            syn::Error::new_spanned(
                field,
                "Vec fields in variable_offset_layout require `#[flexible = N]`",
            )
        })?;
        let flexible = Flexible { len_width };
        let elem = match value {
            Ok(value) => {
                if attribute.element_size.is_some() {
                    return Err(syn::Error::new_spanned(
                        field,
                        "`#[element_size = ...]` is only supported for user-defined layout element types",
                    ));
                }
                VecElementKind::FixedValue(value)
            }
            Err(_) => match attribute.element_size.ok_or_else(|| {
                syn::Error::new_spanned(
                    field,
                    "Vec fields with user-defined layout element types require `#[element_size = fixed]` or `#[element_size = variable]`",
                )
            })? {
                ElementSize::Fixed => VecElementKind::FixedSizeLayout {
                    ty: elem_ty.clone(),
                },
                ElementSize::Variable => VecElementKind::VariableSizeLayout {
                    ty: elem_ty.clone(),
                },
            },
        };
        return Ok(FieldLayout::Vec { elem, flexible });
    }

    if attribute.flexible.is_some() || attribute.element_size.is_some() {
        return Err(syn::Error::new_spanned(
            field,
            "`#[flexible = N]` and `#[element_size = ...]` are only applicable on Vec fields",
        ));
    }

    if let Some(inner) = option_inner(ty) {
        if vec_inner(inner, LAYOUT_NAME)?.is_some() {
            return Err(syn::Error::new_spanned(
                field,
                "Option<Vec<T>> is not supported in variable_offset_layout",
            ));
        }
        if is_string(inner) {
            return Err(syn::Error::new_spanned(
                field,
                "String is not supported by variable_offset_layout",
            ));
        }

        return match parse_value_kind(inner, UNSUPPORTED_FIELD_MESSAGE) {
            Ok(value) if attribute.remainder && value.size() == 0 => Err(syn::Error::new_spanned(
                inner,
                "#[remainder] Option requires a nonzero encoded payload size",
            )),
            Ok(value) => Ok(FieldLayout::Value {
                value,
                optional: match option_encoding {
                    StructOptionEncoding::Tagged if attribute.remainder => OptionalKind::Remainder,
                    StructOptionEncoding::Tagged => OptionalKind::Tagged,
                    StructOptionEncoding::Implicit => {
                        let index = *implicit_option_index;
                        *implicit_option_index += 1;
                        OptionalKind::Implicit(index)
                    }
                },
            }),
            Err(_) if option_encoding == StructOptionEncoding::Tagged => {
                Ok(FieldLayout::FixedLayoutOption {
                    ty: inner.clone(),
                    tagged: !attribute.remainder,
                })
            }
            Err(_) => Err(syn::Error::new_spanned(
                field,
                "Option<T> with a user-defined fixed-size layout requires tagged Option encoding",
            )),
        };
    }

    if is_string(ty) {
        return Err(syn::Error::new_spanned(
            field,
            "String is not supported by variable_offset_layout",
        ));
    }

    match parse_value_kind(ty, UNSUPPORTED_FIELD_MESSAGE) {
        Ok(value) if !attribute.remainder => Ok(FieldLayout::Value {
            value,
            optional: OptionalKind::No,
        }),
        Ok(_) => Err(syn::Error::new_spanned(
            field,
            "#[remainder] requires a Vec, Option, or nested layout field",
        )),
        Err(_) if matches!(ty, Type::Path(_)) => {
            if option_encoding == StructOptionEncoding::Implicit {
                return Err(syn::Error::new_spanned(
                    field,
                    "option = implicit cannot infer option presence alongside a nested layout field",
                ));
            }
            Ok(FieldLayout::NestedLayout {
                ty: ty.clone(),
                remainder: attribute.remainder,
            })
        }
        Err(err) => Err(err),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutArgs {
    option_encoding: StructOptionEncoding,
    buffer_offset: BufferOffset,
}

/// How the struct's options are encoded, as selected by the layout attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StructOptionEncoding {
    /// The default. Each option starts with a one-byte tag.
    Tagged,

    /// `option = implicit` omits the tags. Each combination of present options
    /// must give the record a different length.
    Implicit,
}

fn parse_args(attr: &str) -> syn::Result<LayoutArgs> {
    if attr.trim().is_empty() {
        return Err(syn::Error::new(
            Span::call_site(),
            "variable_offset_layout requires `buffer_offset = 0..=7` or `buffer_offset = any`",
        ));
    }

    let metas = Punctuated::<Meta, Token![,]>::parse_terminated.parse_str(attr)?;
    let mut option_encoding = StructOptionEncoding::Tagged;
    let mut buffer_offset = None;

    for meta in metas {
        match meta {
            Meta::NameValue(meta) if meta.path.is_ident("option") => {
                let Expr::Path(value) = meta.value else {
                    return Err(syn::Error::new_spanned(
                        meta,
                        "option must use the form `option = implicit`",
                    ));
                };

                let Some(ident) = value.path.get_ident() else {
                    return Err(syn::Error::new_spanned(
                        value,
                        "option must use the form `option = implicit`",
                    ));
                };

                match ident.to_string().as_str() {
                    "implicit" => option_encoding = StructOptionEncoding::Implicit,
                    _ => return Err(syn::Error::new_spanned(ident, "option must be `implicit`")),
                }
            }
            Meta::NameValue(meta) if meta.path.is_ident("buffer_offset") => {
                buffer_offset = Some(BufferOffset::parse(&meta.value)?);
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    meta,
                    "variable_offset_layout only supports `option = implicit`, `buffer_offset = 0..=7`, and `buffer_offset = any`",
                ))
            }
        }
    }

    let Some(buffer_offset) = buffer_offset else {
        return Err(syn::Error::new(
            Span::call_site(),
            "variable_offset_layout requires `buffer_offset = 0..=7` or `buffer_offset = any`",
        ));
    };

    Ok(LayoutArgs {
        option_encoding,
        buffer_offset,
    })
}

fn validate_struct_options(
    struct_name: &Ident,
    fields: &syn::punctuated::Punctuated<syn::Field, Token![,]>,
    layouts: &[FieldLayout],
    args: &LayoutArgs,
) -> syn::Result<()> {
    if args.option_encoding != StructOptionEncoding::Implicit {
        return Ok(());
    }

    if let Some(field) = fields
        .iter()
        .zip(layouts.iter())
        .find_map(|(field, layout)| {
            matches!(
                layout,
                FieldLayout::Vec { .. }
                    | FieldLayout::RemainderVec { .. }
                    | FieldLayout::RemainderLayoutVec { .. }
            )
            .then_some(field)
        })
    {
        return Err(syn::Error::new_spanned(
            field,
            "variable_offset_layout(option = implicit) does not support Vec fields",
        ));
    }

    let implicit_option_count = layouts
        .iter()
        .filter(|layout| {
            matches!(
                layout,
                FieldLayout::Value {
                    optional: OptionalKind::Implicit(_),
                    ..
                }
            )
        })
        .count();

    if implicit_option_count == 0 {
        return Err(syn::Error::new_spanned(
            struct_name,
            "variable_offset_layout(option = implicit) requires at least one Option<T> field",
        ));
    }

    let _ = implicit_len_map(fields, layouts, 0)?;

    Ok(())
}

fn implicit_len_map(
    fields: &syn::punctuated::Punctuated<syn::Field, Token![,]>,
    layouts: &[FieldLayout],
    base_len: usize,
) -> syn::Result<Vec<(usize, u128)>> {
    let implicit_payloads = fields
        .iter()
        .zip(layouts.iter())
        .filter_map(|(field, layout)| match layout {
            FieldLayout::Value {
                value,
                optional: OptionalKind::Implicit(bit_index),
            } => Some((field, *bit_index, value.size())),
            _ => None,
        })
        .collect::<Vec<_>>();

    if implicit_payloads.is_empty() {
        return Ok(Vec::new());
    }

    if implicit_payloads.len() > 128 {
        return Err(syn::Error::new_spanned(
            fields,
            "variable_offset_layout(option = implicit) supports at most 128 Option<T> fields",
        ));
    }

    let mut sums = BTreeMap::from([(0usize, 0u128)]);

    for (field, bit_index, payload_size) in implicit_payloads {
        let existing = sums.clone();
        for (sum, mask) in existing {
            let next_sum = sum + payload_size;
            let next_mask = mask | (1u128 << bit_index);
            if sums.insert(next_sum, next_mask).is_some() {
                let field_ident = field.ident.as_ref().expect("named field");
                return Err(syn::Error::new(
                    field_ident.span(),
                    format!(
                        "variable_offset_layout(option = implicit) requires Option<T> payload sizes to have unique subset sums: field `{}` creates duplicate extra payload length {}",
                        field_ident,
                        next_sum,
                    ),
                ));
            }
        }
    }

    Ok(sums
        .into_iter()
        .map(|(extra_len, mask)| (base_len + extra_len, mask))
        .collect())
}

fn implicit_len_helpers(
    min_datalen: usize,
    fields: &syn::punctuated::Punctuated<syn::Field, Token![,]>,
    layouts: &[FieldLayout],
) -> syn::Result<proc_macro2::TokenStream> {
    let len_map = implicit_len_map(fields, layouts, min_datalen)?;
    if len_map.is_empty() {
        return Ok(quote!());
    }

    let len_arms = len_map.iter().map(|(len, mask)| {
        let len = usize_lit(*len);
        let mask = syn::LitInt::new(&format!("{}u128", mask), Span::call_site());
        quote!(#len => core::option::Option::Some(#mask),)
    });

    Ok(quote! {
        fn __implicit_option_mask_for_len(len: usize) -> core::option::Option<u128> {
            match len {
                #(#len_arms)*
                _ => core::option::Option::None,
            }
        }

        fn __implicit_option_present_for_len(len: usize, bit_index: usize) -> bool {
            let mask = Self::__implicit_option_mask_for_len(len)
                .expect("validated implicit option length");
            (mask & (1u128 << bit_index)) != 0
        }
    })
}

fn implicit_len_validation(
    struct_name: &Ident,
    min_datalen: usize,
    fields: &syn::punctuated::Punctuated<syn::Field, Token![,]>,
    layouts: &[FieldLayout],
) -> syn::Result<proc_macro2::TokenStream> {
    let len_map = implicit_len_map(fields, layouts, min_datalen)?;
    if len_map.is_empty() {
        return Ok(quote!());
    }

    let valid_lens = format!(
        "{:?}",
        len_map.iter().map(|(len, _)| *len).collect::<Vec<_>>()
    );

    Ok(quote! {
        if #struct_name::__implicit_option_mask_for_len(bytes.len()).is_none() {
            ::pinocchio_log::log!(
                "Invalid implicit Option encoding for {}: len {} is not one of {}",
                stringify!(#struct_name),
                bytes.len(),
                #valid_lens,
            );
            return Err(::wheels::DataLayoutError::InvalidImplicitOptionEncoding);
        }
    })
}

fn exact_data_lens(layouts: &[FieldLayout]) -> Option<Vec<usize>> {
    let mut lengths = BTreeSet::from([0usize]);
    for layout in layouts {
        let slot_lengths: BTreeSet<usize> = match layout {
            FieldLayout::Value { value, optional } => match optional {
                OptionalKind::No => BTreeSet::from([value.size()]),
                OptionalKind::Tagged => BTreeSet::from([1, 1 + value.size()]),
                OptionalKind::Implicit(_) | OptionalKind::Remainder => {
                    BTreeSet::from([0, value.size()])
                }
            },
            FieldLayout::FixedLayoutOption { .. } | FieldLayout::NestedLayout { .. } => {
                return None
            }
            FieldLayout::Vec { .. }
            | FieldLayout::RemainderVec { .. }
            | FieldLayout::RemainderLayoutVec { .. } => return None,
        };

        let mut next = BTreeSet::new();
        for total in &lengths {
            for slot_len in &slot_lengths {
                next.insert(total + slot_len);
            }
        }
        lengths = next;
    }

    Some(lengths.into_iter().collect())
}

fn public_len_const(
    min_datalen_expr: proc_macro2::TokenStream,
    min_datalen: Option<usize>,
    max_datalen_expr: proc_macro2::TokenStream,
    max_datalen: Option<usize>,
    layouts: &[FieldLayout],
) -> syn::Result<proc_macro2::TokenStream> {
    if let Some(exact_lens) = exact_data_lens(layouts) {
        if exact_lens.len() == 1 {
            let data_len = exact_lens[0];
            let doc = format!("Exact size of encoded data = {}", data_len);
            return Ok(quote! {
                #[doc = #doc]
                pub const DATA_LEN: usize = #min_datalen_expr;
            });
        }

        let doc = format!("Exact valid encoded sizes = {:?}", exact_lens);
        let len_count = usize_lit(exact_lens.len());
        let len_lits = exact_lens.iter().map(|len| usize_lit(*len));
        return Ok(quote! {
            #[doc = #doc]
            pub const DATA_LENS: [usize; #len_count] = [#(#len_lits),*];
        });
    }

    let doc = match (min_datalen, max_datalen) {
        (Some(min_datalen), Some(max_datalen)) => {
            format!(
                "Valid encoded size range = ({}, {})",
                min_datalen, max_datalen
            )
        }
        _ => "Valid encoded size range is represented by DATA_LEN_RANGE".to_string(),
    };
    Ok(quote! {
        #[doc = #doc]
        pub const DATA_LEN_RANGE: (usize, usize) = (#min_datalen_expr, #max_datalen_expr);
    })
}

fn data_len_validation(
    struct_name: &Ident,
    min_datalen: Option<usize>,
    max_datalen: Option<usize>,
    layouts: &[FieldLayout],
) -> syn::Result<proc_macro2::TokenStream> {
    if let Some(exact_lens) = exact_data_lens(layouts) {
        if exact_lens.len() == 1 {
            let msg = format!(
                "bytes [len={{}}] cannot be deserialized to {} which needs exactly {} bytes",
                struct_name, exact_lens[0]
            );
            return Ok(quote! {
                if bytes.len() != Self::DATA_LEN {
                    ::pinocchio_log::log!(#msg, bytes.len());
                    return Err(::wheels::DataLayoutError::InvalidDataLength);
                }
            });
        }

        let valid_lens = format!("{:?}", exact_lens);
        let len_patterns = exact_lens.iter().map(|len| usize_lit(*len));
        return Ok(quote! {
            if !matches!(bytes.len(), #(#len_patterns)|*) {
                ::pinocchio_log::log!(
                    "bytes [len={}] cannot be deserialized to {} which needs one of {} bytes",
                    bytes.len(),
                    stringify!(#struct_name),
                    #valid_lens,
                );
                return Err(::wheels::DataLayoutError::InvalidDataLength);
            }
        });
    }

    let msg = match (min_datalen, max_datalen) {
        (Some(min_datalen), Some(max_datalen)) => format!(
            "bytes [len={{}}] cannot be deserialized to {} which needs at least {} and at most {} bytes",
            struct_name, min_datalen, max_datalen
        ),
        _ => format!(
            "bytes [len={{}}] cannot be deserialized to {} because it is outside the valid size range",
            struct_name,
        ),
    };
    Ok(quote! {
        if bytes.len() < Self::__MIN_DATA_LEN || bytes.len() > Self::__MAX_DATA_LEN {
            ::pinocchio_log::log!(
                #msg,
                bytes.len(),
            );
            return Err(::wheels::DataLayoutError::InvalidDataLength);
        }
    })
}

fn validate_borrowed_field_alignment(
    fields: &syn::punctuated::Punctuated<syn::Field, Token![,]>,
    layouts: &[FieldLayout],
    args: &LayoutArgs,
    schema_checks: &mut Vec<proc_macro2::TokenStream>,
) -> syn::Result<()> {
    for (index, (field, layout)) in fields.iter().zip(layouts.iter()).enumerate() {
        let Some(requirement) = borrowed_requirement(layout) else {
            continue;
        };

        let field_ident = field.ident.as_ref().expect("named field");
        let align = requirement.align();
        let BufferOffset::Fixed(buffer_offset) = args.buffer_offset else {
            if align > 1 {
                return Err(syn::Error::new(
                    field_ident.span(),
                    requirement.any_offset_message(field_ident),
                ));
            }
            continue;
        };

        if align > 8 {
            return Err(syn::Error::new(
                field_ident.span(),
                requirement.insufficient_base_alignment_message(field_ident, buffer_offset, align),
            ));
        }

        let (start_residues, children) = possible_start_residues(&layouts[..index], align);
        let aligned_residues = shift_residues(
            &start_residues,
            buffer_offset + requirement.payload_shift(),
            align,
        );
        if aligned_residues.len() != 1 {
            return Err(syn::Error::new(
                field_ident.span(),
                requirement.variable_offset_alignment_message(field_ident, buffer_offset),
            ));
        }
        let residue = *aligned_residues.first().expect("single residue");
        if !children.is_empty() {
            let message = format!("field `{field_ident}` requires {align}-byte alignment after the preceding child layouts");
            let offset = offset_after_children(residue, &children, align, &message);
            let doc = format!("Field `{field_ident}`");
            schema_checks.push(quote! {
                #[doc = #doc]
                const _: () = assert!(#offset == 0, #message);
            });
        } else if residue != 0 {
            let message = match exact_start_offset(&layouts[..index]) {
                Some(start) => {
                    requirement.fixed_offset_alignment_message(field_ident, buffer_offset, start)
                }
                None => {
                    requirement.stable_but_misaligned_message(field_ident, buffer_offset, residue)
                }
            };
            return Err(syn::Error::new(field_ident.span(), message));
        }
    }

    Ok(())
}

/// Which bytes must be aligned so a getter can borrow them.
#[derive(Clone, Copy)]
enum BorrowedRequirement {
    /// For `&T`, the value must be aligned. A tagged option places the value one byte past its tag.
    Value {
        align: usize,
        optional_kind: OptionalKind,
    },

    /// For `&[T]`, the first element must be aligned. It starts just after the vector's count.
    Vec { align: usize, len_width: usize },
}

impl BorrowedRequirement {
    fn align(self) -> usize {
        match self {
            Self::Value { align, .. } | Self::Vec { align, .. } => align,
        }
    }

    fn payload_shift(self) -> usize {
        match self {
            Self::Value {
                optional_kind: OptionalKind::Tagged,
                ..
            } => 1,
            Self::Value { .. } => 0,
            Self::Vec { len_width, .. } => len_width,
        }
    }

    fn insufficient_base_alignment_message(
        self,
        field_ident: &Ident,
        buffer_offset: usize,
        align: usize,
    ) -> String {
        match self {
            Self::Value { .. } => format!(
                "field `{}` cannot be borrowed with `buffer_offset = {}`: it requires {}-byte alignment, but variable_offset_layout only assumes the original input buffer is 8-byte aligned",
                field_ident, buffer_offset, align
            ),
            Self::Vec { .. } => format!(
                "field `{}` cannot expose a slice view with `buffer_offset = {}`: its elements require {}-byte alignment, but variable_offset_layout only assumes the original input buffer is 8-byte aligned",
                field_ident, buffer_offset, align
            ),
        }
    }

    fn any_offset_message(self, field_ident: &Ident) -> String {
        let align = self.align();
        match self {
            Self::Value { .. } => format!(
                "field `{}` cannot be borrowed with `buffer_offset = any`: it requires {}-byte alignment, but the input slice may start at any address",
                field_ident, align
            ),
            Self::Vec { .. } => format!(
                "field `{}` cannot expose a slice view with `buffer_offset = any`: its elements require {}-byte alignment, but the input slice may start at any address",
                field_ident, align
            ),
        }
    }

    fn fixed_offset_alignment_message(
        self,
        field_ident: &Ident,
        buffer_offset: usize,
        start_offset: usize,
    ) -> String {
        let payload_offset = start_offset + self.payload_shift();
        let align = self.align();
        match self {
            Self::Value {
                optional_kind: OptionalKind::Tagged,
                ..
            } => format!(
                "field `{}` cannot be borrowed with `buffer_offset = {}`: its Option payload would start at offset {}, so its actual address would be {} mod {}, but borrowed values of this field must be {}-byte aligned",
                field_ident,
                buffer_offset,
                payload_offset,
                (buffer_offset + payload_offset) % align,
                align,
                align
            ),
            Self::Value { .. } => format!(
                "field `{}` cannot be borrowed with `buffer_offset = {}`: it would start at offset {}, so its actual address would be {} mod {}, but borrowed values of this field must be {}-byte aligned",
                field_ident,
                buffer_offset,
                payload_offset,
                (buffer_offset + payload_offset) % align,
                align,
                align
            ),
            Self::Vec { len_width, .. } => format!(
                "field `{}` cannot expose a slice view with `buffer_offset = {}`: its Vec elements start after a {}-byte length prefix, so element 0 would start at offset {}, and its actual address would be {} mod {}, but slice views require {}-byte alignment",
                field_ident,
                buffer_offset,
                len_width,
                payload_offset,
                (buffer_offset + payload_offset) % align,
                align,
                align
            ),
        }
    }

    fn stable_but_misaligned_message(
        self,
        field_ident: &Ident,
        buffer_offset: usize,
        residue: usize,
    ) -> String {
        let align = self.align();
        match self {
            Self::Value { .. } => format!(
                "field `{}` cannot be borrowed with `buffer_offset = {}`: its actual address would always be congruent to {} mod {}, so {}-byte alignment cannot be guaranteed",
                field_ident, buffer_offset, residue, align, align
            ),
            Self::Vec { .. } => format!(
                "field `{}` cannot expose a slice view with `buffer_offset = {}`: element 0 would always be congruent to {} mod {}, so {}-byte alignment cannot be guaranteed",
                field_ident, buffer_offset, residue, align, align
            ),
        }
    }

    fn variable_offset_alignment_message(
        self,
        field_ident: &Ident,
        buffer_offset: usize,
    ) -> String {
        let align = self.align();
        match self {
            Self::Value { .. } => format!(
                "field `{}` cannot be borrowed with `buffer_offset = {}`: earlier variable-sized fields make its actual address vary, so {}-byte alignment cannot be guaranteed",
                field_ident, buffer_offset, align
            ),
            Self::Vec { .. } => format!(
                "field `{}` cannot expose a slice view with `buffer_offset = {}`: earlier variable-sized fields make element 0's actual address vary, so {}-byte alignment cannot be guaranteed",
                field_ident, buffer_offset, align
            ),
        }
    }
}

fn borrowed_requirement(layout: &FieldLayout) -> Option<BorrowedRequirement> {
    match layout {
        FieldLayout::Value { value, optional } => match value.access_mode() {
            AccessMode::Copy => None,
            AccessMode::Ref => Some(BorrowedRequirement::Value {
                align: value.align(),
                optional_kind: *optional,
            }),
        },
        FieldLayout::FixedLayoutOption { .. }
        | FieldLayout::NestedLayout { .. }
        | FieldLayout::RemainderLayoutVec { .. } => None,
        FieldLayout::Vec { elem, flexible } => elem
            .borrowed_slice_alignment()
            .filter(|align| *align > 1)
            .map(|align| BorrowedRequirement::Vec {
                align,
                len_width: flexible.len_width,
            }),
        FieldLayout::RemainderVec { elem } => {
            (elem.align() > 1).then(|| BorrowedRequirement::Vec {
                align: elem.align(),
                len_width: 0,
            })
        }
    }
}

fn exact_start_offset(layouts: &[FieldLayout]) -> Option<usize> {
    let mut offset = 0usize;
    for layout in layouts {
        match layout.slot_minmax_len() {
            Ok((_, Some(len))) => offset += len,
            Ok((_, None)) => return None,
            Err(_) => return None,
        }
    }
    Some(offset)
}

/// Split the lengths known during macro expansion from those Rust computes
/// from child types. Each field contributes to the sum exactly once.
fn possible_start_residues(
    layouts: &[FieldLayout],
    modulus: usize,
) -> (BTreeSet<usize>, Vec<proc_macro2::TokenStream>) {
    let mut residues = BTreeSet::from([0usize]);
    let mut children = Vec::new();
    for layout in layouts {
        let len_residues = possible_len_residues(layout, modulus, &mut children);
        let mut next = BTreeSet::new();
        for start in &residues {
            for len in &len_residues {
                next.insert((start + len) % modulus);
            }
        }
        residues = next;
    }
    (residues, children)
}

fn offset_after_children(
    offset: usize,
    children: &[proc_macro2::TokenStream],
    modulus: usize,
    message: &str,
) -> proc_macro2::TokenStream {
    let offset = offset % modulus;
    if children.is_empty() {
        return quote!(#offset);
    }
    let widths = children
        .iter()
        .map(|lengths| quote!(#lengths.single_modulo(#modulus).expect(#message)));
    quote!((#offset #(+ #widths)*) % #modulus)
}

fn shift_residues(residues: &BTreeSet<usize>, shift: usize, modulus: usize) -> BTreeSet<usize> {
    residues
        .iter()
        .map(|residue| (residue + shift) % modulus)
        .collect()
}

fn possible_len_residues(
    layout: &FieldLayout,
    modulus: usize,
    children: &mut Vec<proc_macro2::TokenStream>,
) -> BTreeSet<usize> {
    if modulus == 1 {
        return BTreeSet::from([0]);
    }

    match layout {
        FieldLayout::Value { value, optional } => match optional {
            OptionalKind::No => BTreeSet::from([value.size() % modulus]),
            OptionalKind::Tagged => BTreeSet::from([1 % modulus, (1 + value.size()) % modulus]),
            OptionalKind::Implicit(_) | OptionalKind::Remainder => {
                BTreeSet::from([0, value.size() % modulus])
            }
        },
        FieldLayout::NestedLayout { ty, .. } => {
            children.push(quote!(<#ty as ::wheels::layout::LayoutBounds>::LEN_RESIDUES));
            BTreeSet::from([0])
        }
        FieldLayout::FixedLayoutOption { ty, tagged } => {
            children.push(quote!(<#ty as ::wheels::layout::LayoutBounds>::LEN_RESIDUES.optional()));
            BTreeSet::from([usize::from(*tagged) % modulus])
        }
        FieldLayout::RemainderLayoutVec { ty } => {
            children.push(quote!(<#ty as ::wheels::layout::LayoutBounds>::LEN_RESIDUES.repeated()));
            BTreeSet::from([0])
        }
        FieldLayout::Vec { elem, flexible } => {
            let Some(elem_size) = elem.known_size() else {
                let ty = elem.ty();
                children
                    .push(quote!(<#ty as ::wheels::layout::LayoutBounds>::LEN_RESIDUES.repeated()));
                return BTreeSet::from([flexible.len_width % modulus]);
            };
            let capacity = flexible.capacity();
            let period = modulus / gcd(modulus, elem_size);
            let max_k = capacity.min(period.saturating_sub(1));
            let mut residues = BTreeSet::new();
            for k in 0..=max_k {
                residues.insert((flexible.len_width + k * elem_size) % modulus);
            }
            residues
        }
        FieldLayout::RemainderVec { elem } => {
            let elem_size = elem.size();
            let period = modulus / gcd(modulus, elem_size);
            (0..period)
                .map(|count| (count * elem_size) % modulus)
                .collect()
        }
    }
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let next = a % b;
        a = b;
        b = next;
    }
    a
}

#[derive(Clone, Copy, Debug)]
struct Flexible {
    len_width: usize,
}

impl Flexible {
    fn capacity(self) -> usize {
        match self.len_width {
            8 => MAX_SUPPORTED_VEC_LEN,
            _ => (1usize << (self.len_width * 8)) - 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FieldAttributes {
    flexible: Option<usize>,
    remainder: bool,
    element_size: Option<ElementSize>,
}

/// The `#[element_size]` setting on a vector of user-defined layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ElementSize {
    /// `#[element_size = fixed]` requires every entry to have the same encoded size.
    Fixed,

    /// `#[element_size = variable]` requires each entry to be decodable from the front of a slice.
    Variable,
}

fn parse_field_attr(field: &syn::Field) -> syn::Result<FieldAttributes> {
    let mut attributes = FieldAttributes::default();
    for attr in &field.attrs {
        if attr.path().is_ident("flexible") {
            if attributes.flexible.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "Multiple `flexible` attributes on a single field are not supported",
                ));
            }
            match &attr.meta {
                syn::Meta::NameValue(meta) => {
                    let Expr::Lit(ExprLit {
                        lit: Lit::Int(lit_int),
                        ..
                    }) = &meta.value
                    else {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "flexible must use the form `#[flexible = 1..=8]` on a Vec field",
                        ));
                    };

                    let len_width: usize = lit_int.base10_parse()?;

                    if len_width == 0 || len_width > MAX_LEN_WIDTH {
                        return Err(syn::Error::new(
                            field.span(),
                            "flexible must be in the range 1..=8",
                        ));
                    }
                    attributes.flexible = Some(len_width);
                }
                _meta => {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "flexible must use the form `#[flexible = 1..=8]` on a Vec field",
                    ));
                }
            };
        } else if attr.path().is_ident("remainder") {
            if attributes.remainder {
                return Err(syn::Error::new_spanned(
                    field,
                    "Multiple `remainder` attributes on a single field are not supported",
                ));
            }
            if !matches!(&attr.meta, syn::Meta::Path(_)) {
                return Err(syn::Error::new_spanned(
                    attr,
                    "remainder must use the form `#[remainder]`",
                ));
            }
            attributes.remainder = true;
        } else if attr.path().is_ident("extendable") {
            return Err(syn::Error::new_spanned(
                attr,
                "`#[extendable = N]` is not supported by variable_offset_layout; use `#[flexible = N]` for Vec fields",
            ));
        } else if attr.path().is_ident("element_size") {
            if attributes.element_size.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "Multiple `element_size` attributes on a single field are not supported",
                ));
            }
            let syn::Meta::NameValue(meta) = &attr.meta else {
                return Err(syn::Error::new_spanned(
                    attr,
                    "element_size must use the form `#[element_size = fixed]` or `#[element_size = variable]`",
                ));
            };
            let Expr::Path(expr_path) = &meta.value else {
                return Err(syn::Error::new_spanned(
                    attr,
                    "element_size must use the form `#[element_size = fixed]` or `#[element_size = variable]`",
                ));
            };
            if expr_path.path.is_ident("fixed") {
                attributes.element_size = Some(ElementSize::Fixed);
            } else if expr_path.path.is_ident("variable") {
                attributes.element_size = Some(ElementSize::Variable);
            } else {
                return Err(syn::Error::new_spanned(
                    attr,
                    "element_size must use the form `#[element_size = fixed]` or `#[element_size = variable]`",
                ));
            }
        } else if attr.path().is_ident("element_layout") {
            return Err(syn::Error::new_spanned(
                attr,
                "`#[element_layout = prefix]` has been replaced by `#[element_size = variable]`",
            ));
        }
    }

    Ok(attributes)
}

fn read_len_expr(
    bytes_expr: proc_macro2::TokenStream,
    offset_expr: proc_macro2::TokenStream,
    len_width: usize,
) -> proc_macro2::TokenStream {
    let integer = match len_width {
        1 => return quote!(unsafe { *(#bytes_expr).as_ptr().add(#offset_expr) } as usize),
        2 => quote!(u16),
        4 => quote!(u32),
        8 => quote!(u64),
        _ => {
            let len_width = usize_lit(len_width);
            return quote!({
                let ptr = unsafe { (#bytes_expr).as_ptr().add(#offset_expr) };
                let mut len = 0usize;
                let mut index = 0usize;
                while index < #len_width {
                    len |= unsafe { *ptr.add(index) as usize } << (index * 8);
                    index += 1;
                }
                len
            });
        }
    };
    quote!(unsafe {
        core::ptr::read_unaligned((#bytes_expr).as_ptr().add(#offset_expr).cast::<#integer>())
            as usize
    })
}

fn variable_getter_tokens(
    value: &FixedValueKind,
    offset: proc_macro2::TokenStream,
) -> syn::Result<proc_macro2::TokenStream> {
    let ty = value.ty();
    match value.access_mode() {
        AccessMode::Copy => match value {
            FixedValueKind::Bool { .. } => Ok(quote! {
                // SAFETY: decoding validated this fixed-width field.
                unsafe { *self.bytes.as_ptr().add(#offset) != 0 }
            }),
            FixedValueKind::Integer { size: 1, .. } => Ok(quote! {
                // SAFETY: decoding validated this one-byte field.
                unsafe { *self.bytes.as_ptr().add(#offset).cast::<#ty>() }
            }),
            FixedValueKind::Integer { .. } => Ok(quote! {
                // SAFETY: decoding validated this fixed-width field.
                unsafe {
                    core::ptr::read_unaligned(self.bytes.as_ptr().add(#offset).cast::<#ty>())
                }
            }),
            FixedValueKind::Array { .. } => Ok(quote! {
                // SAFETY: decoding validated this fixed-width field.
                unsafe {
                    core::ptr::read_unaligned(self.bytes.as_ptr().add(#offset).cast::<#ty>())
                }
            }),
            FixedValueKind::Pubkey { .. } => Err(syn::Error::new_spanned(
                ty,
                format!("Pubkey fields are borrowed by {LAYOUT_NAME}"),
            )),
        },
        AccessMode::Ref => Ok(quote! {
            // SAFETY: decoding validated this field's bounds and alignment. The
            // field type is `Pod`, so every encoded bit pattern is valid.
            unsafe { &*self.bytes.as_ptr().add(#offset).cast::<#ty>() }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::expand_variable_offset_layout;
    use syn::parse_quote;
    //
    //     #[test]
    //     fn variable_offset_layout_reports_padding_for_large_field() {
    //         let item: syn::ItemStruct = parse_quote! {
    //             struct Args {
    //                 flag: u8,
    //                 payload: [u64; 2],
    //             }
    //         };
    //
    //         let error = expand_variable_offset_layout("", &item)
    //             .unwrap_err()
    //             .to_string();
    //         assert!(error.contains("field `payload` needs 7 byte(s) of padding before it"));
    //         assert!(error.contains("starts at offset 8"));
    //     }
    //
    //     #[test]
    //     fn variable_offset_layout_reports_padding_for_optional_payload() {
    //         let item: syn::ItemStruct = parse_quote! {
    //             struct Args {
    //                 flag: u8,
    //                 payload: Option<[u64; 2]>,
    //             }
    //         };
    //
    //         let error = expand_variable_offset_layout("", &item)
    //             .unwrap_err()
    //             .to_string();
    //         assert!(error.contains("field `payload` needs 6 byte(s) of padding before it"));
    //         assert!(error.contains("Option payload would start at offset 2"));
    //         assert!(error.contains("payload starts at offset 8"));
    //     }
    //
    //     #[test]
    //     fn variable_offset_layout_reports_padding_for_vec_elements() {
    //         let item: syn::ItemStruct = parse_quote! {
    //             struct Args {
    //                 flag: u8,
    //                 padding: [u8; 7],
    //                 #[capacity = 2]
    //                 values: Vec<[u64; 2]>,
    //             }
    //         };
    //
    //         let error = expand_variable_offset_layout("", &item)
    //             .unwrap_err()
    //             .to_string();
    //         assert!(error.contains("field `values` needs 7 byte(s) of padding before it"));
    //         assert!(error.contains("element 0 would start at offset 9"));
    //         assert!(error.contains("element 0 starts at offset 16"));
    //     }
    //
    //     #[test]
    //     fn variable_offset_layout_assumes_earlier_padding_errors_are_fixed() {
    //         let item: syn::ItemStruct = parse_quote! {
    //             struct Args {
    //                 flag: u8,
    //                 payload: [u64; 2],
    //                 _pad1: [u8; 7],
    //                 #[capacity = 2]
    //                 values: Vec<[u64; 2]>,
    //             }
    //         };
    //
    //         let error = expand_variable_offset_layout("", &item)
    //             .unwrap_err()
    //             .to_string();
    //         assert!(error.contains("field `payload` needs 7 byte(s) of padding before it"));
    //         assert!(!error.contains("field `values`"));
    //     }
    //
    //     #[test]
    //     fn variable_offset_layout_rejects_alignment_above_eight() {
    //         let item: syn::ItemStruct = parse_quote! {
    //             struct Args {
    //                 big: u128,
    //             }
    //         };
    //
    //         let error = expand_variable_offset_layout("", &item)
    //             .unwrap_err()
    //             .to_string();
    //         assert!(error.contains("field `big` cannot be borrowed by variable_offset_layout"));
    //         assert!(error.contains("alignment is 16 byte(s)"));
    //         assert!(error.contains("8-byte aligned"));
    //     }
    //
    //     #[test]
    //     fn variable_offset_layout_rejects_vec_without_capacity() {
    //         let item: syn::ItemStruct = parse_quote! {
    //             struct Args {
    //                 values: Vec<u16>,
    //             }
    //         };
    //
    //         let error = expand_variable_offset_layout("", &item)
    //             .unwrap_err()
    //             .to_string();
    //         assert!(error.contains("Vec fields in variable_offset_layout require `#[capacity = N]`"));
    //     }
    //
    //     #[test]
    //     fn variable_offset_layout_rejects_capacity_on_non_vec() {
    //         let item: syn::ItemStruct = parse_quote! {
    //             struct Args {
    //                 #[capacity = 2]
    //                 value: u16,
    //             }
    //         };
    //
    //         let error = expand_variable_offset_layout("", &item)
    //             .unwrap_err()
    //             .to_string();
    //         assert!(
    //             error.contains("attributes are allowed on Vec or Option field only"),
    //             "error: {}",
    //             error
    //         );
    //     }
    //
    #[test]
    fn variable_offset_layout_rejects_implicit_without_option() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                value: u16,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0, option = implicit", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains(
            "variable_offset_layout(option = implicit) requires at least one Option<T> field"
        ));
    }

    #[test]
    fn remainder_options_require_a_final_field_and_nonzero_width() {
        for (item, message) in [
            (
                parse_quote!(
                    struct Args {
                        #[remainder]
                        value: Option<u16>,
                        next: u8,
                    }
                ),
                "only on the final field",
            ),
            (
                parse_quote!(
                    struct Args {
                        #[remainder]
                        value: Option<[u8; 0]>,
                    }
                ),
                "nonzero encoded payload size",
            ),
        ] {
            let err = expand_variable_offset_layout("buffer_offset = any", &item).unwrap_err();
            assert!(err.to_string().contains(message), "{err}");
        }
    }

    #[test]
    fn variable_offset_layout_rejects_implicit_with_vec() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                value: Option<u16>,
                #[flexible = 1]
                payload: Vec<u8>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0, option = implicit", &item)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("variable_offset_layout(option = implicit) does not support Vec fields")
        );
    }

    #[test]
    fn variable_offset_layout_rejects_implicit_with_ambiguous_subset_sums() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                first: Option<u8>,
                second: Option<u16>,
                #[remainder]
                third: Option<[u8; 3]>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0, option = implicit", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains(
            "variable_offset_layout(option = implicit) requires Option<T> payload sizes to have unique subset sums"
        ));
    }

    #[test]
    fn variable_offset_layout_rejects_unknown_parameters() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                value: u16,
            }
        };

        let error = expand_variable_offset_layout("foo = bar", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains(
            "variable_offset_layout only supports `option = implicit`, `buffer_offset = 0..=7`, and `buffer_offset = any`"
        ));
    }

    #[test]
    fn variable_offset_layout_requires_buffer_offset() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                value: u16,
            }
        };

        let error = expand_variable_offset_layout("", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains(
            "variable_offset_layout requires `buffer_offset = 0..=7` or `buffer_offset = any`"
        ));
    }

    #[test]
    fn variable_offset_layout_rejects_invalid_buffer_offset() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                value: u16,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 8", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains("buffer_offset must be in the range 0..=7"));
    }

    #[test]
    fn variable_offset_layout_accepts_any_buffer_offset() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                value: u64,
                key: Pubkey,
                #[flexible = 1]
                payload: Vec<u8>,
            }
        };

        expand_variable_offset_layout("buffer_offset = any", &item).unwrap();
    }

    #[test]
    fn variable_offset_layout_rejects_unsupported_buffer_offset_identifiers() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                value: u16,
            }
        };

        for args in ["buffer_offset = dynamic", "buffer_offset = unknown"] {
            let error = expand_variable_offset_layout(args, &item)
                .unwrap_err()
                .to_string();
            assert!(error.contains("buffer_offset must be an integer in 0..=7 or `any`"));
        }
    }

    #[test]
    fn variable_offset_layout_rejects_borrowed_field_requiring_alignment_with_any_offset() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                values: [u64; 2],
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = any", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains("field `values` cannot be borrowed with `buffer_offset = any`"));
        assert!(error.contains("requires 8-byte alignment"));
    }

    #[test]
    fn variable_offset_layout_rejects_vec_slice_requiring_alignment_with_any_offset() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 1]
                values: Vec<u16>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = any", &item)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("field `values` cannot expose a slice view with `buffer_offset = any`")
        );
        assert!(error.contains("require 2-byte alignment"));
    }

    #[test]
    fn variable_offset_layout_accepts_flexible_len_width_eight() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                tag: u8,
                #[flexible = 8]
                payload: Vec<u8>,
            }
        };

        expand_variable_offset_layout("buffer_offset = 0", &item).unwrap();
    }

    #[test]
    fn variable_offset_layout_requires_element_size_for_user_defined_vec() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 1]
                entries: Vec<Entry>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains(
            "Vec fields with user-defined layout element types require `#[element_size = fixed]` or `#[element_size = variable]`"
        ));
    }

    #[test]
    fn variable_offset_layout_accepts_fixed_element_size_for_user_defined_vec() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 1]
                #[element_size = fixed]
                entries: Vec<Entry>,
            }
        };

        expand_variable_offset_layout("buffer_offset = 0", &item).unwrap();
    }

    #[test]
    fn variable_offset_layout_accepts_variable_element_size_for_user_defined_vec() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 1]
                #[element_size = variable]
                entries: Vec<Entry>,
            }
        };

        expand_variable_offset_layout("buffer_offset = 0", &item).unwrap();
    }

    #[test]
    fn variable_offset_layout_rejects_element_size_for_supported_vec() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 1]
                #[element_size = fixed]
                payload: Vec<u8>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains(
            "`#[element_size = ...]` is only supported for user-defined layout element types"
        ));
    }

    #[test]
    fn variable_offset_layout_rejects_invalid_element_size() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 1]
                #[element_size = prefix]
                entries: Vec<Entry>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains(
            "element_size must use the form `#[element_size = fixed]` or `#[element_size = variable]`"
        ));
    }

    #[test]
    fn variable_offset_layout_rejects_old_element_layout_attribute() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 1]
                #[element_layout = prefix]
                entries: Vec<Entry>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains(
            "`#[element_layout = prefix]` has been replaced by `#[element_size = variable]`"
        ));
    }

    #[test]
    fn variable_offset_layout_rejects_invalid_flexible_len_width() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 9]
                payload: Vec<u8>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains("flexible must be in the range 1..=8"));
    }

    #[test]
    fn variable_offset_layout_rejects_extendable_vec() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[extendable = 1]
                payload: Vec<u8>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains("use `#[flexible = N]`"));
    }

    #[test]
    fn variable_offset_layout_rejects_borrowed_field_when_buffer_offset_prevents_alignment() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                values: [u64; 2],
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 1", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains("field `values` cannot be borrowed with `buffer_offset = 1`"));
        assert!(error.contains("must be 8-byte aligned"));
    }

    #[test]
    fn variable_offset_layout_rejects_fixed_misaligned_vec_slice() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                flag: u8,
                #[flexible = 1]
                values: Vec<u64>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains("field `values` cannot expose a slice view"));
        assert!(error.contains("element 0 would start at offset 2"));
    }

    #[test]
    fn variable_offset_layout_rejects_vec_bool() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                #[flexible = 1]
                values: Vec<bool>,
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Vec<bool> is not supported by variable_offset_layout"));
    }

    #[test]
    fn variable_offset_layout_rejects_borrowed_field_after_unstable_variable_field() {
        let item: syn::ItemStruct = parse_quote! {
            struct Args {
                tag: u8,
                #[flexible = 1]
                prefix: Vec<u8>,
                values: [u64; 2],
            }
        };

        let error = expand_variable_offset_layout("buffer_offset = 0", &item)
            .unwrap_err()
            .to_string();
        assert!(error.contains("field `values` cannot be borrowed"));
        assert!(error.contains("earlier variable-sized fields make its actual address vary"));
    }
}
