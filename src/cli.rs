//! The command line: what `git zippy` understands, and which function does it.
//!
//! Each command returns its exit code. An error it returns instead is printed
//! as `git zippy <command>: <reason>` and ends with exit code 1.

mod attributes;
mod documents;
mod filter;
mod install;
mod parts;
mod show;

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::{Args, Parser, Subcommand};

use crate::compression::preflate;
use crate::integration::filter_process;
use crate::storage::lfs;
use crate::util::{self, Error, Result};

/// This program's version.
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The version as `git zippy version` prints it. A build that can fail on
/// purpose says so.
const FULL_VERSION: &str = if cfg!(feature = "fault-injection") {
    concat!(env!("CARGO_PKG_VERSION"), " (test build: fault injection)")
} else {
    VERSION
};

/// Store zip-based documents (.docx, .odt, .epub) unpacked in git
#[derive(Parser)]
#[command(
    name = "git-zippy",
    bin_name = "git zippy",
    version = FULL_VERSION,
    after_help = "Called by git and by the hooks, not by hand: clean, smudge, filter-process, hook."
)]
struct Cli {
    /// What to do.
    #[command(subcommand)]
    command: Task,
}

/// The commands. The first lines of these comments are the help texts.
#[derive(Subcommand)]
enum Task {
    /// Configure the filter, for this machine or for one repository
    Install(InstallArgs),
    /// Remove the configuration and the hooks; documents stay as they are
    Uninstall(ScopeArgs),
    /// Store files that match PATTERN unpacked; without one, list the patterns
    Track(TrackArgs),
    /// Take patterns out of .gitattributes
    Untrack {
        /// Patterns as they were given to `git zippy track`
        #[arg(value_name = "PATTERN", required = true)]
        patterns: Vec<String>,
    },
    /// Rebuild documents that still hold pointer text
    Checkout(PathArgs),
    /// Store documents that were committed without zippy unpacked
    Convert(PathArgs),
    /// Show what is configured, found and missing
    Env,
    /// Show what a pointer's PROFILE means
    Profiles,
    /// Check that every pointer has its parts
    Verify {
        /// The commit to look at [default: HEAD, and the files in the working tree]
        rev: Option<String>,
    },
    /// Send a remote the parts it lacks for commits it already has
    Sync {
        /// The remote's name
        #[arg(default_value = "origin")]
        remote: String,
    },
    /// Drop unpushed versions that nothing names any more
    Prune,
    /// Print the version
    Version,
    /// Called by the git hooks
    #[command(subcommand, hide = true)]
    Hook(Hook),
    /// Called by git for one file: a document in, its pointer out
    #[command(hide = true, disable_help_flag = true)]
    Clean(FileArg),
    /// Called by git for one file: a pointer in, its document out
    #[command(hide = true, disable_help_flag = true)]
    Smudge(FileArg),
    /// Called by git for many files
    #[command(hide = true)]
    FilterProcess,
    /// Called by smudge: rebuild one part with limited memory
    #[command(hide = true)]
    PreflateRecreate {
        /// How many bytes the rebuild may use
        #[arg(default_value_t = 0)]
        limit: usize,
    },
}

/// The hooks that call `git zippy hook`.
#[derive(Subcommand)]
enum Hook {
    /// Note the parts of the documents just committed
    PostCommit,
    /// Send the parts of the commits being pushed
    #[command(disable_help_flag = true)]
    PrePush {
        /// The remote's name and address, as git gives them to the hook
        #[arg(value_name = "REMOTE URL", allow_hyphen_values = true, trailing_var_arg = true)]
        remote: Vec<String>,
    },
}

/// Which git config is meant.
#[derive(Args)]
struct ScopeArgs {
    /// Only this repository, not the whole machine
    #[arg(long)]
    local: bool,
}

/// The options of `git zippy install`.
#[derive(Args)]
struct InstallArgs {
    /// The same choice as for uninstall.
    #[command(flatten)]
    scope: ScopeArgs,
    /// Replace hooks that are not git zippy's
    #[arg(long)]
    force: bool,
}

