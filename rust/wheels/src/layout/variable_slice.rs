use super::{LayoutBounds, PrefixDecodable};
use crate::DataLayoutError;

/// Borrowed view of consecutive self-delimiting child layouts.
///
/// Generated getters return this view for counted vectors marked
/// `#[element_size = variable]` and for `#[remainder]` vectors of child layouts.
/// The parent reads or computes the element count during decoding, so `len()`
/// is constant time. Iteration borrows the original bytes without allocating.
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
    /// A remainder vector with a known fixed width jumps directly to the record.
    /// Otherwise this walks `index` preceding records.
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
