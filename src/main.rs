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
#![allow(clippy::multiple_crate_versions, reason = "Decided by the crates we depend on")]
#![allow(clippy::pattern_type_mismatch, reason = "Its opposite, ref_patterns, is on")]
#![allow(clippy::pub_use, reason = "The file of a module folder may name what the rest of the program uses")]
#![allow(clippy::question_mark_used, reason = "The usual way to hand on an error")]
#![allow(clippy::self_named_module_files, reason = "Its opposite, mod_module_files, is on")]
#![allow(clippy::semicolon_outside_block, reason = "Its opposite, semicolon_inside_block, is on")]
#![allow(clippy::separated_literal_suffix, reason = "Its opposite, unseparated_literal_suffix, is on")]
#![allow(clippy::single_call_fn, reason = "Long functions are split into named steps")]
#![allow(clippy::std_instead_of_alloc, clippy::std_instead_of_core, reason = "The program needs std anyway")]

// Everything the program prints goes through util::emit, which makes control
// characters visible: names and text from a repository (file names, pointer
// lines, attribute lines) must not be able to drive the user's terminal.

/// `std::println`, with control characters made visible.
macro_rules! println {
    () => { $crate::util::emit(false, String::new(), true) };
    ($($t:tt)*) => { $crate::util::emit(false, format!($($t)*), true) };
}
/// `std::print`, with control characters made visible.
macro_rules! print {
    ($($t:tt)*) => { $crate::util::emit(false, format!($($t)*), false) };
}
/// `std::eprintln`, with control characters made visible.
macro_rules! eprintln {
    () => { $crate::util::emit(true, String::new(), true) };
    ($($t:tt)*) => { $crate::util::emit(true, format!($($t)*), true) };
}
/// `std::eprint`, with control characters made visible.
macro_rules! eprint {
    ($($t:tt)*) => { $crate::util::emit(true, format!($($t)*), false) };
}

/// Sets a limit to the memory of one document's rebuild (see `util::Capped`).
#[global_allocator]
static ALLOCATOR: util::Capped = util::Capped;

mod breaks;
mod cache;
mod clean;
mod container;
mod deduce;
mod difflib;
mod filter_process;
mod json;
mod lfs;
mod log;
mod num;
mod othermethods;
mod patch;
mod pointer;
mod preflate;
mod profiles;
mod reuse;
mod setup;
mod smudge;
mod track;
mod util;
mod ziplayout;
mod zlib;

use git2::opts;
use std::collections::BTreeMap;
use std::env;
use std::io::{self, Read as _, Write as _};
use std::panic;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic;

/// A pointer is a few KB; never read a large blob to find out.
pub const MAX_POINTER_BYTES: usize = 1 << 20;
/// This program's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What `git zippy help` prints.
const USAGE: &str = "git zippy - store zip-based documents (.docx, .odt, .epub) unpacked in git.

    git zippy install [--local] [--force]
    git zippy uninstall [--local]
    git zippy track [PATTERN...] [--lfs | --lfs=EXT,EXT | --no-lfs]
    git zippy untrack PATTERN...
    git zippy checkout [PATH...]
    git zippy convert [PATH...]           store documents committed without zippy unpacked
    git zippy env
    git zippy profiles                    what a pointer's PROFILE means
    git zippy version | --version
    git zippy help | --help
    git zippy verify [REV]
    git zippy sync [REMOTE]
    git zippy prune
    git zippy hook post-commit | pre-push REMOTE URL   (called by the hooks)

Filter commands (configured by install): clean PATH, smudge PATH, filter-process.
";

/// Run git, in `cwd` if given: its exit code and what it printed.
fn git(args: &[&str], cwd: Option<&Path>) -> (i32, String) {
    let mut command = Command::new("git");
    command.args(args);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    match command.output() {
        Ok(output) => (output.status.code().unwrap_or(1), String::from_utf8_lossy(&output.stdout).into_owned()),
        Err(_) => (1, String::new()),
    }
}

/// The top of the working tree the user is in.
fn repo_dir() -> Option<PathBuf> {
    let (rc, out) = git(&["rev-parse", "--show-toplevel"], None);
    let text = out.trim();
    (rc == 0 && !text.is_empty()).then(|| PathBuf::from(text))
}