/// The options of `git zippy track`.
#[derive(Args)]
struct TrackArgs {
    /// Patterns as in .gitattributes, such as "*.docx"
    #[arg(value_name = "PATTERN")]
    patterns: Vec<String>,
    /// Keep images inside the documents in Git LFS [extensions, if none are given: jpg,jpeg,png]
    #[arg(long, value_name = "EXT,EXT", num_args = 0..=1, require_equals = true, value_delimiter = ',')]
    #[arg(default_missing_values = lfs::DEFAULT_EXTENSIONS, overrides_with = "no_lfs", overrides_with = "lfs")]
    lfs: Option<Vec<String>>,
    /// Keep all parts in git (as without --lfs)
    #[arg(long, overrides_with = "lfs")]
    no_lfs: bool,
}

/// Which documents a command is about.
#[derive(Args)]
struct PathArgs {
    /// Files, folders or patterns, from the current folder [default: the whole repository]
    #[arg(value_name = "PATH")]
    paths: Vec<String>,
}

/// The file a filter is called for.
#[derive(Args)]
struct FileArg {
    /// Its path. Any name can come: one that starts with a hyphen is no option.
    #[arg(allow_hyphen_values = true)]
    path: Option<String>,
}

/// Read the command line, do what it says and return the exit code.
pub fn run() -> i32 {
    // A path argument need not be UTF-8 (the single-file filters get %f).
    let words = env::args_os().map(|word| word.to_string_lossy().into_owned());
    let code = match Cli::try_parse_from(words) {
        Ok(cli) => {
            quiet_on_closed_pipe(&cli.command);
            dispatch(cli.command)
        }
        Err(err) => {
            // printed here and not by clap: the text repeats what the user
            // typed, and control characters in it are made visible. git
            // answers `git zippy --help` itself, by looking for a man page.
            let text = err.render().to_string().replace("try '--help'", "try 'git zippy help'");
            if err.use_stderr() {
                eprint!("{text}");
            } else {
                print!("{text}");
            }
            err.exit_code()
        }
    };
    util::best_effort(io::stdout().flush());
    code
}

/// `git zippy verify | head` must end quietly, not with a failed print. Not
/// for the filters and hooks: there a closed pipe is an error to report.
fn quiet_on_closed_pipe(task: &Task) {
    #[cfg(unix)]
    if !matches!(task, Task::Clean(_) | Task::Smudge(_) | Task::FilterProcess | Task::Hook(_)) {
        // SAFETY: nothing else has started yet, and the default action is not
        // a function of ours.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    #[cfg(not(unix))]
    let _: &Task = task;
}

/// Run one command and print its error, if it returns one.
fn dispatch(task: Task) -> i32 {
    let (name, result) = match task {
        Task::Install(args) => ("install", install::install(args.scope.local, args.force)),
        Task::Uninstall(args) => ("uninstall", Ok(install::uninstall(args.local))),
        Task::Track(args) => ("track", attributes::track(&args.patterns, args.lfs.as_deref())),
        Task::Untrack { patterns } => ("untrack", attributes::untrack(&patterns)),
        Task::Checkout(args) => ("checkout", documents::checkout(&args.paths)),
        Task::Convert(args) => ("convert", documents::convert(&args.paths)),
        Task::Env => ("env", Ok(show::env())),
        Task::Profiles => ("profiles", Ok(show::profiles())),
        Task::Version => {
            println!("git-zippy {FULL_VERSION}");
            return 0;
        }
        Task::Verify { rev } => return parts::reported(parts::verify(rev.as_deref())),
        Task::Sync { remote } => return parts::reported(parts::sync(&remote)),
        Task::Prune => return parts::reported(parts::prune()),
        Task::Hook(Hook::PostCommit) => return parts::reported(parts::post_commit()),
        Task::Hook(Hook::PrePush { remote }) => return parts::reported(parts::pre_push(&remote)),
        Task::Clean(file) => return filter::clean(file.path.as_deref()),
        Task::Smudge(file) => return filter::smudge(file.path.as_deref()),
        Task::FilterProcess => return filter_process::main(),
        Task::PreflateRecreate { limit } => return preflate::helper_main(limit),
    };
    result.unwrap_or_else(|err| {
        eprintln!("git zippy {name}: {err}");
        1
    })
}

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
    let (code, out) = git(&["rev-parse", "--show-toplevel"], None);
    let text = out.trim();
    (code == 0 && !text.is_empty()).then(|| PathBuf::from(text))
}

/// The top of the working tree, for a command that cannot work without one.
fn needed_repo_dir() -> Result<PathBuf> {
    repo_dir().ok_or_else(|| Error("not inside a git repository".into()))
}

/// Print each line.
fn print_lines(lines: &[String]) {
    for line in lines {
        println!("{line}");
    }
}

#[cfg(test)]
mod tests;
