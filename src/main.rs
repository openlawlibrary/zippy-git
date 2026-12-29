//! git zippy - store zip-based documents (.docx, .odt, .epub) unpacked in git
//! and rebuild them byte-identical. One binary: the command,
//! the git hooks and the clean/smudge filter (`clean %f`, `smudge %f`, `filter-process`).

// Every clippy rule is on, and so is the need for documentation. A rule that
// does not suit this program is listed here with the reason; one that is wrong
// for a single place gets an `#[expect(..., reason = "...")]` there.
#![warn(missing_docs, clippy::all, clippy::pedantic, clippy::cargo)]
#![allow(clippy::blanket_clippy_restriction_lints, reason = "All of them on purpose; the exceptions follow")]
#![warn(clippy::restriction)]
#![allow(clippy::arbitrary_source_item_ordering, reason = "Items stand in the order in which they are best read")]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Would flag nearly every sum; sizes from files are checked where read"
)]
#![allow(clippy::cognitive_complexity, reason = "Under development in clippy; too_many_lines limits functions")]
#![allow(clippy::default_numeric_fallback, reason = "`0` reads better than `0_i32`")]
#![allow(clippy::doc_paragraphs_missing_punctuation, reason = "Short comments need no full stop")]
#![allow(clippy::exhaustive_enums, clippy::exhaustive_structs, reason = "No other crate uses these types")]
#![allow(clippy::implicit_return, reason = "The usual way in Rust")]
#![allow(clippy::inline_trait_bounds, reason = "Shorter for a single bound")]
#![allow(clippy::integer_division, reason = "Rounding down is meant wherever it is used")]
#![allow(clippy::integer_division_remainder_used, reason = "For secrets in cryptography; there are none here")]
#![allow(
    clippy::little_endian_bytes,
    clippy::big_endian_bytes,
    reason = "File formats fix the order; host order stays off"
)]
#![allow(clippy::match_same_arms, reason = "Arms may stand apart to explain each case")]
#![allow(clippy::missing_inline_in_public_items, reason = "The release build optimizes across the whole program")]
#![allow(clippy::module_name_repetitions, reason = "Names are clear without their module too")]
#![allow(clippy::multiple_crate_versions, reason = "Decided by the crates we depend on")]
#![allow(clippy::pattern_type_mismatch, reason = "Its opposite, ref_patterns, is on")]
#![allow(clippy::pub_use, reason = "The file of a module folder may name what the rest of the program uses")]
#![allow(clippy::question_mark_used, reason = "The usual way to hand on an error")]
#![allow(clippy::self_named_module_files, reason = "Its opposite, mod_module_files, is on")]
#![allow(clippy::semicolon_outside_block, reason = "Its opposite, semicolon_inside_block, is on")]
#![allow(clippy::separated_literal_suffix, reason = "Its opposite, unseparated_literal_suffix, is on")]
#![allow(clippy::single_call_fn, reason = "Long functions are split into named steps")]
#![allow(clippy::std_instead_of_alloc, clippy::std_instead_of_core, reason = "The program needs std anyway")]

// Everything the program prints goes through text::emit, which makes control
// characters visible: names and text from a repository (file names, pointer
// lines, attribute lines) must not be able to drive the user's terminal.

/// `std::println`, with control characters made visible.
macro_rules! println {
    () => { $crate::text::emit(false, String::new(), true) };
    ($($t:tt)*) => { $crate::text::emit(false, format!($($t)*), true) };
}
/// `std::print`, with control characters made visible.
macro_rules! print {
    ($($t:tt)*) => { $crate::text::emit(false, format!($($t)*), false) };
}
/// `std::eprintln`, with control characters made visible.
macro_rules! eprintln {
    () => { $crate::text::emit(true, String::new(), true) };
    ($($t:tt)*) => { $crate::text::emit(true, format!($($t)*), true) };
}
/// `std::eprint`, with control characters made visible.
macro_rules! eprint {
    ($($t:tt)*) => { $crate::text::emit(true, format!($($t)*), false) };
}

/// Sets a limit to the memory of one document's rebuild (see `memory::Capped`).
#[global_allocator]
static ALLOCATOR: memory::Capped = memory::Capped;

mod cli;
mod compression;
mod document;
mod git;
mod integration;
mod json;
mod limits;
mod log;
mod memory;
mod num;
mod storage;
mod text;
mod threads;
mod util;

use std::{env, panic, process};

use git2::opts;

/// A pointer is a few KB; never read a large blob to find out.
pub const MAX_POINTER_BYTES: usize = 1 << 20;

/// libgit2 re-hashes every object it reads (SHA-1 with collision detection)
/// and checks that every object a new tree names exists. git does neither on
/// a plain read; smudge checks each rebuilt document against its sha256 and
/// clean writes trees only from blobs it just wrote. `ZIPPY_STRICT=1` keeps
/// both checks.
fn skip_repeated_checks() {
    if env::var("ZIPPY_STRICT").map_or(true, |value| value.trim() != "1") {
        opts::strict_hash_verification(false);
        opts::strict_object_creation(false);
    }
}

/// One line instead of a Rust backtrace notice; the filter turns a panic in
/// one document into that document's failure (`util::guard`).
fn report_panics_in_one_line() {
    panic::set_hook(Box::new(|info| {
        let at =
            info.location().map(|location| format!(" ({}:{})", location.file(), location.line())).unwrap_or_default();
        let what = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("no message");
        eprintln!("[zippy] internal error{at}: {what}. Please report it.");
    }));
}

fn main() {
    skip_repeated_checks();
    report_panics_in_one_line();
    process::exit(cli::run());
}
