//! Test program exercised by `test_resize_rent.py` in LiteSVM.
extern crate alloc;

use pinocchio::{error::ProgramError, AccountView, Address, ProgramResult};
use wheels::{
    fixed_offset_layout,
    layout::{
        Decodable, LayoutStorageMut, LayoutStorageMutUnchecked, LayoutWriteGuard, MaxLenStorage,
        ResizeRentPolicy,
    },
};

#[cfg(target_os = "solana")]
pinocchio::entrypoint!(process_instruction, 5);

#[fixed_offset_layout(buffer_offset = any)]
struct OptionalKey {
    version: u8,
    #[flexible]
    key: Option<Address>,
}

#[fixed_offset_layout(buffer_offset = any)]
struct Payload {
    version: u8,
    #[extendable = 1]
    items: Vec<u8>,
}

pub fn process_instruction(
    program_id: &Address,
    accounts: &[AccountView],
    data: &[u8],
) -> ProgramResult {
    let [state, sync_state, payer, recipient, _system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    // The test state signer authorizes the mutation and refund destination.
    if !state.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !state.owned_by(program_id) {
        return Err(ProgramError::InvalidAccountOwner);
    }
    let Some((&policy, operation)) = data.split_first() else {
        return Err(ProgramError::InvalidInstructionData);
    };
    let policy = match policy {
        0 => ResizeRentPolicy::Prefunded,
        1 => ResizeRentPolicy::CallerManaged,
        2 => ResizeRentPolicy::PayOnly(payer),
        3 => ResizeRentPolicy::RefundOnly(recipient),
        4 => ResizeRentPolicy::Payer {
            payer,
            refund_to: None,
        },
        5 => ResizeRentPolicy::Payer {
            payer,
            refund_to: Some(recipient),
        },
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    let storage = MaxLenStorage::for_account(state, 16_384, 8, policy);
    match operation {
        b"set" => OptionalKey::decode_mut(&storage)?
            .key_mut()
            .set(Some(Address::new_from_array([4; 32]))),
        b"clear" => {
            OptionalKey::decode_mut(&storage)?.key_mut().set(None)?;
            assert!(OptionalKey::decode(&state.try_borrow()?)?.key().is_none());
            Ok(())
        }
        b"clear-and-set" => {
            let mut view = OptionalKey::decode_mut(&storage)?;
            view.key_mut().set(None)?;
            view.key_mut().set(Some(Address::new_from_array([4; 32])))
        }
        b"clear-and-grow-other" => {
            OptionalKey::decode_mut(&storage)?.key_mut().set(None)?;
            let sync_lamports_accounts = [state];
            let other_storage = MaxLenStorage::for_account(sync_state, 16_384, 8, policy)
                .with_sync_lamports_accounts(&sync_lamports_accounts);
            OptionalKey::decode_mut(&other_storage)?
                .key_mut()
                .set(Some(Address::new_from_array([4; 32])))?;
            Ok(())
        }
        b"push" => {
            let capped = MaxLenStorage::for_storage(&storage, 8, 0);
            let mut view = Payload::decode_mut(&capped)?;
            view.items_mut().push(42)
        }
        b"unchecked" => {
            if state.address() == payer.address() || state.address() == recipient.address() {
                return Err(ProgramError::InvalidArgument);
            }
            // SAFETY: the state is distinct from the other accounts and no data is borrowed.
            unsafe { storage.borrow_data_mut_unchecked() }.resize(34)
        }
        b"too-large" => storage.resize(16_384),
        b"caught-transfer-error" => {
            // Make the CPI borrow check fail after the provisional growth. Catch
            // the error so transaction rollback cannot mask changes to the state.
            let _busy = payer.try_borrow()?;
            let mut guard = storage.borrow_data_mut()?;
            assert_eq!(guard.resize(34), Err(ProgramError::AccountBorrowFailed));
            assert_eq!(&*guard, &[7, 0]);
            assert_eq!(state.check_borrow(), Err(ProgramError::AccountBorrowFailed));
            Ok(())
        }
        _ => Err(ProgramError::InvalidInstructionData),
    }
}
