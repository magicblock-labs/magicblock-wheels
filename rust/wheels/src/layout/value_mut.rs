use alloc::vec::Vec;
use core::marker::PhantomData;

use bytemuck::Pod;
use pinocchio::error::ProgramError;

use super::{Encodable, FixedSizeLayout, LayoutBounds, LayoutWriteGuard};
use crate::DataLayoutError;

/// Mutable slot for an integer or fixed-size integer array accessed by byte copy.
///
/// - `field: u64`
/// - `field: [u16; 2]`
///
/// The macro returns this helper when it cannot guarantee alignment for a
/// mutable reference. For the integer field, `view.field_mut().set(42)`
/// writes the encoded value.
pub struct LayoutCopyMut<'a, T> {
    bytes: &'a mut [u8],
    _marker: PhantomData<T>,
}

impl<'a, T: Pod> LayoutCopyMut<'a, T> {
    #[doc(hidden)]
    #[inline(always)]
    pub fn new(bytes: &'a mut [u8]) -> Self {
        assert_eq!(bytes.len(), core::mem::size_of::<T>());

        // SAFETY: The length was checked immediately above.
        unsafe { Self::__new_unchecked(bytes) }
    }

    /// Creates a mutable copy slot without checking its encoded size.
    ///
    /// # Safety
    ///
    /// `bytes` must contain exactly one encoded `T`.
    #[doc(hidden)]
    #[inline(always)]
    pub unsafe fn __new_unchecked(bytes: &'a mut [u8]) -> Self {
        Self {
            bytes,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn get(&self) -> T {
        // SAFETY: Both constructors guarantee that the slice contains one `T`.
        // `T: Pod` permits reading any initialized bit pattern.
        unsafe { core::ptr::read_unaligned(self.bytes.as_ptr().cast::<T>()) }
    }

    #[inline(always)]
    pub fn set(&mut self, value: T) {
        // SAFETY: Both constructors guarantee enough writable bytes for one
        // `T`; `write_unaligned` does not require pointer alignment.
        unsafe { core::ptr::write_unaligned(self.bytes.as_mut_ptr().cast::<T>(), value) }
    }
}

/// Selects a mutable getter when a preceding child's encoded width determines alignment.
#[doc(hidden)]
pub trait FieldMut<'a, const ALIGNED: bool>: Pod {
    type Handle;

    /// # Safety
    ///
    /// `bytes` must contain exactly one encoded `Self`. When `ALIGNED` is true,
    /// its starting address must also be aligned for `Self`.
    unsafe fn from_slot(bytes: &'a mut [u8]) -> Self::Handle;
}

impl<'a, T: Pod> FieldMut<'a, true> for T {
    type Handle = &'a mut T;

    #[inline(always)]
    unsafe fn from_slot(bytes: &'a mut [u8]) -> Self::Handle {
        // SAFETY: The caller guarantees the slot's size and alignment. T is Pod.
        unsafe { &mut *bytes.as_mut_ptr().cast::<T>() }
    }
}

impl<'a, T: Pod> FieldMut<'a, false> for T {
    type Handle = LayoutCopyMut<'a, T>;

    #[inline(always)]
    unsafe fn from_slot(bytes: &'a mut [u8]) -> Self::Handle {
        // SAFETY: The caller guarantees the slot's size.
        unsafe { LayoutCopyMut::__new_unchecked(bytes) }
    }
}

/// Mutable slot for a boolean encoded as one byte.
///
/// - `field: bool`
///
/// `view.field_mut().set(true)` writes the encoded byte. Optional booleans
/// use [`LayoutBoolOptionMut`].
pub struct LayoutBoolMut<'a>(&'a mut u8);

impl<'a> LayoutBoolMut<'a> {
    #[doc(hidden)]
    pub fn new(byte: &'a mut u8) -> Self {
        Self(byte)
    }

    pub fn get(&self) -> bool {
        *self.0 != 0
    }

