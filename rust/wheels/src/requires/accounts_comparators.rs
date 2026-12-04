/// Require `AccountView` owner == `&Address`.
#[macro_export]
macro_rules! require_owned_by {
    ($account:expr, $owner:expr) => {{
        if !pinocchio::address::address_eq(unsafe { $account.owner() }, $owner) {
            #[cold]
            #[inline(never)]
            fn require_owned_by_failed(
                account: &pinocchio::AccountView,
                owner: &pinocchio::Address,
            ) {
                pinocchio_log::logger::log_message(
                    concat!(
                        "require_owned_by!(",
                        stringify!($account),
                        ", ",
                        stringify!($owner),
                        ") failed."
                    )
                    .as_bytes(),
                );
                account.address().log();
                // SAFETY: This only reads the account owner for diagnostics.
                unsafe { account.owner() }.log();
                owner.log();
            }

            require_owned_by_failed(&$account, $owner);
            return Err(pinocchio::error::ProgramError::InvalidAccountOwner);
        }
    }};
}

/// Require `AccountView` is signer.
#[macro_export]
macro_rules! require_signer {
    ($account:expr) => {{
        if !$account.is_signer() {
            #[cold]
            #[inline(never)]
            fn require_signer_failed(account: &pinocchio::AccountView) {
                pinocchio_log::logger::log_message(
                    concat!("require_signer!(", stringify!($account), ") failed.").as_bytes(),
                );
                account.address().log();
                // SAFETY: This only reads the account owner for diagnostics.
                unsafe { account.owner() }.log();
            }

            require_signer_failed(&$account);
            return Err(pinocchio::error::ProgramError::MissingRequiredSignature);
        }
    }};
}

/// Require exactly `N` `AccountView`s; return `&[AccountView; N]`.
#[macro_export]
macro_rules! require_n_accounts {
    ( $accounts:expr, $n:literal) => {{
        match $accounts.len().cmp(&$n) {
            core::cmp::Ordering::Less => {
                #[cold]
                #[inline(never)]
                fn require_n_accounts_too_few(actual: usize) {
                    let mut logger = pinocchio_log::logger::Logger::<200>::default();
                    logger.append(concat!(
                        "Need ",
                        stringify!($n),
                        " accounts, but got less ("
                    ));
                    logger.append(actual);
                    logger.append(") accounts");
                    logger.log();
                }

                require_n_accounts_too_few($accounts.len());
                return Err(pinocchio::error::ProgramError::NotEnoughAccountKeys);
            }
            core::cmp::Ordering::Equal => core::convert::TryInto::<&[_; $n]>::try_into($accounts)
                .map_err(|_| crate::RequireError::InfallibleError)?,
            core::cmp::Ordering::Greater => {
                #[cold]
                #[inline(never)]
                fn require_n_accounts_too_many(actual: usize) {
                    let mut logger = pinocchio_log::logger::Logger::<200>::default();
                    logger.append(concat!(
                        "Need ",
                        stringify!($n),
                        " accounts, but got more ("
                    ));
                    logger.append(actual);
                    logger.append(") accounts");
                    logger.log();
                }

                require_n_accounts_too_many($accounts.len());
                return Err(crate::RequireError::TooManyAccountKeys.into());
            }
        }
    }};
}

/// Require at least `N` `AccountView`s; return array and extras.
#[macro_export]
macro_rules! require_n_accounts_with_optionals {
    ( $accounts:expr, $n:literal) => {{
        match $accounts.len().cmp(&$n) {
            core::cmp::Ordering::Less => {
                #[cold]
                #[inline(never)]
                fn require_n_accounts_too_few(actual: usize) {
                    let mut logger = pinocchio_log::logger::Logger::<200>::default();
                    logger.append(concat!(
                        "Need ",
                        stringify!($n),
                        " accounts, but got less ("
                    ));
                    logger.append(actual);
                    logger.append(") accounts");
                    logger.log();
                }

                require_n_accounts_too_few($accounts.len());
                return Err(pinocchio::error::ProgramError::NotEnoughAccountKeys);
            }
            _ => {
                let (exact, optionals) = $accounts.split_at($n);

                (
                    core::convert::TryInto::<&[_; $n]>::try_into(exact)
                        .map_err(|_| crate::RequireError::InfallibleError)?,
                    optionals,
                )
            }
        }
    }};
}

/// Require at least `N` `AccountView`s; return array and ignore extras.
#[macro_export]
macro_rules! require_n_accounts_with_ignored {
    ( $accounts:expr, $n:literal) => {{
        match $accounts.len().cmp(&$n) {
            core::cmp::Ordering::Less => {
                #[cold]
                #[inline(never)]
                fn require_n_accounts_too_few(actual: usize) {
                    let mut logger = pinocchio_log::logger::Logger::<200>::default();
                    logger.append(concat!(
                        "Need ",
                        stringify!($n),
                        " accounts, but got less ("
                    ));
                    logger.append(actual);
                    logger.append(") accounts");
                    logger.log();
                }

                require_n_accounts_too_few($accounts.len());
                return Err(pinocchio::error::ProgramError::NotEnoughAccountKeys);
            }
            _ => {
                let (exact, _) = $accounts.split_at($n);
                core::convert::TryInto::<&[_; $n]>::try_into(exact)
                    .map_err(|_| crate::RequireError::InfallibleError)?
            }
        }
    }};
}
