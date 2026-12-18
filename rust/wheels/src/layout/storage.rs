use core::ops::{Deref, DerefMut};

use pinocchio::{error::ProgramError, AccountView};

use super::ResizeRentPolicy;
use crate::DataLayoutError;

/// Byte storage that can back a generated layout view.
///
/// This trait exists so generated `fixed_offset_layout` mutable views can work
/// with account-like types without depending on a single account wrapper API.
/// [`pinocchio::account::AccountView`] implements it out of the box.
pub trait LayoutStorage {
    type Ref<'a>: Deref<Target = [u8]>
    where
        Self: 'a;

    /// Returns the current length of the backing data buffer.
    fn data_len(&self) -> usize;

    /// Borrows the backing data buffer immutably.
    fn borrow_data(&self) -> Result<Self::Ref<'_>, ProgramError>;
}

/// Resizable byte storage that can back a generated mutable layout view.
///
/// Implement this trait for account/storage wrappers that can expose mutable
/// bytes and resize the underlying data buffer. Generated `decode_mut()`
/// methods use it for fixed-layout account mutation. Fixed-capacity fields
/// mutate in place; trailing variable-length fields may also resize the backing
/// data.
pub trait LayoutStorageMut: LayoutStorage {
    type RefMut<'a>: LayoutWriteGuard
    where
        Self: 'a;

    /// Acquires the guard held by `decode_mut()`. Custom storage implements
    /// [`LayoutWriteGuard`] on this guard to handle resizing during a borrow.
    fn borrow_data_mut(&self) -> Result<Self::RefMut<'_>, ProgramError>;

    /// Resizes the backing data buffer.
    fn resize(&self, new_len: usize) -> Result<(), ProgramError> {
        self.borrow_data_mut()?.resize(new_len)
    }
}

/// Opt-in unchecked access to mutable layout storage.
///
/// This is intended for hot paths that establish exclusivity through protocol
/// invariants instead of the storage's runtime borrow tracking.
pub trait LayoutStorageMutUnchecked: LayoutStorageMut {
    type UncheckedRefMut<'a>: LayoutWriteGuard
    where
        Self: 'a;

    /// Acquires mutable storage without consulting its runtime borrow state.
    ///
    /// # Safety
    ///
    /// No other reference to the same backing bytes may overlap the returned
    /// guard's lifetime, including references obtained through duplicate
    /// account entries.
    unsafe fn borrow_data_mut_unchecked(&self) -> Self::UncheckedRefMut<'_>;
}

/// Exclusive access to the bytes held by a mutable layout view.
pub trait LayoutWriteGuard: DerefMut<Target = [u8]> {
    /// Resizes to the exact length and preserves the common prefix. If the
    /// buffer moves, its address modulo eight must stay the same so a decoded
    /// layout can keep using its aligned fields. On error the original bytes
    /// and length must remain accessible through this guard.
    fn resize(&mut self, new_len: usize) -> Result<(), ProgramError>;

    /// Applies the account wrapper's rent policy at the physical resize.
    /// In-memory storage has no lamport balance. Nested capped storage uses
    /// the policy selected by the wrapper directly around the account.
    #[doc(hidden)]
    fn resize_with_rent(
        &mut self,
        new_len: usize,
        _policy: ResizeRentPolicy<'_>,
        _sync_lamports_accounts: &[&AccountView],
    ) -> Result<(), ProgramError> {
        self.resize(new_len)
    }

    /// Returns the preferred total length in bytes, taking growth steps and
    /// caps into account. A cap may produce a length below `requested_len`.
    /// Override this to apply a growth policy through nested storage wrappers.
    fn preferred_growth_len(&self, requested_len: usize) -> usize {
        requested_len
    }

    /// Grows to at least `min_len` total bytes. The storage policy may reserve
    /// up to `max_spare_elements` additional whole elements of `element_size` bytes.
    /// Growth has the same alignment and error guarantees as [`Self::resize`].
    fn grow(
        &mut self,
        min_len: usize,
        element_size: usize,
        max_spare_elements: usize,
    ) -> Result<(), ProgramError> {
        let spare_bytes = self
            .preferred_growth_len(min_len)
            .checked_sub(min_len)
            .ok_or(DataLayoutError::LengthExceedsCapacity)?;
        let spare_elements = spare_bytes
            .checked_div(element_size)
            .ok_or(DataLayoutError::InvalidDataLength)?;
        self.resize(min_len + spare_elements.min(max_spare_elements) * element_size)
    }
}

