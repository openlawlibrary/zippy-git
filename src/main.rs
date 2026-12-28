//! git zippy - store zip-based documents (.docx, .odt, .epub) unpacked in git
//! and rebuild them byte-identical. One binary: the command,
//! the git hooks and the clean/smudge filter (`clean %f`, `smudge %f`, `filter-process`).

// Everything the program prints goes through util::emit, which makes control
// characters visible: names and text from a repository (file names, pointer
// lines, attribute lines) must not be able to drive the user's terminal.
macro_rules! println {
    () => { $crate::util::emit(false, String::new(), true) };
    ($($t:tt)*) => { $crate::util::emit(false, format!($($t)*), true) };
}
macro_rules! print {
    ($($t:tt)*) => { $crate::util::emit(false, format!($($t)*), false) };
}
macro_rules! eprintln {
    () => { $crate::util::emit(true, String::new(), true) };
    ($($t:tt)*) => { $crate::util::emit(true, format!($($t)*), true) };
}
macro_rules! eprint {
    ($($t:tt)*) => { $crate::util::emit(true, format!($($t)*), false) };
}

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

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A pointer is a few KB; never read a large blob to find out.
pub const MAX_POINTER_BYTES: usize = 1 << 20;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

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

fn git(args: &[&str], cwd: Option<&Path>) -> (i32, String) {
    let mut c = Command::new("git");
    c.args(args);
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    match c.output() {
        Ok(o) => (o.status.code().unwrap_or(1), String::from_utf8_lossy(&o.stdout).into_owned()),
        Err(_) => (1, String::new()),
    }
}

fn repo_dir() -> Option<PathBuf> {
    let (rc, out) = git(&["rev-parse", "--show-toplevel"], None);
    let t = out.trim();
    if rc == 0 && !t.is_empty() { Some(PathBuf::from(t)) } else { None }
}

/// shutil.which: a path is checked as it is, a bare name on PATH.
#[cfg(unix)]
fn which(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let ok = |p: &Path| p.is_file() && p.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false);
    if name.contains('/') {
        return ok(Path::new(name));
    }
    std::env::var_os("PATH").is_some_and(|ps| std::env::split_paths(&ps).any(|d| ok(&d.join(name))))
}

/// shutil.which on Windows: no executable bit, so a file counts when it has
/// one of the PATHEXT extensions; a name without one is tried with each.
#[cfg(windows)]
fn which(name: &str) -> bool {
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let exts: Vec<String> = pathext.split(';').filter(|e| !e.is_empty()).map(|e| e.to_ascii_lowercase()).collect();
    let has_ext = |p: &Path| {
        p.extension()
            .is_some_and(|e| exts.iter().any(|x| x.trim_start_matches('.') == e.to_string_lossy().to_ascii_lowercase()))
    };
    let ok = |p: &Path| {
        if has_ext(p) && p.is_file() {
            return true;
        }
        exts.iter().any(|e| {
            let mut s = p.as_os_str().to_owned();
            s.push(e);
            Path::new(&s).is_file()
        })
    };
    if name.contains('/') || name.contains('\\') || name.contains(':') {
        return ok(Path::new(name));
    }
    std::env::var_os("PATH").is_some_and(|ps| std::env::split_paths(&ps).any(|d| ok(&d.join(name))))
}

fn filter_value(sub: &str) -> String {
    let exe = setup::exe();
    format!("\"{}\" {sub}", exe.display())
}