/// Whether a program of this name is on PATH.
#[cfg(unix)]
fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let ok = |path: &Path| path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    env::var_os("PATH").is_some_and(|ps| env::split_paths(&ps).any(|dir| ok(&dir.join(name))))
}

/// Whether a program of this name is on PATH, with one of PATHEXT's extensions.
#[cfg(windows)]
fn on_path(name: &str) -> bool {
    let pathext = env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    let ok = |dir: &Path| pathext.split(';').any(|ext| !ext.is_empty() && dir.join(format!("{name}{ext}")).is_file());
    env::var_os("PATH").is_some_and(|ps| env::split_paths(&ps).any(|dir| ok(&dir)))
}

/// What git's config runs for the filter command `sub`.
fn filter_value(sub: &str) -> String {
    let exe = setup::exe();
    format!("\"{}\" {sub}", exe.display())
}

/// `git zippy install`: configure the filter, and set up the repository the user is in.
fn install(args: &[String]) -> i32 {
    let local = args.iter().any(|arg| arg == "--local");
    let force = args.iter().any(|arg| arg == "--force");
    if let Some(bad) = args.iter().find(|arg| !matches!(arg.as_str(), "--local" | "--force")) {
        eprintln!(
            "git zippy install: unknown argument {}\nusage: git zippy install [--local] [--force]",
            util::quote(bad)
        );
        return 2;
    }
    let repo = repo_dir();
    if local && repo.is_none() {
        eprintln!("git zippy install --local: not inside a git repository");
        return 1;
    }
    let scope = if local { "--local" } else { "--global" };
    for (key, value) in [
        ("filter.zippy.clean", filter_value("clean %f")),
        ("filter.zippy.smudge", filter_value("smudge %f")),
        ("filter.zippy.process", filter_value("filter-process")),
        ("filter.zippy.required", "true".to_owned()),
    ] {
        if git(&["config", scope, key, &value], None).0 != 0 {
            eprintln!("git zippy install: git config {scope} {key} failed; nothing more was changed");
            return 1;
        }
    }
    git(&["config", scope, "--unset", "zippy.python"], None);
    println!(
        "git zippy {VERSION}: filter configured ({}), binary {}",
        if local { "this repository" } else { "~/.gitconfig" },
        setup::exe().display()
    );
    if let Some(repo_dir) = &repo {
        let uses = !track::zippy_lines(repo_dir).is_empty();
        if local || uses {
            for (key, value) in setup::setup_repo(repo_dir, force) {
                println!("  {key}: {value}");
            }
        }
        if uses
            && let Ok(found) = track::pointer_files(repo_dir, &[], None)
            && !found.is_empty()
        {
            for line in track::report(&found) {
                println!("  {line}");
            }
        }
    }
    if !on_path("git-lfs") {
        println!("  note: git-lfs not found; zippy-lfs images cannot be uploaded or downloaded");
    }
    0
}

/// `git zippy uninstall`: undo what `install` did.
fn uninstall(args: &[String]) -> i32 {
    if let Some(bad) = args.iter().find(|arg| arg.as_str() != "--local") {
        eprintln!("git zippy uninstall: unknown argument {}\nusage: git zippy uninstall [--local]", util::quote(bad));
        return 2;
    }
    let local = args.iter().any(|arg| arg == "--local");
    let scope = if local { "--local" } else { "--global" };
    git(&["config", scope, "--remove-section", "filter.zippy"], None);
    git(&["config", scope, "--unset", "zippy.python"], None);
    println!("filter configuration removed ({})", if local { "this repository" } else { "~/.gitconfig" });
    if let Some(repo) = repo_dir() {
        for (key, value) in setup::remove_repo(&repo) {
            println!("  {key}: {value}");
        }
    }
    println!("documents, pointers and refs/zippy/parts are kept");
    if !local {
        println!(
            "note: other repositories set up for git zippy keep their hooks (they cannot be found from here), \
             and those hooks still publish document parts at each push. To remove them, in each such repository:\n  \
             1. cd <the repository>\n  \
             2. git zippy uninstall --local\n  \
             or, once git-zippy itself is gone, delete .git/hooks/pre-push and .git/hooks/post-commit there \
             if their second line starts with '# git-zippy hook' (a push fails while they call a program that is not installed)"
        );
    }
    0
}

