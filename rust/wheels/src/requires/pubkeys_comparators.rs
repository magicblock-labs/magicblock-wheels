/// Require left `&Address` == right `&Address`.
///
/// Use the standard form by default so failures log both key values. The
/// `@no_key_logs` form removes those diagnostics and should be reserved for
/// measured, extremely compute-sensitive paths, such as instructions targeting
/// less than 500 CU, where the logging cost materially affects the budget.
#[macro_export]
macro_rules! require_eq_keys {
    (@no_key_logs; $key1:expr, $key2:expr, $error:expr) => {{
        if !pinocchio::address::address_eq($key1, $key2) {
            #[cold]
            #[inline(never)]
            fn require_eq_keys_failed() {
                pinocchio_log::logger::log_message(
                    concat!(
                        "require_eq_keys!(",
                        stringify!($key1),
                        ", ",
                        stringify!($key2),
                        ") failed."
                    )
                    .as_bytes(),
                );
            }

            require_eq_keys_failed();
            return Err($error.into());
        }
    }};
    ( $key1:expr, $key2:expr, $error:expr) => {{
        if !pinocchio::address::address_eq($key1, $key2) {
            #[cold]
            #[inline(never)]
            fn require_eq_keys_failed(key1: &pinocchio::Address, key2: &pinocchio::Address) {
                pinocchio_log::logger::log_message(
                    concat!(
                        "require_eq_keys!(",
                        stringify!($key1),
                        ", ",
                        stringify!($key2),
                        ") failed: "
                    )
                    .as_bytes(),
                );
                key1.log();
                key2.log();
            }

            require_eq_keys_failed($key1, $key2);
            return Err($error.into());
        }
    }};
}

/// Require left `&Address` != right `&Address`.
#[macro_export]
macro_rules! require_ne_keys {
    ( $key1:expr, $key2:expr, $error:expr) => {{
        if pinocchio::address::address_eq($key1, $key2) {
            #[cold]
            #[inline(never)]
            fn require_ne_keys_failed(key1: &pinocchio::Address, key2: &pinocchio::Address) {
                pinocchio_log::logger::log_message(
                    concat!(
                        "require_ne_keys!(",
                        stringify!($key1),
                        ", ",
                        stringify!($key2),
                        ") failed: "
                    )
                    .as_bytes(),
                );
                key1.log();
                key2.log();
            }

            require_ne_keys_failed($key1, $key2);
            return Err($error.into());
        }
    }};
}