    pub fn set(&mut self, value: bool) {
        *self.0 = u8::from(value);
    }
}

/// Resizable backing store used by [`LayoutOptionMut`], [`LayoutBoolOptionMut`],
/// and [`FlexibleLayoutOptionMut`].
///
/// - `#[flexible] field: Option<Pubkey>`
/// - `#[flexible] field: Option<u64>`
/// - `#[flexible] field: Option<[u8; 32]>`
/// - `#[flexible] field: Option<bool>`
/// - `#[flexible] field: Option<AccountConfig>`
///
/// For `Some`, `LayoutOptionMut` requests space for the tag and the bytes of
/// a key, integer, or array. `LayoutBoolOptionMut` delegates to it with a `u8`
/// payload. `FlexibleLayoutOptionMut` resizes the slot after the child has
/// encoded successfully. All three clear the trailing field by resizing
/// storage to the end of the tag and writing zero there.
pub struct FlexibleOptionBytes<'a, G> {
    borrowed: &'a mut G,
    offset: usize,
}

impl<'a, G: LayoutWriteGuard> FlexibleOptionBytes<'a, G> {
    #[doc(hidden)]
    pub fn new(borrowed: &'a mut G, offset: usize) -> Self {
        Self { borrowed, offset }
    }

    fn resize(&mut self, payload_len: usize) -> Result<&mut [u8], ProgramError> {
        let len = self
            .offset
            .checked_add(1)
            .and_then(|start| start.checked_add(payload_len))
            .ok_or(DataLayoutError::InvalidDataLength)?;
        self.borrowed.resize(len)?;
        Ok(&mut self.borrowed[self.offset..])
    }
}

impl<G: LayoutWriteGuard> AsRef<[u8]> for FlexibleOptionBytes<'_, G> {
    fn as_ref(&self) -> &[u8] {
        &self.borrowed[self.offset..]
    }
}

/// Mutable slot for `Option<T>` where `T` is a supported integer, a fixed-size
/// integer array, or a `Pubkey`/`Address`.
///
/// - `field: Option<u64>`
/// - `field: Option<[u8; 32]>`
/// - `field: Option<Address>`
/// - `#[flexible] field: Option<Pubkey>`
///
/// For a fixed field, `B` is `&mut [u8]` and `view.field_mut().set(None)`
/// clears the tag in place. For a trailing `#[flexible]` field, `B` is
/// [`FlexibleOptionBytes`] and `view.field_mut().set(None)?` can shrink storage.
pub struct LayoutOptionMut<B, T> {
    slot: B,
    _marker: PhantomData<T>,
}

impl<B: AsRef<[u8]>, T: Pod> LayoutOptionMut<B, T> {
    #[doc(hidden)]
    pub fn new(slot: B) -> Self {
        Self {
            slot,
            _marker: PhantomData,
        }
    }

    pub fn get(&self) -> Option<T> {
        let (tag, payload) = self.slot.as_ref().split_first()?;
        (*tag == 1).then(|| bytemuck::pod_read_unaligned(payload))
    }
}

impl<T: Pod> LayoutOptionMut<&mut [u8], T> {
    pub fn set(&mut self, value: Option<T>) {
        self.slot[0] = u8::from(value.is_some());
        if let Some(value) = value {
            self.slot[1..].copy_from_slice(bytemuck::bytes_of(&value));
        }
    }
}

impl<G: LayoutWriteGuard, T: Pod> LayoutOptionMut<FlexibleOptionBytes<'_, G>, T> {
    pub fn set(&mut self, value: Option<T>) -> Result<(), ProgramError> {
        let slot = self
            .slot
            .resize(value.as_ref().map_or(0, core::mem::size_of_val))?;
        LayoutOptionMut::new(slot).set(value);
        Ok(())
    }
}

/// Mutable slot for an `Option<bool>` field, with one byte for the boolean payload.
///
/// - `field: Option<bool>`
/// - `#[flexible] field: Option<bool>`
///
/// `view.field_mut().set(Some(false))` updates a fixed slot in place.
/// The flexible form uses [`FlexibleOptionBytes`] and returns a `Result`
/// because setting the value can grow the trailing field.
pub struct LayoutBoolOptionMut<B>(LayoutOptionMut<B, u8>);

impl<B: AsRef<[u8]>> LayoutBoolOptionMut<B> {
    #[doc(hidden)]
    pub fn new(slot: B) -> Self {
        Self(LayoutOptionMut::new(slot))
    }

    pub fn get(&self) -> Option<bool> {
        self.0.get().map(|byte| byte != 0)
    }
}

impl LayoutBoolOptionMut<&mut [u8]> {
    pub fn set(&mut self, value: Option<bool>) {
        self.0.set(value.map(u8::from));
    }
}

