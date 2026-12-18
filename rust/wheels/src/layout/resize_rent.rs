use alloc::vec::Vec;
use pinocchio::{
    cpi::invoke_with_slice,
    error::ProgramError,
    instruction::{InstructionAccount, InstructionView},
    sysvars::{rent::Rent, Sysvar},
    AccountView, ProgramResult,
};
use pinocchio_system::instructions::Transfer;

use crate::DataLayoutError;

/// How [`MaxLenStorage`](super::MaxLenStorage) settles rent when an account's
/// allocated data length changes. The calling program must own the writable
/// state account and authorize any refund destination. A payer used for a
/// transfer must be a writable, signing System Program wallet.
///
/// A shrink refund updates the account balances directly. If the same
/// instruction then grows the account, the following System Program transfer
/// must include the refund recipient so Solana can synchronize that earlier
/// balance update before checking the transfer. The recipient is read-only in
/// this call and receives no lamports from it.
///
/// The `pinocchio_system::instructions::Transfer` helper constructs a call
/// with only its `from` and `to` accounts. The System Program transfer itself
/// accepts additional accounts and uses only the first two for the transfer.
/// Wheels constructs that instruction with `InstructionView` and
/// `invoke_with_slice` to pass the extra recipient:
///
/// ```text
/// // Shrinking directly refunds the vault.
/// state.resize(shorter_len)?;
/// state.set_lamports(state.lamports() - refund);
/// vault.set_lamports(vault.lamports() + refund);
///
/// // Later growth funds the state from payer. The extra read-only vault lets
/// // Solana sync the earlier refund before checking this System Program call.
/// let accounts = [
///     InstructionAccount::writable_signer(payer.address()), // transfer from
///     InstructionAccount::writable(state.address()),        // transfer to
///     InstructionAccount::readonly(vault.address()),       // sync earlier refund
/// ];
/// let mut transfer_data = [0; 12];
/// transfer_data[..4].copy_from_slice(&2u32.to_le_bytes()); // Transfer instruction
/// transfer_data[4..].copy_from_slice(&shortfall.to_le_bytes());
/// let instruction = InstructionView {
///     program_id: &pinocchio_system::ID,
///     accounts: &accounts,
///     data: &transfer_data,
/// };
/// invoke_with_slice(&instruction, &[payer, state, vault])?;
/// ```
///
/// The System Program uses the first two accounts as the transfer source and
/// destination. The third account is included in the CPI for synchronization.
///
/// If an instruction shrinks one account and then grows a different one,
/// include the first account in the second account's
/// [`MaxLenStorage::with_sync_lamports_accounts`](super::MaxLenStorage::with_sync_lamports_accounts)
/// list. The refund recipient is added automatically. This lets the CPI
/// synchronize both sides of the earlier direct balance update.
#[derive(Clone, Copy, Debug)]
pub enum ResizeRentPolicy<'a> {
    /// Check that the balance covers growth, returning [`DataLayoutError::MissingResizePayer`]
    /// on a shortfall. Keep released rent on shrink.
    Prefunded,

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
        /// When this is a separate account, funded growth also includes it as a
        /// read-only account in the System Program CPI. This synchronizes a
        /// refund earlier in the same instruction. The transfer still moves
        /// lamports only from `payer` to the resized account.
        refund_to: Option<&'a AccountView>,
    },
}

impl ResizeRentPolicy<'_> {
    /// Called with the layout's exclusive data borrow released.
    pub(super) fn resize(
        self,
        account: &AccountView,
        new_len: usize,
        sync_lamports_accounts: &[&AccountView],
    ) -> ProgramResult {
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
            let (payer, refund_to) = match self {
                Self::PayOnly(payer) => (payer, None),
                Self::Payer { payer, refund_to } => (payer, refund_to),
                _ => return Err(DataLayoutError::MissingResizePayer.into()),
            };
            return grow_with_payer(
                account,
                new_len,
                payer,
                shortfall,
                refund_to,
                sync_lamports_accounts,
            );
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
    refund_to: Option<&AccountView>,
    sync_lamports_accounts: &[&AccountView],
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
    let has_refund_account = refund_to.is_some_and(|vault| {
        vault.address() != payer.address() && vault.address() != account.address()
    });
    let result = if has_refund_account || !sync_lamports_accounts.is_empty() {
        // See [ResizeRentPolicy] and [MaxLenStorage::with_sync_lamports_accounts]
        // for why these extra accounts are needed.
        //
        // pinocchio_system::Transfer only builds a CPI with its `from` and
        // `to` accounts. Build the same System Program transfer manually so
        // the CPI can also synchronize lamport changes made directly earlier
        // in this instruction.
        let extra_accounts = usize::from(has_refund_account)
            .checked_add(sync_lamports_accounts.len())
            .ok_or(ProgramError::InvalidArgument)?;
        let capacity = 2usize
            .checked_add(extra_accounts)
            .ok_or(ProgramError::InvalidArgument)?;
        let mut instruction_accounts = Vec::new();
        instruction_accounts
            .try_reserve_exact(capacity)
            .map_err(|_| ProgramError::InvalidArgument)?;
        let mut account_views = Vec::new();
        account_views
            .try_reserve_exact(capacity)
            .map_err(|_| ProgramError::InvalidArgument)?;

        instruction_accounts.push(InstructionAccount::writable_signer(payer.address()));
        instruction_accounts.push(InstructionAccount::writable(account.address()));
        account_views.push(payer);
        account_views.push(account);

        if has_refund_account {
            let vault = refund_to.expect("checked above");
            instruction_accounts.push(InstructionAccount::readonly(vault.address()));
            account_views.push(vault);
        }

        for changed_account in sync_lamports_accounts {
            if account_views
                .iter()
                .any(|included| included.address() == changed_account.address())
            {
                continue;
            }
            instruction_accounts.push(InstructionAccount::readonly(changed_account.address()));
            account_views.push(changed_account);
        }

        let mut data = [0; 12];
        data[..4].copy_from_slice(&2u32.to_le_bytes());
        data[4..].copy_from_slice(&shortfall.to_le_bytes());
        let instruction = InstructionView {
            program_id: &pinocchio_system::ID,
            accounts: &instruction_accounts,
            data: &data,
        };
        account.resize(new_len)?;
        invoke_with_slice(&instruction, &account_views)
    } else {
        account.resize(new_len)?;
        Transfer {
            from: payer,
            to: account,
            lamports: shortfall,
        }
        .invoke()
    };
    if let Err(error) = result {
        // Only the newly appended bytes are discarded. The old length was valid.
        account.resize(old_len)?;
        return Err(error);
    }
    Ok(())
}
