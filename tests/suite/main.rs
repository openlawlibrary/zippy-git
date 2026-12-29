//! The test suite: it runs `git` and `git zippy` the way people do and checks
//! what comes out. See tests/README.md.

/// One test per line for a function with arguments:
///
///     cases! { round_trip: docx => ("docx"), odt => ("odt") }
///
/// makes the tests `round_trip::docx` and `round_trip::odt`. A case may have
/// attributes of its own; `cases! { #[ignore] f: ... }` gives one to all.
macro_rules! cases {
    ($(#$all:tt)? $f:ident: $($(#[$own:meta])* $name:ident => ($($arg:expr),* $(,)?)),+ $(,)?) => {
        mod $f {
            #[allow(unused_imports)]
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
mod lfs_login;
mod limits;
mod local_ref;
mod messages;
mod parallel_checkout;
mod partial_clone;
mod plain_documents;
mod random_operations;
mod remotes;
mod robustness;
mod roundtrip;
mod settings;
mod verify;
mod windows_names;