fn install(args: &[String]) -> i32 {
    let local = args.iter().any(|a| a == "--local");
    let force = args.iter().any(|a| a == "--force");
    if let Some(bad) = args.iter().find(|a| !matches!(a.as_str(), "--local" | "--force")) {
        eprintln!("git zippy install: unknown argument {}\nusage: git zippy install [--local] [--force]", util::q(bad));
        return 2;
    }
    let repo = repo_dir();
    if local && repo.is_none() {
        eprintln!("git zippy install --local: not inside a git repository");
        return 1;
    }
    let scope = if local { "--local" } else { "--global" };
    for (k, v) in [
        ("filter.zippy.clean", filter_value("clean %f")),
        ("filter.zippy.smudge", filter_value("smudge %f")),
        ("filter.zippy.process", filter_value("filter-process")),
        ("filter.zippy.required", "true".to_string()),
    ] {
        if git(&["config", scope, k, &v], None).0 != 0 {
            eprintln!("git zippy install: git config {scope} {k} failed; nothing more was changed");
            return 1;
        }
    }
    git(&["config", scope, "--unset", "zippy.python"], None);
    println!(
        "git zippy {VERSION}: filter configured ({}), binary {}",
        if local { "this repository" } else { "~/.gitconfig" },
        setup::exe().display()
    );
    if let Some(repo) = &repo {
        let uses = !track::zippy_lines(repo).is_empty();
        if local || uses {
            for (k, v) in setup::setup_repo(repo, force) {
                println!("  {k}: {v}");
            }
        }
        if uses
            && let Ok(found) = track::pointer_files(repo, &[], None)
            && !found.is_empty()
        {
            for line in track::report(&found) {
                println!("  {line}");
            }
        }
    }
    if !which("git-lfs") {
        println!("  note: git-lfs not found; zippy-lfs images cannot be uploaded or downloaded");
    }
    0
}

