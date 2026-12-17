use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::{
    spanned::Spanned, Attribute, Expr, ExprLit, GenericArgument, Lit, LitInt, PathArguments, Type,
    TypePath,
};

/// The same encoder runs on fields borrowed from a struct or a named enum variant.
pub(crate) struct StructEncoder {
    pub(crate) encoded_len: TokenStream,
    write_fields: TokenStream,
    name: syn::Ident,
}

impl StructEncoder {
    pub(crate) fn new(
        name: &syn::Ident,
        encoded_len: TokenStream,
        write_fields: TokenStream,
    ) -> Self {
        Self {
            name: name.clone(),
            encoded_len,
            write_fields,
        }
    }

    pub(crate) fn binding(index: usize) -> syn::Ident {
        format_ident!("__field{index}")
    }

    pub(crate) fn pattern(fields: &syn::FieldsNamed) -> TokenStream {
        let bindings = fields.named.iter().enumerate().map(|(index, field)| {
            let name = field.ident.as_ref().expect("named field");
            let binding = Self::binding(index);
            quote!(#name: #binding)
        });
        quote!({ #(#bindings),* })
    }

    pub(crate) fn encode_to(&self, length: &TokenStream) -> TokenStream {
        let name = &self.name;
        let write = &self.write_fields;
        quote! {
            let len: ::core::result::Result<usize, ::wheels::DataLayoutError> = { #length };
            let encoded_len = len?;
            if out.len() < encoded_len {
                ::pinocchio_log::log!(
                    "bytes [len={}] are too small to encode {} which needs {} bytes",
                    out.len(), stringify!(#name), encoded_len,
                );
                return Err(::wheels::DataLayoutError::OutputBufferTooSmall);
            }
            let (bytes, remaining) = out.split_at_mut(encoded_len);
            #write
            Ok(remaining)
        }
    }

    pub(crate) fn impl_for_struct(&self, fields: &syn::FieldsNamed) -> TokenStream {
        let name = &self.name;
        let pattern = Self::pattern(fields);
        let length = &self.encoded_len;
        let write = self.encode_to(&quote!(self.encoded_len()));
        quote! {
            impl ::wheels::layout::Encodable for #name {
                fn encoded_len(&self) -> ::core::result::Result<usize, ::wheels::DataLayoutError> {
                    let Self #pattern = self;
                    #length
                }

                fn encode_to<'a>(&self, out: &'a mut [u8]) -> ::core::result::Result<&'a mut [u8], ::wheels::DataLayoutError> {
                    let Self #pattern = self;
                    #write
                }
            }
        }
    }
}

// An 8-byte flexible length header can encode far beyond practical account
// sizes. Generated layout bounds are `usize` constants computed as
// `len_width + max_len * elem_size`, so accepting the full `u64::MAX` range
// would make those bounds overflow instead of being useful API.
pub(crate) const MAX_SUPPORTED_VEC_LEN: usize = u32::MAX as usize;

/// Where the input slice can start relative to an eight-byte boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferOffset {
    /// The starting address must have this remainder modulo eight.
    ///
    /// - With `buffer_offset = 2`, a slice can start at byte 2 or 10 of an eight-byte-aligned buffer.
    Fixed(usize),

    /// The slice can start at any address. Borrowed fields must work at every address.
    Any,
}

impl BufferOffset {
    pub(crate) fn parse(expr: &Expr) -> syn::Result<Self> {
        match expr {
            Expr::Path(path) if path.qself.is_none() && path.path.is_ident("any") => Ok(Self::Any),
            Expr::Lit(ExprLit {
                lit: Lit::Int(lit), ..
            }) => {
                let offset = lit.base10_parse::<usize>()?;
                if offset > 7 {
                    return Err(syn::Error::new_spanned(
                        lit,
                        "buffer_offset must be in the range 0..=7",
                    ));
                }
                Ok(Self::Fixed(offset))
            }
            _ => Err(syn::Error::new_spanned(
                expr,
                "buffer_offset must be an integer in 0..=7 or `any`",
            )),
        }
    }