/// Documents committed as themselves (no zippy on that machine) are left
/// alone by clean while unchanged; this stages them as pointers.
fn convert_cmd(args: &[String]) -> i32 {
    if args.iter().any(|arg| arg.starts_with('-') && arg != "--") {
        eprint!("{USAGE}");
        return 2;
    }
    let Some(repo) = repo_dir() else {
        eprintln!("git zippy convert: not inside a repository with a working tree");
        return 1;
    };
    let paths: Vec<&str> = args.iter().map(String::as_str).filter(|arg| *arg != "--").collect();
    // Only files with filter=zippy: --renormalize on anything else would
    // also re-apply line-ending rules to files this command has no business with.
    let cwd = env::current_dir().unwrap_or_else(|_| repo.clone());
    let mut ls = vec!["ls-files", "-z", "--full-name", "--"];
    if paths.is_empty() {
        ls.push(":/");
    } else {
        ls.extend(paths);
    }
    let tracked = match track::git_bytes(&cwd, &ls, None).and_then(|listed| track::with_zippy_filter(&repo, &listed)) {
        Ok(tracked) => tracked,
        Err(err) => {
            eprintln!("git zippy convert: {err}");
            return 1;
        }
    };
    let before = staged_documents(&repo);
    for chunk in tracked.chunks(100) {
        let mut command = Command::new("git");
        command.args(["--literal-pathspecs", "add", "--renormalize", "--"]).args(chunk).current_dir(&repo);
        command.env(clean::CONVERT_ENV, "1");
        // git has said why
        let code = command.status().ok().and_then(|st| st.code()).unwrap_or(1);
        if code != 0 {
            return code;
        }
    }
    let after = staged_documents(&repo);
    let mut n = 0;
    for (path, oid) in &after {
        if before.get(path).is_some_and(|old| old != oid) {
            println!("converted  {}", util::quote(path));
            n += 1;
        }
    }
    if n == 0 {
        println!("nothing to convert: every tracked document here is already stored unpacked");
    } else {
        println!("{n} document(s) staged as pointers; commit them (git commit)");
    }
    0
}

/// path -> blob id of every index entry.
fn staged_documents(repo: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(output) = Command::new("git").args(["ls-files", "-s", "-z"]).current_dir(repo).output() else { return out };
    for entry in output.stdout.split(|byte| *byte == 0) {
        let rec = String::from_utf8_lossy(entry);
        if let Some((meta, path)) = rec.split_once('\t') {
            let mut fields = meta.split(' ').skip(1);
            if let (Some(oid), Some("0")) = (fields.next(), fields.next()) {
                out.insert(path.to_owned(), oid.to_owned());
            }
        }
    }
    out
}

/// The profiles clean tries, as a pointer writes them, with their names.
fn profiles_cmd() -> i32 {
    println!(
        "pointer format {} (reads {}.0 and later)",
        pointer::format_version(pointer::VERSION),
        pointer::OLDEST_MAJOR
    );
    println!("PROFILE / profile= is <engine>-<level>-<memLevel>-<windowBits>-<strategy>[+tune<a.b.c.d>][+sync|+full]");
    println!();
    for profile in profiles::table() {
        println!("{:<36} {}", profile.listed_spec, profile.name);
    }
    println!();
    println!("A pointer holds only the left column; the name is a label for people.");
    0
}

