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
/// #[enum_layout(buffer_offset = any)]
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
/// Named variants declare their own field layout. Here both variants hold a
/// vector, but only `Reserved` reserves space for unused elements. The tag
/// occupies one byte before either payload.
///
/// ```
/// # extern crate alloc;
/// use wheels::{enum_layout, layout::{Decodable, Encodable}};
///
/// #[enum_layout(buffer_offset = any)]
/// pub enum Message {
///     #[fixed_offset_layout]
///     Reserved { #[capacity = 3] items: Vec<u8> },
///     #[variable_offset_layout]
///     Batch { #[flexible = 1] items: Vec<u8> },
/// }
///
/// assert_eq!(Message::Reserved { items: vec![9] }.encode()?, [0, 1, 9, 0, 0]);
/// let wire = Message::Batch { items: vec![9] }.encode()?;
/// assert_eq!(wire, [1, 1, 9]);
/// let MessageView::Batch(args) = Message::decode(&wire)? else { panic!("expected Batch") };
/// let args: MessageBatchView<'_> = args;
/// assert_eq!(args.items(), &[9]);
/// assert_eq!(args.bytes(), &wire[1..]);
/// # Ok::<(), wheels::DataLayoutError>(())
/// ```
///
/// Appending a variant preserves earlier wire tags. Explicit tags are unsupported.
///
/// ```compile_fail
/// use wheels::enum_layout;
/// #[enum_layout(buffer_offset = any)]
/// enum Action { #[tag = 7] Read }
/// ```
///
/// A following borrowed field must be aligned for every variant. Here the enum
/// takes one or two bytes, so the first `u16` could start at byte 2 or byte 3.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Index { value: u8 }
/// #[enum_layout(buffer_offset = any)]
/// enum Action { Clear, Read(Index) }
/// #[variable_offset_layout(buffer_offset = 0)]
/// struct Record { action: Action, #[flexible = 1] samples: Vec<u16> }
/// ```
///
/// Even a fixed-width enum can put the next field at the wrong address. Here
/// the headerless vector starts at byte 1, just after the tag.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[enum_layout(buffer_offset = any)]
/// enum Switch { On, Off }
/// #[variable_offset_layout(buffer_offset = 0)]
/// struct Record { switch: Switch, #[remainder] samples: Vec<u16> }
/// ```
///
/// In a length-based format, a single unit variant decodes directly from an empty frame.
///
/// ```
/// use wheels::{enum_layout, layout::Decodable, DataLayoutError};
///
/// #[enum_layout(buffer_offset = any, discriminator = len)]
/// enum Close { Plain }
///
/// let close: Close = Close::decode(&[])?;
/// assert!(matches!(close, Close::Plain));
/// assert!(matches!(Close::decode(&[0]), Err(DataLayoutError::InvalidDataLength)));
/// # Ok::<(), DataLayoutError>(())
/// ```
///
/// Every variant in a length-based format must have a distinct fixed size.
/// Here both variants would encode as one byte.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Index { value: u8 }
/// #[enum_layout(buffer_offset = any, discriminator = len)]
/// enum Lookup { Source(Index), Destination(Index) }
/// ```
///
/// A tagged child can identify a length-based variant if all its encodings have
/// the same width. A variable-size child cannot identify it by a single length.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Index { value: Option<u8> }
/// #[enum_layout(buffer_offset = any, discriminator = len)]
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
/// #[enum_layout(buffer_offset = any, discriminator = len)]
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
/// #[enum_layout(buffer_offset = any, discriminator = len)]
/// #[derive(Debug)]
/// enum Close { Plain }
/// #[enum_layout(buffer_offset = any)]
/// enum Action { Idle, Close(Close) }
/// #[variable_offset_layout(buffer_offset = any)]
/// struct Command { action: Action, nonce: u8 }
/// ```
///
/// A direct remainder vector also needs an exact frame. Any bytes after its
/// tag belong to the vector, so the enum cannot read a prefix.
///
/// ```compile_fail
/// use wheels::{enum_layout, layout::PrefixDecodable};
/// #[enum_layout(buffer_offset = any)]
/// enum Packet { #[remainder] Data(Vec<u8>) }
/// let _ = Packet::decode_prefix(&[0, 8, 9]);
/// ```
///
/// A tagged enum starting at offset 0 puts every payload at offset 1.
/// The `Second` variant below requires offset 2.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = 1)]
/// struct One { value: u8 }
/// #[variable_offset_layout(buffer_offset = 2)]
/// struct Two { value: u8 }
/// #[enum_layout(buffer_offset = 0)]
/// enum Action { First(One), Second(Two) }
/// ```
///
/// An enum declared `any` requires every payload to accept `any`, including
/// when the payload length selects the variant.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::{enum_layout, variable_offset_layout};
/// #[variable_offset_layout(buffer_offset = 2)]
/// struct Two { value: u8 }
/// #[enum_layout(buffer_offset = any, discriminator = len)]
/// enum Action { Read(Two) }
/// ```
pub trait EnumLayout:
    super::Encodable + super::Decodable + super::LayoutBounds + super::LayoutPlacement
{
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
        layout::{Decodable, LayoutBounds, PrefixDecodable},
        DataLayoutError,
    };

    pub struct Payload<T>(core::marker::PhantomData<T>);

    impl<T: LayoutBounds> Payload<T> {
        pub const FIXED_LEN: usize = T::FIXED_DATA_LEN
            .expect("a length-discriminated variant must have a fixed encoded width");
    }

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