impl LayoutStorage for pinocchio::account::AccountView {
    type Ref<'a>
        = pinocchio::account::Ref<'a, [u8]>
    where
        Self: 'a;

    fn data_len(&self) -> usize {
        self.data_len()
    }

    fn borrow_data(&self) -> Result<Self::Ref<'_>, ProgramError> {
        self.try_borrow()
    }
}

impl LayoutStorageMut for pinocchio::account::AccountView {
    type RefMut<'a>
        = AccountWriteGuard<'a>
    where
        Self: 'a;

    #[inline(always)]
    fn borrow_data_mut(&self) -> Result<Self::RefMut<'_>, ProgramError> {
        Ok(AccountWriteGuard {
            account: self,
            borrowed: Some(self.try_borrow_mut()?),
        })
    }

    fn resize(&self, new_len: usize) -> Result<(), ProgramError> {
        self.resize(new_len)
    }
}

impl LayoutStorageMutUnchecked for pinocchio::account::AccountView {
    type UncheckedRefMut<'a>
        = UncheckedAccountWriteGuard<'a>
    where
        Self: 'a;

    #[inline(always)]
    unsafe fn borrow_data_mut_unchecked(&self) -> Self::UncheckedRefMut<'_> {
        UncheckedAccountWriteGuard {
            account: self,
            // SAFETY: this method forwards its documented requirements.
            borrowed: Some(unsafe { self.borrow_unchecked_mut() }),
        }
    }
}

/// Exclusive account data borrow used by a mutable layout view.
pub struct AccountWriteGuard<'a> {
    account: &'a pinocchio::account::AccountView,
    borrowed: Option<pinocchio::account::RefMut<'a, [u8]>>,
}

impl Deref for AccountWriteGuard<'_> {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        // SAFETY: `borrowed` is `None` only inside `resize`, while the old
        // account borrow is released and before its replacement is installed.
        unsafe { self.borrowed.as_deref().unwrap_unchecked() }
    }
}

impl DerefMut for AccountWriteGuard<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: `borrowed` is `None` only inside `resize`, while the old
        // account borrow is released and before its replacement is installed.
        unsafe { self.borrowed.as_deref_mut().unwrap_unchecked() }
    }
}

impl LayoutWriteGuard for AccountWriteGuard<'_> {
    fn resize(&mut self, new_len: usize) -> Result<(), ProgramError> {
        self.resize_with_rent(new_len, ResizeRentPolicy::CallerManaged, &[])
    }

    fn resize_with_rent(
        &mut self,
        new_len: usize,
        policy: ResizeRentPolicy<'_>,
        sync_lamports_accounts: &[&AccountView],
    ) -> Result<(), ProgramError> {
        if new_len == self.len() {
            return Ok(());
        }

        // Both AccountView::resize and a System Program transfer require the
        // account data to be unborrowed. Reclaim it on every returning path.
        drop(self.borrowed.take());
        let result = policy.resize(self.account, new_len, sync_lamports_accounts);
        self.borrowed = Some(
            self.account
                .try_borrow_mut()
                .expect("exclusive account access"),
        );
        result
    }
}

/// Exclusive account-data access without runtime borrow tracking.
pub struct UncheckedAccountWriteGuard<'a> {
    account: &'a pinocchio::account::AccountView,
    borrowed: Option<&'a mut [u8]>,
}

impl Deref for UncheckedAccountWriteGuard<'_> {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        // SAFETY: `borrowed` is `None` only inside `resize`.
        unsafe { self.borrowed.as_deref().unwrap_unchecked() }
    }
}

impl DerefMut for UncheckedAccountWriteGuard<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: `borrowed` is `None` only inside `resize`.
        unsafe { self.borrowed.as_deref_mut().unwrap_unchecked() }
    }
}

impl LayoutWriteGuard for UncheckedAccountWriteGuard<'_> {
    fn resize(&mut self, new_len: usize) -> Result<(), ProgramError> {
        self.resize_with_rent(new_len, ResizeRentPolicy::CallerManaged, &[])
    }

    fn resize_with_rent(
        &mut self,
        new_len: usize,
        policy: ResizeRentPolicy<'_>,
        sync_lamports_accounts: &[&AccountView],
    ) -> Result<(), ProgramError> {
        if new_len == self.len() {
            return Ok(());
        }

        self.borrowed = None;
        let result = policy.resize(self.account, new_len, sync_lamports_accounts);
        // SAFETY: the guard's constructor requires exclusive account-data
        // access for its complete lifetime, including after a resize.
        self.borrowed = Some(unsafe { self.account.borrow_unchecked_mut() });
        result
    }
}