fn uninstall(args: &[String]) -> i32 {
    if let Some(bad) = args.iter().find(|a| a.as_str() != "--local") {
        eprintln!("git zippy uninstall: unknown argument {}\nusage: git zippy uninstall [--local]", util::q(bad));
        return 2;
    }
    let local = args.iter().any(|a| a == "--local");
    let scope = if local { "--local" } else { "--global" };
    git(&["config", scope, "--remove-section", "filter.zippy"], None);
    git(&["config", scope, "--unset", "zippy.python"], None);
    println!("filter configuration removed ({})", if local { "this repository" } else { "~/.gitconfig" });
    if let Some(repo) = repo_dir() {
        for (k, v) in setup::remove_repo(&repo) {
            println!("  {k}: {v}");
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
    if args.iter().any(|a| a.starts_with('-') && a != "--") {
        eprint!("{USAGE}");
        return 2;
    }
    let Some(repo) = repo_dir() else {
        eprintln!("git zippy convert: not inside a repository with a working tree");
        return 1;
    };
    let paths: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--").collect();
    // Only files with filter=zippy: --renormalize on anything else would
    // also re-apply line-ending rules to files this command has no business with.
    let cwd = std::env::current_dir().unwrap_or_else(|_| repo.clone());
    let mut ls = Command::new("git");
    ls.args(["ls-files", "-z", "--full-name", "--"]).current_dir(&cwd);
    if paths.is_empty() {
        ls.arg(":/");
    } else {
        ls.args(&paths);
    }
    let listed = match ls.output() {
        Ok(o) if o.status.success() => o.stdout,
        Ok(o) => {
            eprint!("{}", String::from_utf8_lossy(&o.stderr));
            return o.status.code().unwrap_or(1);
        }
        Err(e) => {
            eprintln!("git zippy convert: cannot run git: {e}");
            return 1;
        }
    };
    let tracked = track::with_zippy_filter(&repo, &listed);
    let before = staged_documents(&repo);
    for chunk in tracked.chunks(100) {
        let mut c = Command::new("git");
        c.args(["--literal-pathspecs", "add", "--renormalize", "--"]).args(chunk).current_dir(&repo);
        c.env(clean::CONVERT_ENV, "1");
        match c.status() {
            Ok(st) if st.success() => {}
            Ok(st) => return st.code().unwrap_or(1),
            Err(e) => {
                eprintln!("git zippy convert: cannot run git: {e}");
                return 1;
            }
        }
    }
    let after = staged_documents(&repo);
    let mut n = 0;
    for (path, oid) in &after {
        if before.get(path).is_some_and(|old| old != oid) {
            println!("converted  {}", util::q(&path));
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
fn staged_documents(repo: &Path) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Ok(o) = Command::new("git").args(["ls-files", "-s", "-z"]).current_dir(repo).output() else { return out };
    for rec in o.stdout.split(|b| *b == 0) {
        let rec = String::from_utf8_lossy(rec);
        if let Some((meta, path)) = rec.split_once('\t') {
            let f: Vec<&str> = meta.split(' ').collect();
            if f.len() == 3 && f[2] == "0" {
                out.insert(path.to_string(), f[1].to_string());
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
    for p in profiles::table() {
        println!("{:<36} {}", p.listed_spec, p.name);
    }
    println!();
    println!("A pointer holds only the left column; the name is a label for people.");
    0
}

fn env_cmd() -> i32 {
    println!("git-zippy {VERSION}   binary {}", setup::exe().display());
    println!(
        "pointers    writes {}, reads {}.0 and later",
        pointer::format_version(pointer::VERSION),
        pointer::OLDEST_MAJOR
    );
    println!("zlib        {} ({})", zlib::zlib_version(), "built in");
    println!("zlib-ng     {} (built in)", zlib::zlib_ng_version());
    if preflate::is_available() {
        println!("fallback    {} (built in)", preflate::version());
    } else {
        println!("fallback    MISSING ($ZIPPY_PREFLATE points nowhere)");
    }
    let (_, lfs) = git(&["lfs", "version"], None);
    println!("git-lfs     {}", if lfs.trim().is_empty() { "MISSING" } else { lfs.trim() });
    for scope in ["--global", "--local"] {
        let (_, out) = git(&["config", scope, "--get-regexp", r"^(filter\.zippy\.|zippy\.)"], None);
        if !out.trim().is_empty() {
            println!("config {}:", &scope[2..]);
            for l in out.trim().lines() {
                println!("  {l}");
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
            Some(h) => setup::classify_hook(&h.join(name)),
            None => "core.hooksPath is set",
        };
        println!("hook {name:<12} {state}");
    }
    let (_, remotes) = git(&["remote"], Some(&repo));
    for remote in remotes.split_whitespace() {
        let (_, specs) = git(&["config", "--get-all", &format!("remote.{remote}.fetch")], Some(&repo));
        let has = specs.split_whitespace().any(|s| s.contains(container::REF));
        println!("fetch {remote:<10} {}", if has { "container refspec present" } else { "container refspec MISSING" });
    }
    let (_, more) = git(&["for-each-ref", "--format=%(refname)", "refs/zippy-remotes/"], Some(&repo));
    let mut refs = vec![container::REF.to_string(), container::LOCAL.to_string(), container::STAGED.to_string()];
    refs.extend(more.split_whitespace().map(str::to_string));
    for r in refs {
        // three levels only: what a remote listed is not walked into
        let state = match git2::Repository::open(&repo).ok().and_then(|g| {
            let c = container::commit_at(&g, &r)?;
            container::leaves(&g, Some(&c.tree().ok()?)).ok().map(|l| l.len())
        }) {
            Some(n) => format!("{n} parts tree(s)"),
            None => "absent".to_string(),
        };
        println!("{r:<36} {state}");
    }
    0
}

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
    let cwd = std::env::current_dir().ok();
    let found = match track::pointer_files(&repo, args, cwd.as_deref()) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("git zippy checkout: {e}");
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
    println!("restored {} of {} document(s)", found.len() - left.len(), found.len());
    if status != 0 {
        status
    } else if left.is_empty() {
        0
    } else {
        1
    }
}

fn worktree_pointers() -> i32 {
    let Some(repo) = repo_dir() else { return 0 };
    let found = track::pointer_files(&repo, &[], None).unwrap_or_default();
    for p in &found {
        println!("POINTER TEXT  {}", util::q(p));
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

fn track_cmd(args: &[String]) -> i32 {
    let Some(repo) = repo_dir() else {
        eprintln!("git zippy track: not inside a git repository");
        return 1;
    };
    let (patterns, lfs) = match track::parse_args(args) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("git zippy track: {e}");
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
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("git zippy track: {e}");
            1
        }
    }
}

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
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("git zippy untrack: {e}");
            1
        }
    }
}

fn read_stdin() -> Vec<u8> {
    let mut v = Vec::new();
    let _ = std::io::stdin().lock().read_to_end(&mut v);
    v
}

/// For clean: half a document must not be stored as the document.
fn read_stdin_whole() -> std::io::Result<Vec<u8>> {
    let mut v = Vec::new();
    std::io::stdin().lock().read_to_end(&mut v)?;
    Ok(v)
}

fn workdir_of(repo: &git2::Repository) -> PathBuf {
    repo.workdir().map(Path::to_path_buf).unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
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
        Ok(d) => d,
        Err(e) => {
            eprintln!("[zippy] {}: the document could not be read from git: {e}", util::q(path));
            return 1;
        }
    };
    let repo = match filter_process::discover() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("git-zippy clean: failed to clean {}: {e}", util::q(&path));
            return 1;
        }
    };
    setup::ensure_repo(&workdir_of(&repo));
    match clean::clean_bytes(&repo, path, &data) {
        Ok(out) => {
            clean::record_new_trees(&repo);
            let _ = container::fold_tracking(&repo);
            let mut so = std::io::stdout().lock();
            if so.write_all(&out).and_then(|_| so.flush()).is_err() {
                return 1;
            }
            0
        }
        Err(clean::CleanError::Refused(m)) => {
            eprintln!("git-zippy clean: {m}");
            1
        }
        Err(clean::CleanError::Failed(e)) => {
            crate::error!("Unhandled exception: {e}");
            eprintln!("git-zippy clean: failed to clean {}: {e}", util::q(&path));
            1
        }
    }
}

/// The single-file smudge filter: never fails toward git.
fn smudge_cmd(args: &[String]) -> i32 {
    log::use_command("smudge");
    container::ONE_DOCUMENT.store(true, std::sync::atomic::Ordering::Relaxed);
    let path = args.first().cloned().unwrap_or_else(|| "<unknown>".into());
    let data = read_stdin();
    let out = if pointer::is_pointer(&data) {
        // a panic is this document's failure too: the pointer text is written
        let r = util::guard(|| {
            filter_process::discover().and_then(|repo| {
                setup::ensure_repo(&workdir_of(&repo));
                let _ = container::fold_tracking(&repo);
                smudge::smudge_bytes(Some(&repo), &path, &data)
            })
        });
        match r {
            Ok(d) => d,
            Err(e) => {
                crate::error!("Unhandled exception: {e}");
                eprint!("{}", smudge::failure_report(&[(path.clone(), e.0)]));
                data
            }
        }
    } else {
        data
    };
    let mut so = std::io::stdout().lock();
    let _ = so.write_all(&out).and_then(|_| so.flush());
    0
}

fn repo_cmd(cmd: &str, args: &[String]) -> util::Result<i32> {
    let most = match cmd {
        "verify" | "sync" => 1,
        "prune" => 0,
        _ => usize::MAX,
    };
    if args.len() > most || (cmd != "hook" && args.iter().any(|a| a.starts_with("--"))) {
        eprintln!("git zippy {cmd}: unexpected argument\nusage: git zippy verify [REV] | sync [REMOTE] | prune");
        return Ok(2);
    }
    let repo = filter_process::discover()?;
    match cmd {
        "verify" => {
            let rev = args.first().map(String::as_str).unwrap_or("HEAD");
            let status = container::verify(&repo, rev)?;
            if args.is_empty() {
                let w = worktree_pointers();
                Ok(if w != 0 { w } else { status })
            } else {
                Ok(status)
            }
        }
        "sync" => {
            container::SYNCING.store(true, std::sync::atomic::Ordering::Relaxed);
            container::sync_command(&repo, args.first().map(String::as_str).unwrap_or("origin"))?;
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
            let lines: Vec<String> = input.lines().map(str::to_string).collect();
            container::pre_push(&repo, args.get(1).map(String::as_str).unwrap_or("origin"), &lines)?;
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
    if std::env::var("ZIPPY_STRICT").map(|v| v.trim() != "1").unwrap_or(true) {
        git2::opts::strict_hash_verification(false);
        git2::opts::strict_object_creation(false);
    }
    // A path argument need not be UTF-8 (the single-file filters get %f).
    let argv: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    let cmd = argv.get(1).cloned().unwrap_or_default();
    // One line instead of a Rust backtrace notice; the filter turns a panic
    // in one document into that document's failure (util::guard).
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map(|l| format!(" ({}:{})", l.file(), l.line())).unwrap_or_default();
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
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    let args: Vec<String> = argv.iter().skip(2).cloned().collect();
    let code = match cmd.as_str() {
        // internal: the capped rebuild of smudge (preflate.rs)
        "preflate-recreate" => preflate::helper_main(args.first().and_then(|a| a.parse().ok()).unwrap_or(0)),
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
            Ok(c) => c,
            Err(e) => {
                container::log(&format!("error: {e}"));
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
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}
