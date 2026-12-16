/// Direct enum fields in a variable-offset layout use the enum's decoder
/// to find the selected payload. A final `#[remainder]` field supplies an
/// exact slice to enums that use the payload length as their discriminator.
///
/// ```
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout, layout::{Encodable, PrefixDecodable}};
///
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Index { value: u8 }
///
/// #[enum_layout]
/// enum Action {
///     Clear,
///     Read(Index),
///     Write(Index),
/// }
///
/// assert_eq!(Action::Clear.encode()?, &[0]);
/// assert_eq!(Action::Read(Index { value: 7 }).encode()?, &[1, 7]);
/// assert_eq!(Action::Write(Index { value: 7 }).encode()?, &[2, 7]);
/// let (action, next) = Action::decode_prefix(&[1, 7, 9])?;
/// let ActionView::Read(index) = action else { panic!("expected Read") };
/// assert_eq!(index.bytes(), &[7]);
/// assert_eq!(next, &[9]);
/// # Ok::<(), wheels::DataLayoutError>(())
/// ```
///
/// Appending a variant preserves earlier wire tags. Explicit tags are unsupported.
///
/// ```compile_fail
/// use wheels::enum_layout;
/// #[enum_layout]
/// enum Action { #[tag = 7] Read }
/// ```
///
/// Length-based formats require a distinct fixed size for each payload.
/// Here both variants would encode as one byte.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Index { value: u8 }
/// #[enum_layout(discriminator = len)]
/// enum Lookup { Source(Index), Destination(Index) }
/// ```
///
/// A variable-size child cannot identify a variant by a single length.
///
/// ```compile_fail,E0277
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Index { value: Option<u8> }
/// #[enum_layout(discriminator = len)]
/// enum Lookup { Empty, ByIndex(Index) }
/// ```
///
/// A length-discriminated enum needs its caller to supply its boundary.
/// This parent cannot tell where the enum ends and the nonce starts.
///
/// ```compile_fail,E0277
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Index { value: u8 }
/// #[enum_layout(discriminator = len)]
/// enum Lookup { Empty, ByIndex(Index) }
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Command { lookup: Lookup, nonce: u8 }
/// ```
///
/// A tagged enum that wraps an exact-only child also needs an exact frame.
/// A following field would leave the child's boundary ambiguous.
///
/// ```compile_fail,E0277
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[enum_layout(discriminator = len)]
/// enum Close { Plain }
/// #[enum_layout]
/// enum Action { Idle, Close(Close) }
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Command { action: Action, nonce: u8 }
/// ```
///
/// All variants must be decodable at the same enum start address.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = 1)]
/// struct One { value: u8 }
/// #[variable_offset_layout(buffer_offset = 2)]
/// struct Two { value: u8 }
/// #[enum_layout]
/// enum Action { First(One), Second(Two) }
/// ```
pub trait EnumLayout:
    super::Encodable + super::Decodable + super::LayoutBounds + super::LayoutPlacement
{
}

/// All variants share an enum start address. Work backwards from each child's
/// placement, allowing one byte before it when the enum writes a tag.
#[doc(hidden)]
pub const fn enum_buffer_offset(children: &[Option<usize>], header: usize) -> Option<usize> {
    let mut required = None;
    let mut i = 0;
    while i < children.len() {
        if let Some(child) = children[i] {
            let offset = (child + 8 - header) % 8;
            if let Some(previous) = required {
                assert!(
                    previous == offset,
                    "enum payloads require incompatible buffer offsets"
                );
            }
            required = Some(offset);
        }
        i += 1;
    }
    required
}

#[doc(hidden)]
pub const fn check_variant_lengths(lengths: &[usize]) {
    let mut i = 0;
    while i < lengths.len() {
        let mut j = 0;
        while j < i {
            assert!(
                lengths[i] != lengths[j],
                "enum variants must have distinct encoded lengths"
            );
            j += 1;
        }
        i += 1;
    }
}

#[doc(hidden)]
pub const fn variant_len_bound(lengths: &[usize], minimum: bool) -> usize {
    let mut bound = lengths[0];
    let mut i = 1;
    while i < lengths.len() {
        let len = lengths[i];
        if (minimum && len < bound) || (!minimum && len > bound) {
            bound = len;
        }
        i += 1;
    }
    bound
}

/// Compile-time framing used by the enum macro. The macro names each concrete
/// payload, so Rust can select its inherent prefix reader when one exists.
/// Otherwise the trait method below reads the payload as an exact frame.
#[doc(hidden)]
pub mod decode {
    use crate::{
        layout::{Decodable, PrefixDecodable},
        DataLayoutError,
    };

    pub struct Payload<T>(core::marker::PhantomData<T>);

    impl<T: PrefixDecodable> Payload<T> {
        pub const SELF_DELIMITING: bool = true;

        #[inline]
        pub fn read(bytes: &[u8]) -> Result<(T::View<'_>, &[u8]), DataLayoutError> {
            T::decode_prefix(bytes)
        }
    }

    pub trait ExactPayload<T: Decodable> {
        const SELF_DELIMITING: bool = false;

        #[inline]
        fn read(bytes: &[u8]) -> Result<(T::View<'_>, &[u8]), DataLayoutError> {
            Ok((T::decode(bytes)?, &bytes[bytes.len()..]))
        }
    }

    impl<T: Decodable> ExactPayload<T> for Payload<T> {}

    /// Identifies the enum and whether all its payloads can read a prefix.
    pub struct Decoder<T, const SELF_DELIMITING: bool>(core::marker::PhantomData<T>);

    pub trait Tagged {
        type Decoder;
        type View<'a>;
        fn read(bytes: &[u8]) -> Result<(Self::View<'_>, &[u8]), DataLayoutError>;
    }

    impl<T: Tagged<Decoder = Decoder<T, true>>> PrefixDecodable for T {
        type View<'a> = T::View<'a>;

        #[inline]
        fn decode_prefix(bytes: &[u8]) -> Result<(Self::View<'_>, &[u8]), DataLayoutError> {
            T::read(bytes)
        }
    }
}