/// Growth-capping wrapper for mutable layout storage.
///
/// A trailing Vec grows in additive steps, with spare bytes rounded down to
/// whole elements. Flexible options and shrink operations use the exact
/// requested length.
///
/// One wrapper can set both the cap and the growth step. A helper that receives
/// already-wrapped storage can add its own cap with a zero step. Nested
/// wrappers use the smallest cap and the largest step.
pub struct MaxLenStorage<'a, Storage: ?Sized> {
    storage: &'a Storage,
    max_data_len: usize,
    resize_step: usize,
    rent_policy: ResizeRentPolicy<'a>,
    sync_lamports_accounts: &'a [&'a AccountView],
}

impl<'a> MaxLenStorage<'a, AccountView> {
    /// Caps the total account allocation and configures rent for each resize.
    ///
    /// `resize_step` is the preferred growth increment in bytes. Supply the
    /// System Program in the instruction's accounts when a payer may be used.
    ///
    /// ```
    /// # use pinocchio::AccountView;
    /// use wheels::layout::{MaxLenStorage, ResizeRentPolicy};
    /// # fn example(state: &AccountView, wallet: &AccountView, vault: &AccountView) {
    /// let storage = MaxLenStorage::for_account(
    ///     state, 4096, 128,
    ///     ResizeRentPolicy::Payer { payer: wallet, refund_to: Some(vault) },
    /// );
    /// # }
    /// ```
    pub const fn for_account(
        account: &'a AccountView,
        max_data_len: usize,
        resize_step: usize,
        rent_policy: ResizeRentPolicy<'a>,
    ) -> Self {
        Self {
            storage: account,
            max_data_len,
            resize_step,
            rent_policy,
            sync_lamports_accounts: &[],
        }
    }

    /// Supplies accounts whose lamports were changed directly earlier in this
    /// instruction and must be synchronized by the next System Program funding
    /// CPI.
    ///
    /// Most instructions should leave this list empty. Use it for the uncommon
    /// case where one account is shrunk and another is then grown in the same
    /// instruction. Supply every directly changed account that is not already
    /// included as the payer, resized account, or refund recipient. The listed
    /// accounts are passed read-only to the funding CPI so Solana can
    /// synchronize their earlier balance changes; they do not take part in the
    /// transfer. The list is only used if growth needs a System Program
    /// transfer.
    ///
    /// For example, shrinking `old_state` directly refunds `vault`. When
    /// `new_state` then needs rent from `payer`, include `old_state` here. The
    /// refund vault is included automatically by `ResizeRentPolicy::Payer`.
    ///
    /// ```
    /// # use pinocchio::AccountView;
    /// # use wheels::layout::{MaxLenStorage, ResizeRentPolicy};
    /// # fn example(old_state: &AccountView, new_state: &AccountView,
    /// #             payer: &AccountView, vault: &AccountView) {
    /// // Earlier in this instruction, old_state was shrunk and its released
    /// // lamports were refunded directly to vault.
    /// let sync_lamports_accounts = [old_state];
    /// let storage = MaxLenStorage::for_account(
    ///     new_state,
    ///     4096,
    ///     128,
    ///     ResizeRentPolicy::Payer { payer, refund_to: Some(vault) },
    /// )
    /// .with_sync_lamports_accounts(&sync_lamports_accounts);
    /// # let _ = storage;
    /// # }
    /// ```
    pub const fn with_sync_lamports_accounts(mut self, accounts: &'a [&'a AccountView]) -> Self {
        self.sync_lamports_accounts = accounts;
        self
    }
}

impl<'a, Storage: ?Sized> MaxLenStorage<'a, Storage> {
    /// Caps custom storage or adds a cap to an already wrapped account.
    ///
    /// `max_data_len` caps the total buffer length in bytes. On growth,
    /// `resize_step` requests that many bytes beyond the current length.
    /// With a bare account, growth requires prefunding. To select another
    /// policy, use [`MaxLenStorage::for_account`].
    pub const fn for_storage(
        storage: &'a Storage,
        max_data_len: usize,
        resize_step: usize,
    ) -> Self {
        Self {
            storage,
            max_data_len,
            resize_step,
            rent_policy: ResizeRentPolicy::Prefunded,
            sync_lamports_accounts: &[],
        }
    }