impl<G: LayoutWriteGuard> LayoutBoolOptionMut<FlexibleOptionBytes<'_, G>> {
    pub fn set(&mut self, value: Option<bool>) -> Result<(), ProgramError> {
        self.0.set(value.map(u8::from))
    }
}

/// Mutable slot for a required fixed-size, fixed-offset child.
///
/// - `field: Header`
///
/// `view.field_mut().set(&header)?` writes the child into its existing slot.
pub struct FixedLayoutMut<'a, T> {
    slot: &'a mut [u8],
    _marker: PhantomData<T>,
}

impl<'a, T: FixedSizeLayout> FixedLayoutMut<'a, T> {
    #[doc(hidden)]
    pub fn new(slot: &'a mut [u8]) -> Self {
        Self {
            slot,
            _marker: PhantomData,
        }
    }

    pub fn set(&mut self, value: &T) -> Result<(), ProgramError> {
        write_child(self.slot, value)
    }
}

/// Mutable slot for a final `Option<T>` field where `T` is a user-defined
/// [`FixedSizeLayout`].
///
/// - `field: Option<AccountConfig>`
///
/// `view.field_mut().set(Some(&config))?` encodes the nested fields in the
/// reserved slot. Clearing it retains the slot.
pub struct FixedLayoutOptionMut<'a, T> {
    slot: &'a mut [u8],
    _marker: PhantomData<T>,
}

impl<'a, T: FixedSizeLayout> FixedLayoutOptionMut<'a, T> {
    #[doc(hidden)]
    pub fn new(slot: &'a mut [u8]) -> Self {
        Self {
            slot,
            _marker: PhantomData,
        }
    }

    pub fn set(&mut self, value: Option<&T>) -> Result<(), ProgramError> {
        write_nested_option(self.slot, value)
    }
}

/// Mutable slot for a final `#[flexible] Option<T>` containing a user-defined
/// [prefix-decodable](super::PrefixDecodable) layout with known size [bounds](LayoutBounds).
///
/// - `#[flexible] field: Option<AccountConfig>`
/// - `#[flexible] field: Option<BytePayload>`
///
/// The nested layout can have a fixed size (`AccountConfig`) or contain a
/// trailing vector (`BytePayload`). `view.field_mut().set(Some(&config))?`
/// resizes the field to fit the encoded value.
pub struct FlexibleLayoutOptionMut<'a, G, T> {
    slot: FlexibleOptionBytes<'a, G>,
    _marker: PhantomData<T>,
}

impl<'a, G: LayoutWriteGuard, T: Encodable + LayoutBounds> FlexibleLayoutOptionMut<'a, G, T> {
    #[doc(hidden)]
    pub fn new(slot: FlexibleOptionBytes<'a, G>) -> Self {
        Self {
            slot,
            _marker: PhantomData,
        }
    }

    /// Sets the nested option. On any returned error, the backing storage
    /// retains its original bytes and length.
    ///
    /// `Some` encodes into a temporary heap buffer the size of the encoded
    /// child, then resizes storage and copies in the payload. `None` clears
    /// the field without a temporary buffer.
    ///
    /// Failure to reserve the buffer returns [`DataLayoutError::OutputBufferTooSmall`].
    pub fn set(&mut self, value: Option<&T>) -> Result<(), ProgramError> {
        let Some(value) = value else {
            self.slot.resize(0)?[0] = 0;
            return Ok(());
        };
        let len = value.encoded_len()?;
        if !(T::MIN_DATA_LEN..=T::MAX_DATA_LEN).contains(&len) {
            return Err(DataLayoutError::InvalidDataLength.into());
        }
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(len)
            .map_err(|_| DataLayoutError::OutputBufferTooSmall)?;
        payload.resize(len, 0);
        write_child(&mut payload, value)?;

        let slot = self.slot.resize(len)?;
        slot[1..].copy_from_slice(&payload);
        slot[0] = 1;
        Ok(())
    }
}

fn write_nested_option<T: Encodable>(
    slot: &mut [u8],
    value: Option<&T>,
) -> Result<(), ProgramError> {
    if let Some(value) = value {
        write_child(&mut slot[1..], value)?;
    }
    slot[0] = u8::from(value.is_some());
    Ok(())
}

fn write_child<T: Encodable>(slot: &mut [u8], value: &T) -> Result<(), ProgramError> {
    if !value.encode_to(slot)?.is_empty() {
        return Err(DataLayoutError::InvalidDataLength.into());
    }
    Ok(())
}