    pub(crate) fn value(self) -> Option<usize> {
        match self {
            Self::Fixed(value) => Some(value),
            Self::Any => None,
        }
    }

    pub(crate) fn layout_placement_impl(self, ty: &syn::Ident) -> proc_macro2::TokenStream {
        let offset = match self {
            Self::Fixed(value) => quote!(::core::option::Option::Some(#value)),
            Self::Any => quote!(::core::option::Option::None),
        };
        quote! {
            impl ::wheels::layout::LayoutPlacement for #ty {
                const BUFFER_OFFSET: ::core::option::Option<usize> = #offset;
            }
        }
    }
}

/// An anonymous block shares the imports while keeping function-local payload types in scope.
pub(crate) fn comptime_checks(checks: TokenStream) -> TokenStream {
    if checks.is_empty() {
        return checks;
    }
    quote! {
        const _: () = {
            #[allow(unused_imports)]
            use ::wheels::layout::__comptime_checks::*;
            #checks
        };
    }
}

pub(crate) fn any_child_placement_assertion(
    child: &Type,
    field: &syn::Ident,
) -> proc_macro2::TokenStream {
    let doc = format!("Field `{field}`");
    let message = format!("field `{field}` requires a child with `buffer_offset = any` because the parent can start anywhere");
    quote! {
        #[doc = #doc]
        const _: () = assert!(accepts_offset::<#child>(::core::option::Option::None), #message);
    }
}

/// How a read-only getter returns a built-in field value.
pub(crate) enum AccessMode {
    /// Copy a value of up to eight bytes out of the buffer, as for `amount: u64`.
    Copy,

    /// Borrow a larger value from the buffer, as for `authority: Pubkey`.
    Ref,
}

/// The built-in field types for which both macros know the size and alignment.
///
/// For a `Vec<T>` field, the macros classify each element by its type `T`.
/// Here `U64` refers to `solana_zero_copy::unaligned::U64`.
///
/// | Field type | `ty` | Variant | `size` (bytes) | `align` (bytes) |
/// | --- | --- | --- | ---: | ---: |
/// | `u64` | `u64` | `Integer` | 8 | 8 |
/// | `[u8; 32]` | `[u8; 32]` | `Pod` | 32 | 1 |
/// | `[[u16; 2]; 4]` | `[[u16; 2]; 4]` | `Pod` | 16 | 2 |
/// | `Vec<[u8; 8]>` | `[u8; 8]` | `Pod` | 8 | 1 |
/// | `Vec<U64>` | `U64` | `Pod` | 8 | 1 |
///
/// When `#[flexible = 1] amounts: Vec<U64>` starts at byte 0, the count
/// occupies byte 0. With three elements, their starting offsets are 1, 9,
/// and 17. Each element occupies 8 bytes, giving a 24-byte payload and a
/// 25-byte field including the count.
#[derive(Clone)]
pub(crate) enum FixedValueKind {
    /// A one-byte boolean, as in `enabled: bool`. Zero decodes as false.
    Bool { ty: Type },

    /// A signed or unsigned Rust integer, as in `amount: u64`.
    Integer { ty: Type, size: usize, align: usize },

    /// A 32-byte Solana address, written as `Pubkey` or `Address`.
    Pubkey { ty: Type },

    /// An integer array or a supported Solana unaligned vector element
    /// accessed through its `bytemuck::Pod` representation.
    Pod {
        /// Rust type of one value. For a `Vec<T>` field, this is `T`.
        ty: Type,
        /// Encoded width of one value in bytes. In a vector this is the element stride.
        size: usize,
        /// Required alignment in bytes. A typed borrow must start at an address
        /// that is a multiple of this value.
        align: usize,
    },
}

impl FixedValueKind {
    pub(crate) fn ty(&self) -> &Type {
        match self {
            Self::Bool { ty }
            | Self::Integer { ty, .. }
            | Self::Pubkey { ty }
            | Self::Pod { ty, .. } => ty,
        }
    }

    pub(crate) fn size(&self) -> usize {
        match self {
            Self::Bool { .. } => 1,
            Self::Pubkey { .. } => 32,
            Self::Integer { size, .. } | Self::Pod { size, .. } => *size,
        }
    }

    pub(crate) fn align(&self) -> usize {
        match self {
            Self::Bool { .. } | Self::Pubkey { .. } => 1,
            Self::Integer { align, .. } | Self::Pod { align, .. } => *align,
        }
    }

    pub(crate) fn access_mode(&self) -> AccessMode {
        if self.size() > 8 {
            AccessMode::Ref
        } else {
            AccessMode::Copy
        }
    }

    pub(crate) fn needs_pod_bound(&self) -> bool {
        matches!(self, Self::Pubkey { .. } | Self::Pod { .. })
    }

    pub(crate) fn size_expr(&self) -> proc_macro2::TokenStream {
        match self {
            Self::Pubkey { .. } => quote!(32usize),
            _ => {
                let ty = self.ty();
                quote!(core::mem::size_of::<#ty>())
            }
        }
    }
}

pub(crate) fn parse_value_kind(
    ty: &Type,
    unsupported_field_message: &str,
) -> syn::Result<FixedValueKind> {
    if is_bool(ty) {
        return Ok(FixedValueKind::Bool { ty: ty.clone() });
    }

    if is_pubkey(ty) {
        return Ok(FixedValueKind::Pubkey { ty: ty.clone() });
    }

    if let Some((size, align)) = integer_size_and_align(ty) {
        return Ok(FixedValueKind::Integer {
            ty: ty.clone(),
            size,
            align,
        });
    }

    let (size, align) = fixed_array_size_and_align(ty, unsupported_field_message)?;
    Ok(FixedValueKind::Pod {
        ty: ty.clone(),
        size,
        align,
    })
}

pub(crate) fn parse_vec_value_kind(
    ty: &Type,
    unsupported_field_message: &str,
    schema_checks: &mut Vec<TokenStream>,
) -> syn::Result<FixedValueKind> {
    let Some(size) = solana_unaligned_integer_size(ty) else {
        return parse_value_kind(ty, unsupported_field_message);
    };

    // An imported name can be shadowed. Verify the representation used by
    // the offset calculations and borrowed slice getters in the caller's crate.
    let message =
        format!("unaligned vector elements of this type must have size {size} and alignment 1");
    schema_checks.push(quote_spanned! {ty.span()=>
        const _: () = ::core::assert!(
            ::core::mem::size_of::<#ty>() == #size && ::core::mem::align_of::<#ty>() == 1,
            #message,
        );
    });
    Ok(FixedValueKind::Pod {
        ty: ty.clone(),
        size,
        align: 1,
    })
}

fn solana_unaligned_integer_size(ty: &Type) -> Option<usize> {
    let Type::Path(TypePath { qself: None, path }) = ty else {
        return None;
    };
    if path
        .segments
        .iter()
        .any(|segment| !segment.arguments.is_none())
    {
        return None;
    }
    let mut segments = path.segments.iter();
    let name = &segments.next_back()?.ident;
    if !path.is_ident(name)
        && !segments
            .map(|segment| &segment.ident)
            .eq(["solana_zero_copy", "unaligned"])
    {
        return None;
    }
    match name.to_string().as_str() {
        "U16" => Some(2),
        "U32" => Some(4),
        "U64" => Some(8),
        _ => None,
    }
}

pub(crate) fn ensure_allow_dead_code(attrs: &mut Vec<Attribute>) {
    if attrs.iter().any(is_allow_dead_code) {
        return;
    }

    attrs.push(syn::parse_quote!(#[allow(dead_code)]));
}

fn is_allow_dead_code(attr: &Attribute) -> bool {
    if !attr.path().is_ident("allow") {
        return false;
    }

    let mut found = false;
    let _ = attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("dead_code") {
            found = true;
        }
        Ok(())
    });
    found
}

pub(crate) fn impl_where_clause(bounds: &[proc_macro2::TokenStream]) -> proc_macro2::TokenStream {
    if bounds.is_empty() {
        quote!()
    } else {
        quote!(where #(#bounds,)*)
    }
}

pub(crate) fn strip_field_attr(attrs: &mut Vec<Attribute>, field_attributes: &[&str]) {
    attrs.retain(|attr| {
        !field_attributes
            .iter()
            .any(|attribute| attr.path().is_ident(attribute))
    });
}

pub(crate) fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(TypePath { path, .. }) = ty else {
        return None;
    };
    let segment = path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    let GenericArgument::Type(inner) = args.args.first()? else {
        return None;
    };
    Some(inner)
}

pub(crate) fn vec_inner<'a>(ty: &'a Type, layout_name: &str) -> syn::Result<Option<&'a Type>> {
    let Type::Path(TypePath { path, .. }) = ty else {
        return Ok(None);
    };
    let Some(segment) = path.segments.last() else {
        return Ok(None);
    };
    if segment.ident != "Vec" {
        return Ok(None);
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(syn::Error::new_spanned(
            &segment.arguments,
            format!("Vec requires exactly one type argument in {layout_name}: Vec<T>"),
        ));
    };
    if args.args.len() != 1 {
        return Err(syn::Error::new_spanned(
            args,
            format!("Vec requires exactly one type argument in {layout_name}: Vec<T>"),
        ));
    }

    let Some(GenericArgument::Type(elem_ty)) = args.args.first() else {
        return Err(syn::Error::new_spanned(args, "Vec element must be a type"));
    };

    Ok(Some(elem_ty))
}

fn integer_primitive_name(ty: &Type) -> Option<String> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    if type_path.qself.is_some() || type_path.path.segments.len() != 1 {
        return None;
    }
    let ident = type_path.path.segments[0].ident.to_string();
    match ident.as_str() {
        "i8" | "u8" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64" | "i128" | "u128" | "isize"
        | "usize" => Some(ident),
        _ => None,
    }
}

pub(crate) fn is_string(ty: &Type) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    type_path.qself.is_none()
        && type_path.path.segments.len() == 1
        && type_path.path.segments[0].ident == "String"
}