    /// Returns the wrapped storage.
    pub const fn storage(&self) -> &'a Storage {
        self.storage
    }

    /// Returns the maximum absolute backing storage length in bytes.
    pub const fn max_len(&self) -> usize {
        self.max_data_len
    }

    /// Returns the additive growth step in bytes.
    pub const fn step(&self) -> usize {
        self.resize_step
    }
}

impl<Storage> LayoutStorage for MaxLenStorage<'_, Storage>
where
    Storage: LayoutStorage + ?Sized,
{
    type Ref<'a>
        = Storage::Ref<'a>
    where
        Self: 'a;

    fn data_len(&self) -> usize {
        self.storage.data_len()
    }

    fn borrow_data(&self) -> Result<Self::Ref<'_>, ProgramError> {
        self.storage.borrow_data()
    }
}

impl<Storage> LayoutStorageMut for MaxLenStorage<'_, Storage>
where
    Storage: LayoutStorageMut + ?Sized,
{
    type RefMut<'a>
        = MaxLenWriteGuard<'a, Storage::RefMut<'a>>
    where
        Self: 'a;

    fn borrow_data_mut(&self) -> Result<Self::RefMut<'_>, ProgramError> {
        Ok(MaxLenWriteGuard {
            borrowed: self.storage.borrow_data_mut()?,
            max_data_len: self.max_data_len,
            resize_step: self.resize_step,
            rent_policy: self.rent_policy,
            sync_lamports_accounts: self.sync_lamports_accounts,
        })
    }

    fn resize(&self, new_len: usize) -> Result<(), ProgramError> {
        let mut bytes = self.borrow_data_mut()?;
        if new_len <= bytes.len() {
            return bytes.resize(new_len);
        }

        let target = bytes.preferred_growth_len(new_len);
        if target < new_len {
            return Err(DataLayoutError::LengthExceedsCapacity.into());
        }
        bytes.resize(target)
    }
}

impl<Storage> LayoutStorageMutUnchecked for MaxLenStorage<'_, Storage>
where
    Storage: LayoutStorageMutUnchecked + ?Sized,
{
    type UncheckedRefMut<'a>
        = MaxLenWriteGuard<'a, Storage::UncheckedRefMut<'a>>
    where
        Self: 'a;

    #[inline(always)]
    unsafe fn borrow_data_mut_unchecked(&self) -> Self::UncheckedRefMut<'_> {
        MaxLenWriteGuard {
            // SAFETY: this method forwards its documented requirements.
            borrowed: unsafe { self.storage.borrow_data_mut_unchecked() },
            max_data_len: self.max_data_len,
            resize_step: self.resize_step,
            rent_policy: self.rent_policy,
            sync_lamports_accounts: self.sync_lamports_accounts,
        }
    }
}

/// Exclusive byte access with the growth policy of [`MaxLenStorage`].
pub struct MaxLenWriteGuard<'a, G> {
    borrowed: G,
    max_data_len: usize,
    resize_step: usize,
    rent_policy: ResizeRentPolicy<'a>,
    sync_lamports_accounts: &'a [&'a AccountView],
}

impl<G: LayoutWriteGuard> Deref for MaxLenWriteGuard<'_, G> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.borrowed
    }
}

impl<G: LayoutWriteGuard> DerefMut for MaxLenWriteGuard<'_, G> {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.borrowed
    }
}

impl<G: LayoutWriteGuard> LayoutWriteGuard for MaxLenWriteGuard<'_, G> {
    fn resize(&mut self, new_len: usize) -> Result<(), ProgramError> {
        if new_len > self.len() && new_len > self.max_data_len {
            return Err(DataLayoutError::LengthExceedsCapacity.into());
        }
        self.borrowed
            .resize_with_rent(new_len, self.rent_policy, self.sync_lamports_accounts)
    }

    fn preferred_growth_len(&self, requested_len: usize) -> usize {
        let stepped = self.len().saturating_add(self.resize_step);
        // INVARIANT: `resize_step` is only a preferred additive growth amount.
        // The returned length must never exceed `max_data_len`; callers rely on
        // the final growth being clamped to their exact maximum.
        self.borrowed
            .preferred_growth_len(requested_len.max(stepped))
            .min(self.max_data_len)
    }
}
