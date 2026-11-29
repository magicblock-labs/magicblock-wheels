#[doc(hidden)]
#[macro_export]
macro_rules! __require_binary {
    (
        $condition:expr,
        $a:expr,
        $b:expr,
        $error:expr,
        $macro_name:literal,
        $operator:literal
    ) => {{
        if !$condition {
            #[cold]
            #[inline(never)]
            fn require_failed<A, B>(a: A, b: B)
            where
                A: pinocchio_log::logger::Log,
                B: pinocchio_log::logger::Log,
            {
                let mut logger = pinocchio_log::logger::Logger::<200>::default();
                logger.append(concat!(
                    $macro_name,
                    "!(",
                    stringify!($a),
                    ", ",
                    stringify!($b),
                    ") failed: "
                ));
                logger.append(a);
                logger.append(concat!(" ", $operator, " "));
                logger.append(b);
                logger.log();
            }

            require_failed($a, $b);
            return Err($error.into());
        }
    }};
}

/// Require `bool` condition == true.
#[macro_export]
macro_rules! require {
    ($cond:expr, $error:expr) => {{
        if !$cond {
            #[cold]
            #[inline(never)]
            fn require_failed() {
                pinocchio_log::logger::log_message(
                    concat!("require!(", stringify!($cond), ") failed.").as_bytes(),
                );
            }

            require_failed();
            return Err($error.into());
        }
    }};
}

/// Require left < right.
#[macro_export]
macro_rules! require_lt {
    ( $a:expr, $b:expr, $error:expr) => {{
        $crate::__require_binary!(($a < $b), $a, $b, $error, "require_lt", "<");
    }};
}

/// Require left <= right.
#[macro_export]
macro_rules! require_le {
    ( $a:expr, $b:expr, $error:expr) => {{
        $crate::__require_binary!(($a <= $b), $a, $b, $error, "require_le", "<=");
    }};
}

/// Require left == right.
#[macro_export]
macro_rules! require_eq {
    ( $a:expr, $b:expr, $error:expr) => {{
        $crate::__require_binary!(($a == $b), $a, $b, $error, "require_eq", "==");
    }};
}

/// Require left != right.
#[macro_export]
macro_rules! require_ne {
    ( $a:expr, $b:expr, $error:expr) => {{
        $crate::__require_binary!(($a != $b), $a, $b, $error, "require_ne", "==");
    }};
}

/// Require left >= right.
#[macro_export]
macro_rules! require_ge {
    ( $a:expr, $b:expr, $error:expr) => {{
        $crate::__require_binary!(($a >= $b), $a, $b, $error, "require_ge", ">=");
    }};
}

/// Require left > right.
#[macro_export]
macro_rules! require_gt {
    ( $a:expr, $b:expr, $error:expr) => {{
        $crate::__require_binary!(($a > $b), $a, $b, $error, "require_gt", ">");
    }};
}

/// Require `Option<T>` is `Some`; return `T`.
#[macro_export]
macro_rules! require_some {
    ($option:expr, $error:expr) => {{
        match $option {
            Some(val) => val,
            None => {
                #[cold]
                #[inline(never)]
                fn require_failed<E>(error: E) -> pinocchio::error::ProgramError
                where
                    E: Into<pinocchio::error::ProgramError>,
                {
                    error.into()
                }

                return Err(require_failed($error));
            }
        }
    }};
}

/// Require `Result<T, E>` is `Ok`; return `T`.
#[macro_export]
macro_rules! require_ok {
    ($result:expr, $error:expr) => {{
        match $result {
            Ok(val) => val,
            Err(err) => {
                #[cold]
                #[inline(never)]
                fn require_failed<E>(error: E) -> pinocchio::error::ProgramError
                where
                    E: Into<pinocchio::error::ProgramError>,
                {
                    error.into()
                }

                return Err(require_failed(err));
            }
        }
    }};
}