/// `git zippy env`: what is installed and how this repository is set up.
fn env_cmd() -> i32 {
    println!("git-zippy {VERSION}   binary {}", setup::exe().display());
    println!(
        "pointers    writes {}, reads {}.0 and later",
        pointer::format_version(pointer::VERSION),
        pointer::OLDEST_MAJOR
    );
    println!("zlib        {} (built in)", zlib::zlib_version());
    println!("zlib-ng     {} (built in)", zlib::zlib_ng_version());
    println!("fallback    {} (built in)", preflate::version());
    let (_, lfs) = git(&["lfs", "version"], None);
    println!("git-lfs     {}", if lfs.trim().is_empty() { "MISSING" } else { lfs.trim() });
    for (name, scope) in [("global", "--global"), ("local", "--local")] {
        let (_, out) = git(&["config", scope, "--get-regexp", r"^(filter\.zippy\.|zippy\.)"], None);
        if !out.trim().is_empty() {
            println!("config {name}:");
            for line in out.trim().lines() {
                println!("  {line}");
            }
        }
    }
    let Some(repo) = repo_dir() else {
        println!("(not inside a repository)");
        return 0;
    };
    let lines = track::zippy_lines(&repo);
    if lines.is_empty() {
        println!("attributes  no filter=zippy pattern in .gitattributes (git zippy track \"*.docx\")");
    }
    for (pattern, line) in &lines {
        let bad = track::problems(line);
        if bad.is_empty() {
            println!("attributes  {pattern}: ok");
        } else {
            println!(
                "attributes  {pattern}: missing {} - fix with: git zippy track {}",
                bad.join(" "),
                util::sh_quote(pattern)
            );
        }
    }
    let hdir = setup::hooks_dir(&repo);
    for name in setup::HOOK_NAMES {
        let state = match &hdir {
            Some(path) => setup::classify_hook(&path.join(name)),
            None => "core.hooksPath is set",
        };
        println!("hook {name:<12} {state}");
    }
    let (_, remotes) = git(&["remote"], Some(&repo));
    for remote in remotes.split_whitespace() {
        let (_, specs) = git(&["config", "--get-all", &format!("remote.{remote}.fetch")], Some(&repo));
        let has = specs.split_whitespace().any(|spec| spec.contains(container::REF));
        println!("fetch {remote:<10} {}", if has { "container refspec present" } else { "container refspec MISSING" });
    }
    let (_, more) = git(&["for-each-ref", "--format=%(refname)", "refs/zippy-remotes/"], Some(&repo));
    let mut refs = vec![container::REF.to_owned(), container::LOCAL.to_owned(), container::STAGED.to_owned()];
    refs.extend(more.split_whitespace().map(str::to_owned));
    for refname in refs {
        // three levels only: what a remote listed is not walked into
        let state = match git2::Repository::open(&repo).ok().and_then(|opened| {
            let commit = container::commit_at(&opened, &refname)?;
            Some(container::leaves(&opened, Some(&commit.tree().ok()?)).len())
        }) {
            Some(n) => format!("{n} parts tree(s)"),
            None => "absent".to_owned(),
        };
        println!("{refname:<36} {state}");
    }
    0
}

/// `git zippy checkout`: rebuild documents that still hold pointer text.
fn checkout_cmd(args: &[String]) -> i32 {
    let Some(repo) = repo_dir() else {
        eprintln!("git zippy checkout: not inside a git repository");
        return 1;
    };
    if git(&["config", "filter.zippy.process"], None).1.trim().is_empty()
        && git(&["config", "filter.zippy.smudge"], None).1.trim().is_empty()
    {
        eprintln!("git zippy checkout: the zippy filter is not configured; run 'git zippy install'");
        return 1;
    }
    let cwd = env::current_dir().ok();
    let found = match track::pointer_files(&repo, args, cwd.as_deref()) {
        Ok(found) => found,
        Err(err) => {
            eprintln!("git zippy checkout: {err}");
            return 1;
        }
    };
    if found.is_empty() {
        if !args.is_empty() {
            let mut ls = vec!["ls-files", "--"];
            ls.extend(args.iter().map(String::as_str));
            if git(&ls, None).1.trim().is_empty() {
                eprintln!("git zippy checkout: no tracked file matches the path(s) given");
                return 1;
            }
        }
        println!("no pointer files to restore");
        return 0;
    }
    let status = track::checkout(&repo, &found).unwrap_or(1);
    let left = track::pointer_files(&repo, &found, None).unwrap_or_default();
    let restored = found.iter().filter(|path| !left.contains(path) && repo.join(path).exists()).count();
    println!("restored {restored} of {} document(s)", found.len());
    if status == 0 && restored < found.len() { 1 } else { status }
}

/// The part of `git zippy verify` that looks at the working tree; 1 when a file holds pointer text.
fn worktree_pointers() -> i32 {
    let Some(repo) = repo_dir() else { return 0 };
    let found = track::pointer_files(&repo, &[], None).unwrap_or_default();
    for path in &found {
        println!("POINTER TEXT  {}", util::quote(path));
    }
    if !found.is_empty() {
        println!(
            "{} document(s) in the working tree hold pointer text; restore them with: git zippy checkout",
            found.len()
        );
        return 1;
    }
    0
}