pub(crate) fn is_bool(ty: &Type) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    type_path.qself.is_none()
        && type_path.path.segments.len() == 1
        && type_path.path.segments[0].ident == "bool"
}

pub(crate) fn is_pubkey(ty: &Type) -> bool {
    let Type::Path(TypePath { qself: None, path }) = ty else {
        return false;
    };

    let mut segments = path.segments.iter();
    let Some(first) = segments.next() else {
        return false;
    };
    let second = segments.next();
    if segments.next().is_some() {
        return false;
    }

    if let Some(second) = second {
        return (first.ident == "wheels" && second.ident == "Pubkey")
            || (first.ident == "pinocchio" && second.ident == "Address");
    }

    first.ident == "Pubkey" || first.ident == "Address"
}

pub(crate) fn usize_lit(value: usize) -> LitInt {
    LitInt::new(&value.to_string(), Span::call_site())
}

fn integer_size_and_align(ty: &Type) -> Option<(usize, usize)> {
    match integer_primitive_name(ty).as_deref() {
        Some("i8" | "u8") => Some((1, 1)),
        Some("i16" | "u16") => Some((2, 2)),
        Some("i32" | "u32") => Some((4, 4)),
        Some("i64" | "u64") => Some((8, 8)),
        Some("i128" | "u128") => Some((16, 16)),
        Some("isize" | "usize") => {
            let size = core::mem::size_of::<usize>();
            Some((size, size))
        }
        _ => None,
    }
}

fn fixed_array_size_and_align(
    ty: &Type,
    unsupported_field_message: &str,
) -> syn::Result<(usize, usize)> {
    let Type::Array(array) = ty else {
        return Err(syn::Error::new_spanned(ty, unsupported_field_message));
    };

    let Expr::Lit(ExprLit {
        lit: Lit::Int(len_lit),
        ..
    }) = &array.len
    else {
        return Err(syn::Error::new_spanned(
            &array.len,
            "array length must be an integer literal",
        ));
    };

    let len = len_lit.base10_parse::<usize>()?;
    let (elem_size, elem_align) = if let Some(size_align) = integer_size_and_align(&array.elem) {
        size_align
    } else {
        fixed_array_size_and_align(&array.elem, unsupported_field_message)?
    };

    Ok((len * elem_size, elem_align))
}
