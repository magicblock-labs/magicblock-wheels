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
///     #[tag = 1] Stop,
///     #[tag = 7] Move(Index),
/// }
///
/// let bytes = Action::Move(Index { value: 42 }).encode()?;
/// assert_eq!(bytes, &[7, 42]);
/// let (action, next) = Action::decode_prefix(&[7, 42, 9])?;
/// let ActionView::Move(index) = action else { panic!("expected Move") };
/// assert_eq!(index.bytes(), &[42]);
/// assert_eq!(next, &[9]);
/// # Ok::<(), wheels::DataLayoutError>(())
/// ```
///
/// Each tagged variant needs its own wire ID.
///
/// ```compile_fail
/// use wheels::enum_layout;
/// #[enum_layout]
/// enum Action {
///     #[tag = 7] Read,
///     #[tag = 7] Write,
/// }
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
/// enum Action { #[tag = 1] First(One), #[tag = 2] Second(Two) }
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
