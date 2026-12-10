use super::{LayoutBounds, PrefixDecodable};
use crate::DataLayoutError;

/// Borrowed view over a `Vec<T>` field whose elements are self-delimiting layouts.
///
/// Declare the field as `Vec<T>` in your struct. The generated getter returns
/// `VariableLayoutSlice<'a, T>` in two cases.
///
/// - A counted vector uses `#[flexible = N]` and `#[element_size = variable]`.
/// - A final `#[remainder]` vector stores consecutive child records up to the
///   end of the input slice. Its children may have fixed or variable widths.
///
/// [`FixedLayoutSlice`](super::FixedLayoutSlice) locates each element using
/// its fixed encoded width. This view can also walk variable-width elements.
/// Each call to [`T::decode_prefix()`](PrefixDecodable::decode_prefix) reads
/// one child and returns the bytes after it.
///
/// # Tradeoffs
///
/// - [`iter()`](Self::iter) walks the elements in order without allocating.
/// - [`len()`](Self::len) is O(1). For a counted vector, the parent reads the
///   count from the length header. For a remainder vector, the parent counts
///   the children as it validates them and saves the count in the decoded view.
/// - [`get(index)`](Self::get) jumps directly to an entry in a remainder vector
///   with a known fixed element width. Otherwise it walks the preceding entries
///   to locate the requested one. Use `iter()` when reading every entry in order.
/// - Elements must implement [`PrefixDecodable`]. A child with its own
///   `#[remainder]` or implicit options needs an exact slice and cannot identify
///   the next sibling. Each child in a remainder vector must also occupy at least
///   one byte, so an empty tail unambiguously means zero entries.
#[derive(Clone, Copy, Debug)]
pub struct VariableLayoutSlice<'a, T>
where
    T: PrefixDecodable,
{
    bytes: &'a [u8],
    len: usize,
    // Zero selects sequential access for records without a known fixed width.
    stride: usize,
    _marker: core::marker::PhantomData<T>,
}

impl<'a, T> VariableLayoutSlice<'a, T>
where
    T: PrefixDecodable,
{
    fn from_parts(bytes: &'a [u8], len: usize, stride: usize) -> Self {
        Self {
            bytes,
            len,
            stride,
            _marker: core::marker::PhantomData,
        }
    }

    pub fn new(bytes: &'a [u8], len: usize) -> Result<Self, DataLayoutError> {
        let mut remaining = bytes;

        for _ in 0..len {
            remaining = Self::after_first(remaining)?;
        }

        if !remaining.is_empty() {
            return Err(DataLayoutError::InvalidDataLength);
        }

        Ok(Self::from_parts(bytes, len, 0))
    }

    fn after_first(bytes: &[u8]) -> Result<&[u8], DataLayoutError> {
        let (_, rest) = T::decode_prefix(bytes)?;
        if rest.len() >= bytes.len() {
            return Err(DataLayoutError::InvalidDataLength);
        }
        Ok(rest)
    }

    /// Validates and counts the records in a headerless tail.
    #[doc(hidden)]
    pub fn count_remainder(mut bytes: &[u8]) -> Result<usize, DataLayoutError>
    where
        T: LayoutBounds,
    {
        let mut count = 0;
        while !bytes.is_empty() {
            let rest = Self::after_first(bytes)?;
            if let Some(width) = T::FIXED_DATA_LEN {
                if bytes.len() - rest.len() != width {
                    return Err(DataLayoutError::InvalidDataLength);
                }
            }
            count += 1;
            bytes = rest;
        }
        Ok(count)
    }

    /// Creates a view without validating its element boundaries or contents.
    ///
    /// # Safety
    ///
    /// `bytes` must contain exactly `len` fully validated `T` records.
    #[doc(hidden)]
    #[inline(always)]
    pub unsafe fn new_unchecked(bytes: &'a [u8], len: usize) -> Self {
        Self::from_parts(bytes, len, 0)
    }

    /// Creates a view from the result of [`Self::count_remainder`].
    ///
    /// # Safety
    ///
    /// `len` must be the validated count for these exact bytes.
    #[doc(hidden)]
    #[inline(always)]
    pub unsafe fn from_remainder_unchecked(bytes: &'a [u8], len: usize) -> Self
    where
        T: LayoutBounds,
    {
        Self::from_parts(bytes, len, T::FIXED_DATA_LEN.unwrap_or(0))
    }

    pub fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    ///
    /// Returns the item at `index`.
    ///
    /// In a remainder vector with a known fixed element width, the byte offset
    /// `index * width` locates the record in O(1). Otherwise, an in-bounds lookup
    /// is linear in `index` because it decodes each preceding record to find the next.
    ///
    pub fn get(&self, index: usize) -> Option<T::View<'a>> {
        if index >= self.len {
            return None;
        }

        if self.stride != 0 {
            let start = index * self.stride;
            let (view, _) = T::decode_prefix(&self.bytes[start..])
                .expect("validated fixed-width layout element");
            return Some(view);
        }
        self.iter().nth(index)
    }

    pub fn iter(&self) -> VariableLayoutSliceIter<'a, T> {
        VariableLayoutSliceIter {
            bytes: self.bytes,
            remaining_len: self.len,
            _marker: core::marker::PhantomData,
        }
    }
}

pub struct VariableLayoutSliceIter<'a, T>
where
    T: PrefixDecodable,
{
    bytes: &'a [u8],
    remaining_len: usize,
    _marker: core::marker::PhantomData<T>,
}

impl<'a, T> Iterator for VariableLayoutSliceIter<'a, T>
where
    T: PrefixDecodable,
{
    type Item = T::View<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining_len == 0 {
            return None;
        }

        let before_len = self.bytes.len();
        let (item, remaining) =
            T::decode_prefix(self.bytes).expect("validated prefix layout element");
        if remaining.len() >= before_len {
            panic!("validated prefix layout element consumed no bytes");
        }

        self.bytes = remaining;
        self.remaining_len -= 1;
        Some(item)
    }
}
