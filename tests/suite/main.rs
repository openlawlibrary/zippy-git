//! The test suite: it runs `git` and `git zippy` the way people do and checks
//! what comes out. See tests/README.md.

#![warn(clippy::pedantic)]
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, reason = "Sizes in tests are small")]
#![allow(clippy::cast_lossless, reason = "Some C types have another size on Windows, where `into` does nothing")]
#![allow(clippy::needless_pass_by_value, reason = "A test describes its documents in the call")]
#![allow(clippy::maybe_infinite_iter, reason = "A search for a free name ends")]
#![allow(clippy::format_collect, clippy::needless_for_each, reason = "Shorter, and speed does not matter here")]
#![allow(clippy::manual_assert_eq, reason = "assert_eq! would print whole documents")]

/// One test per line for a function with arguments:
///
///     cases! { round_trip: docx => ("docx"), odt => ("odt") }
///
/// makes the tests `round_trip::docx` and `round_trip::odt`. A case may have
/// attributes of its own; `cases! { #[ignore] f: ... }` gives one to all.
macro_rules! cases {
    ($(#$all:tt)? $f:ident: $($(#[$own:meta])* $name:ident => ($($arg:expr),* $(,)?)),+ $(,)?) => {
        mod $f {
            #[allow(unused_imports, reason = "Not every case names something from outside")]
            use super::*;
            cases!(@each [$(#$all)?] $f $([$(#[$own])*] $name ($($arg),*);)+);
        }
    };
    (@each $all:tt $f:ident $($own:tt $name:ident $args:tt;)+) => {
        $(cases!(@one $all $own $f $name $args);)+
    };
    (@one [$($all:tt)*] [$($own:tt)*] $f:ident $name:ident ($($arg:expr),*)) => {
        #[test]
        $($all)*
        $($own)*
        fn $name() {
            super::$f($($arg),*)
        }
    };
}

mod framework;

mod branches;
mod clean;
mod collaboration;
mod data_safety;
mod errors_clean;
mod errors_cli;
mod errors_push;
mod errors_smudge;
mod failures;
mod filter_modes;
mod git_features;
mod golden;
mod history;
mod install;
mod known_gaps;
mod layers;
mod lfs_login;
mod limits;
mod local_ref;
mod messages;
mod parallel_checkout;
mod partial_clone;
mod perf;
mod plain_documents;
mod random_operations;
mod remotes;
mod robustness;
mod roundtrip;
mod settings;
mod verify;
mod windows_names;