/// `git zippy track`: list the tracked patterns, or add some.
fn track_cmd(args: &[String]) -> i32 {
    let Some(repo) = repo_dir() else {
        eprintln!("git zippy track: not inside a git repository");
        return 1;
    };
    let (patterns, lfs) = match track::parse_args(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("git zippy track: {err}");
            return 2;
        }
    };
    if patterns.is_empty() {
        let lines = track::zippy_lines(&repo);
        println!(
            "{}",
            if lines.is_empty() { "Nothing is tracked by git zippy (.gitattributes)" } else { "Tracked by git zippy:" }
        );
        for (_, line) in lines {
            let bad = track::problems(&line);
            let note = if bad.is_empty() { String::new() } else { format!("    <- missing {}", bad.join(" ")) };
            println!("    {}{note}", line.trim());
        }
        return 0;
    }
    match track::track(&repo, &patterns, lfs.as_deref()) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            0
        }
        Err(err) => {
            eprintln!("git zippy track: {err}");
            1
        }
    }
}

/// `git zippy untrack`: take patterns out of .gitattributes.
fn untrack_cmd(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("usage: git zippy untrack PATTERN...");
        return 2;
    }
    let Some(repo) = repo_dir() else {
        eprintln!("git zippy untrack: not inside a git repository");
        return 1;
    };
    match track::untrack(&repo, args) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            0
        }
        Err(err) => {
            eprintln!("git zippy untrack: {err}");
            1
        }
    }
}

/// Standard input up to its end, or up to an error.
fn read_stdin() -> Vec<u8> {
    let mut bytes = Vec::new();
    util::best_effort(io::stdin().lock().read_to_end(&mut bytes));
    bytes
}

/// For clean: half a document must not be stored as the document.
fn read_stdin_whole() -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    io::stdin().lock().read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The working tree of `repo`; the current folder when it has none.
fn workdir_of(repo: &git2::Repository) -> PathBuf {
    repo.workdir().map_or_else(|| env::current_dir().unwrap_or_default(), Path::to_path_buf)
}

/// The single-file clean filter (git < 2.11, or no filter.zippy.process).
fn clean_cmd(args: &[String]) -> i32 {
    log::use_command("clean");
    let Some(path) = args.first() else {
        crate::error!("No path argument; git passes one via %f in the filter definition.");
        eprintln!("usage: git zippy clean PATH   (git runs this; the document comes on standard input)");
        return 1;
    };
    let data = match read_stdin_whole() {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("[zippy] {}: the document could not be read from git: {err}", util::quote(path));
            return 1;
        }
    };
    let repo = match filter_process::discover() {
        Ok(repo) => repo,
        Err(err) => {
            eprintln!("git-zippy clean: failed to clean {}: {err}", util::quote(path));
            return 1;
        }
    };
    setup::ensure_repo(&workdir_of(&repo));
    match clean::clean_bytes(&repo, path, &data) {
        Ok(out) => {
            clean::record_new_trees(&repo);
            util::best_effort(container::fold_tracking(&repo));
            let mut so = io::stdout().lock();
            if so.write_all(&out).and_then(|()| so.flush()).is_err() {
                return 1;
            }
            0
        }
        Err(clean::CleanError::Refused(message)) => {
            eprintln!("git-zippy clean: {message}");
            1
        }
        Err(clean::CleanError::Failed(err)) => {
            crate::error!("Unhandled exception: {err}");
            eprintln!("git-zippy clean: failed to clean {}: {err}", util::quote(path));
            1
        }
    }
}

/// The single-file smudge filter: never fails toward git.
fn smudge_cmd(args: &[String]) -> i32 {
    log::use_command("smudge");
    container::ONE_DOCUMENT.store(true, atomic::Ordering::Relaxed);
    let path = args.first().cloned().unwrap_or_else(|| "<unknown>".into());
    let data = read_stdin();
    let out = if pointer::is_pointer(&data) {
        // a panic is this document's failure too: the pointer text is written
        let result = util::guard(|| {
            let repo = filter_process::discover()?;
            setup::ensure_repo(&workdir_of(&repo));
            util::best_effort(container::fold_tracking(&repo));
            smudge::smudge_bytes(Some(&repo), &path, &data)
        });
        match result {
            Ok(bytes) => bytes,
            Err(err) => {
                crate::error!("Unhandled exception: {err}");
                eprint!("{}", smudge::failure_report(&[(path.clone(), err.0)]));
                data
            }
        }
    } else {
        data
    };
    let mut so = io::stdout().lock();
    util::best_effort(so.write_all(&out).and_then(|()| so.flush()));
    0
}

