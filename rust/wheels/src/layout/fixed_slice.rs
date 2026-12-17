use super::{fixed_data_len, Decodable, LayoutBounds};
use crate::DataLayoutError;

///
/// Borrowed view over a `Vec<T>` field whose elements are fixed-size layouts.
///
/// Users do not write this type in their layout structs. They continue to write
/// `Vec<T>`. For supported scalar/POD element types, generated getters return
/// `&[T]`. For user-defined fixed-size layout element types, generated getters
/// return `FixedLayoutSlice<'a, T>` so callers can access each element as
/// `T::View<'a>`.
///
/// # Why it exists
///
/// - Users continue to write `Vec<T>` in layout structs.
/// - Generated views can return `&[T]` for supported scalar/POD element types,
///   but not for user-defined layout types whose public decoded form is
///   `T::View<'a>`.
/// - Generated views should still expose collection-like access through `len`,
///   `is_empty`, `get`, `iter`, and `as_bytes`.
/// - `FixedLayoutSlice` adapts generated Vec payloads into borrowed
///   `T::View<'a>` values without allocation.
/// - Variable-size element layouts use `VariableLayoutSlice` instead.
///
/// A `FixedLayoutSlice` contains exactly `len * element_width` bytes of active
/// Vec payload. [`LayoutBounds::FIXED_DATA_LEN`] supplies the stride, including
/// for a variable-offset element wrapping a fixed-width child. For fixed-capacity Vec fields in
/// `fixed_offset_layout`, generated getters slice out only the active elements;
/// reserved trailing storage remains part of the parent layout and is exposed
/// separately through the generated `<field>_capacity()` method.
///
/// In a fixed-offset parent every slot must satisfy the child's declared
/// offset. With two 39-byte slots, the first starts at byte 8 and the next at 47.
///
/// ```compile_fail,E0080
/// # extern crate alloc;
/// use wheels::fixed_offset_layout;
/// #[fixed_offset_layout(buffer_offset = 0)]
/// struct Child { key: [u8; 32], tag: [u8; 7] }
/// #[fixed_offset_layout(buffer_offset = 0)]
/// struct Parent {
///     pad: [u8; 7],
///     #[capacity = 2]
///     entries: Vec<Child>,
/// }
/// ```
///
#[derive(Clone, Copy, Debug)]
pub struct FixedLayoutSlice<'a, T>
where
    T: Decodable + LayoutBounds,
{
    bytes: &'a [u8],
    _marker: core::marker::PhantomData<T>,
}

impl<'a, T> FixedLayoutSlice<'a, T>
where
    T: Decodable + LayoutBounds,
{
    pub fn new(bytes: &'a [u8]) -> Result<Self, DataLayoutError> {
        let width = fixed_data_len::<T>();
        if width == 0 || !bytes.len().is_multiple_of(width) {
            return Err(DataLayoutError::InvalidDataLength);
        }

        for chunk in bytes.chunks_exact(width) {
            <T as Decodable>::decode(chunk)?;
        }

        Ok(Self {
            bytes,
            _marker: core::marker::PhantomData,
        })
    }

    /// Creates a view without validating its element boundaries or contents.
    ///
    /// # Safety
    ///
    /// `bytes` must contain only fully validated, consecutive `T` records.
    #[doc(hidden)]
    #[inline(always)]
    pub unsafe fn new_unchecked(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            _marker: core::marker::PhantomData,
        }
    }

    pub fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len() / fixed_data_len::<T>()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<T::View<'a>> {
        if index >= self.len() {
            return None;
        }

        let width = fixed_data_len::<T>();
        let start = index * width;
        let end = start + width;
        Some(
            <T as Decodable>::decode(&self.bytes[start..end])
                .expect("validated fixed-size layout element"),
        )
    }

    pub fn iter(&self) -> FixedLayoutSliceIter<'a, T> {
        FixedLayoutSliceIter {
            bytes: self.bytes,
            _marker: core::marker::PhantomData,
        }
    }
}

pub struct FixedLayoutSliceIter<'a, T>
where
    T: Decodable + LayoutBounds,
{
    bytes: &'a [u8],
    _marker: core::marker::PhantomData<T>,
}

impl<'a, T> Iterator for FixedLayoutSliceIter<'a, T>
where
    T: Decodable + LayoutBounds,
{
    type Item = T::View<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.bytes.is_empty() {
            return None;
        }

        let (element, remaining) = self.bytes.split_at(fixed_data_len::<T>());
        self.bytes = remaining;
        Some(<T as Decodable>::decode(element).expect("validated fixed-size layout element"))
    }
}
