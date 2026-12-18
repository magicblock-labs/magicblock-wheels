use pinocchio::{
    error::ProgramError,
    sysvars::{rent::Rent, Sysvar},
    AccountView, ProgramResult,
};
use pinocchio_system::instructions::Transfer;

use crate::DataLayoutError;

/// How [`MaxLenStorage`](super::MaxLenStorage) settles rent when an account's
/// allocated data length changes. The calling program must own the writable
/// state account and authorize any refund destination. A payer used for a
/// transfer must be a writable, signing System Program wallet.
#[derive(Clone, Copy, Debug)]
pub enum ResizeRentPolicy<'a> {
    /// Check that the balance covers growth, returning [`DataLayoutError::MissingResizePayer`]
    /// on a shortfall. Keep released rent on shrink.
    RequirePrefunded,

    /// Leave rent checks, funding and refunds to the calling instruction.
    CallerManaged,

    /// Transfer any growth shortfall from this wallet. Keep released rent.
    PayOnly(&'a AccountView),

    /// Require prefunding for growth. Send released rent to this recipient.
    RefundOnly(&'a AccountView),

    /// Fund growth and refund shrinkage.
    Payer {
        /// Wallet that covers the shortfall for the final allocation.
        payer: &'a AccountView,
        /// Defaults to the payer. Use [`Self::PayOnly`] to disable refunds.
        refund_to: Option<&'a AccountView>,
    },
}

impl ResizeRentPolicy<'_> {
    /// Called with the layout's exclusive data borrow released.
    pub(super) fn resize(self, account: &AccountView, new_len: usize) -> ProgramResult {
        let old_len = account.data_len();
        if matches!(self, Self::CallerManaged) {
            return account.resize(new_len);
        }
        if !account.is_writable() {
            return Err(ProgramError::InvalidArgument);
        }
        if new_len > old_len {
            let minimum = Rent::get()?.try_minimum_balance(new_len)?;
            let shortfall = minimum.saturating_sub(account.lamports());
            if shortfall == 0 {
                return account.resize(new_len);
            }
            let payer = match self {
                Self::PayOnly(payer) | Self::Payer { payer, .. } => payer,
                _ => return Err(DataLayoutError::MissingResizePayer.into()),
            };
            return grow_with_payer(account, new_len, payer, shortfall);
        }

        let recipient = match self {
            Self::RefundOnly(recipient) => recipient,
            Self::Payer { payer, refund_to } => refund_to.unwrap_or(payer),
            _ => return account.resize(new_len),
        };
        let rent = Rent::get()?;
        let new_minimum = rent.try_minimum_balance(new_len)?;
        let released = rent.try_minimum_balance(old_len)? - new_minimum;
        let balance = account.lamports();
        let refund = released.min(balance.saturating_sub(new_minimum));
        if refund == 0 {
            return account.resize(new_len);
        }
        if !recipient.is_writable() || recipient.address() == account.address() {
            return Err(ProgramError::InvalidArgument);
        }
        let recipient_balance = recipient
            .lamports()
            .checked_add(refund)
            .ok_or(ProgramError::ArithmeticOverflow)?;

        // Truncation discards bytes. All fallible refund checks must precede it.
        account.resize(new_len)?;
        account.set_lamports(balance - refund);
        recipient.set_lamports(recipient_balance);
        Ok(())
    }
}

fn grow_with_payer(
    account: &AccountView,
    new_len: usize,
    payer: &AccountView,
    shortfall: u64,
) -> ProgramResult {
    if !payer.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !payer.is_writable() || payer.address() == account.address() {
        return Err(ProgramError::InvalidArgument);
    }
    if !payer.owned_by(&pinocchio_system::ID) {
        return Err(ProgramError::InvalidAccountOwner);
    }
    if !payer.is_data_empty() {
        return Err(ProgramError::InvalidAccountData);
    }
    if payer.lamports() < shortfall {
        return Err(ProgramError::InsufficientFunds);
    }

    let old_len = account.data_len();
    account.resize(new_len)?;
    let transfer = Transfer {
        from: payer,
        to: account,
        lamports: shortfall,
    };
    if let Err(error) = transfer.invoke() {
        // Only the newly appended bytes are discarded. The old length was valid.
        account.resize(old_len)?;
        return Err(error);
    }
    Ok(())
}