/// The commands that need an open repository: verify, sync, prune and hook.
fn repo_cmd(cmd: &str, args: &[String]) -> util::Result<i32> {
    let most = match cmd {
        "verify" | "sync" => 1,
        "prune" => 0,
        _ => usize::MAX,
    };
    if args.len() > most || (cmd != "hook" && args.iter().any(|arg| arg.starts_with("--"))) {
        eprintln!("git zippy {cmd}: unexpected argument\nusage: git zippy verify [REV] | sync [REMOTE] | prune");
        return Ok(2);
    }
    let repo = filter_process::discover()?;
    match cmd {
        "verify" => {
            let rev = args.first().map_or("HEAD", String::as_str);
            let status = container::verify(&repo, rev)?;
            if args.is_empty() {
                let w = worktree_pointers();
                Ok(if w != 0 { w } else { status })
            } else {
                Ok(status)
            }
        }
        "sync" => {
            container::SYNCING.store(true, atomic::Ordering::Relaxed);
            container::sync_command(&repo, args.first().map_or("origin", String::as_str))?;
            Ok(0)
        }
        "prune" => {
            let (kept, dropped) = container::prune(&repo)?;
            println!("{}: {dropped} parts tree(s) dropped, {kept} kept", container::LOCAL);
            Ok(0)
        }
        "hook" if args.first().map(String::as_str) == Some("post-commit") => {
            container::post_commit(&repo)?;
            Ok(0)
        }
        "hook" if args.first().map(String::as_str) == Some("pre-push") => {
            let input = String::from_utf8_lossy(&read_stdin()).into_owned();
            let lines: Vec<String> = input.lines().map(str::to_owned).collect();
            container::pre_push(&repo, args.get(1).map_or("origin", String::as_str), &lines)?;
            Ok(0)
        }
        _ => {
            eprint!("{USAGE}");
            Ok(2)
        }
    }
}

fn main() {
    // libgit2 re-hashes every object it reads (SHA-1 with collision detection)
    // and checks that every object a new tree names exists. git does neither on
    // a plain read; smudge checks each rebuilt document against its sha256 and
    // clean writes trees only from blobs it just wrote. ZIPPY_STRICT=1 turns
    // both checks back on.
    if env::var("ZIPPY_STRICT").map_or(true, |value| value.trim() != "1") {
        opts::strict_hash_verification(false);
        opts::strict_object_creation(false);
    }
    // A path argument need not be UTF-8 (the single-file filters get %f).
    let words: Vec<String> = env::args_os().map(|arg| arg.to_string_lossy().into_owned()).collect();
    let cmd = words.get(1).cloned().unwrap_or_default();
    // One line instead of a Rust backtrace notice; the filter turns a panic
    // in one document into that document's failure (util::guard).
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
    // `git zippy verify | head` must end quietly, not with a failed print.
    // Not for the filters and hooks: there a closed pipe is an error to report.
    #[cfg(unix)]
    if !matches!(cmd.as_str(), "clean" | "smudge" | "filter-process" | "hook") {
        // SAFETY: nothing else has started yet, and the default action is not
        // a function of ours.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    let args: Vec<String> = words.iter().skip(2).cloned().collect();
    let code = match cmd.as_str() {
        // internal: the capped rebuild of smudge (preflate.rs)
        "preflate-recreate" => preflate::helper_main(args.first().and_then(|arg| arg.parse().ok()).unwrap_or(0)),
        "clean" => clean_cmd(&args),
        "smudge" => smudge_cmd(&args),
        "filter-process" => filter_process::main(),
        "install" => install(&args),
        "uninstall" => uninstall(&args),
        "env" => env_cmd(),
        "profiles" => profiles_cmd(),
        "track" => track_cmd(&args),
        "untrack" => untrack_cmd(&args),
        "checkout" => checkout_cmd(&args),
        "convert" => convert_cmd(&args),
        "version" | "--version" => {
            println!(
                "git-zippy {VERSION}{}",
                if cfg!(feature = "fault-injection") { " (test build: fault injection)" } else { "" }
            );
            0
        }
        "verify" | "sync" | "prune" | "hook" => match repo_cmd(&cmd, &args) {
            Ok(code) => code,
            Err(err) => {
                container::log(&format!("error: {err}"));
                1
            }
        },
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            0
        }
        _ => {
            eprint!("{USAGE}");
            2
        }
    };
    util::best_effort(io::stdout().flush());
    process::exit(code);
}
