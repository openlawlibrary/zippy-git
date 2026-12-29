//! The filters' logs: `zippy_<command>.log` in the current directory, warnings
//! and errors only unless `ZIPPY_LOG=info|debug`, created on the first message.
//! A line reads `2026-01-31 12:00:00,123 WARNING: message`.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use crate::integration::filter_process;
use crate::util;

#[cfg(unix)]
use std::mem;
#[cfg(unix)]
use std::ptr;

/// How serious a message is, least first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Details for finding a fault.
    Debug,
    /// What was done.
    Info,
    /// Something the user should know, though the work went on.
    Warning,
    /// A document could not be stored or rebuilt.
    Error,
}

/// Where the messages of this process go.
struct Sink {
    /// The command whose log is written now.
    command: String,
    /// None: the log could not be opened safely; nothing is written.
    files: Vec<(String, Option<File>)>,
}

/// The logs of this process; None before the first use.
static SINK: Mutex<Option<Sink>> = Mutex::new(None);

/// The least serious level that is written, from `ZIPPY_LOG`.
fn level() -> Level {
    static LEVEL: OnceLock<Level> = OnceLock::new();
    *LEVEL.get_or_init(|| match env::var("ZIPPY_LOG").unwrap_or_default().trim().to_lowercase().as_str() {
        "debug" => Level::Debug,
        "info" => Level::Info,
        _ => Level::Warning,
    })
}

/// Whether messages of this level are written.
pub fn enabled(wanted: Level) -> bool {
    wanted >= level()
}

/// Send what follows to zippy_<command>.log (the long-running filter
/// switches between clean and smudge per request).
pub fn use_command(command: &str) {
    let mut guard = util::lock(&SINK);
    match guard.as_mut() {
        Some(sink) => command.clone_into(&mut sink.command),
        None => *guard = Some(Sink { command: command.to_owned(), files: Vec::new() }),
    }
}

/// The local time with milliseconds.
#[cfg(unix)]
fn timestamp() -> String {
    // SAFETY: a timeval is two numbers, for which all bits zero is a value.
    let mut now: libc::timeval = unsafe { mem::zeroed() };
    // SAFETY: `now` is ours to write to, and the time zone may be null.
    unsafe {
        libc::gettimeofday(&raw mut now, ptr::null_mut());
    }
    // SAFETY: a tm is numbers and one pointer that may be null.
    let mut local: libc::tm = unsafe { mem::zeroed() };
    // SAFETY: both pointers are to live variables of the types asked for, and
    // localtime_r keeps neither.
    unsafe {
        libc::localtime_r(&raw const now.tv_sec, &raw mut local);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03}",
        local.tm_year + 1900,
        local.tm_mon + 1,
        local.tm_mday,
        local.tm_hour,
        local.tm_min,
        local.tm_sec,
        now.tv_usec / 1000
    )
}

/// The local time with milliseconds (`GetLocalTime`).
#[cfg(windows)]
fn timestamp() -> String {
    /// Windows' SYSTEMTIME.
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(now: *mut SystemTime);
    }
    let mut now = SystemTime::default();
    // SAFETY: `now` has the layout of a SYSTEMTIME and is ours to write to.
    unsafe {
        GetLocalTime(&raw mut now);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03}",
        now.year, now.month, now.day, now.hour, now.minute, now.second, now.milliseconds
    )
}

/// The macros below ask `enabled` first; warnings and errors always are.
pub fn write(wanted: Level, msg: &str) {
    let name = match wanted {
        Level::Debug => "DEBUG",
        Level::Info => "INFO",
        Level::Warning => "WARNING",
        Level::Error => "ERROR",
    };
    // One message, one line: text from a repository cannot start a line of its own.
    let line = format!("{} {}: {}\n", timestamp(), name, util::quote(msg));
    let mut guard = util::lock(&SINK);
    let sink = guard.get_or_insert_with(|| Sink { command: "zippy".into(), files: Vec::new() });
    let cmd = sink.command.clone();
    if !sink.files.iter().any(|(command, _)| *command == cmd) {
        let path = env::current_dir().unwrap_or_default().join(format!("zippy_{cmd}.log"));
        // A repository can also carry the log's name as an ordinary file:
        // lines written into it would be part of the user's next commit.
        let file = if tracked(&path) == Some(true) {
            eprintln!("[zippy] not writing zippy_{cmd}.log: this repository tracks a file of that name");
            None
        } else {
            open_log(&path)
        };
        if file.is_none() && tracked(&path) != Some(true) && fs::symlink_metadata(&path).is_ok() {
            eprintln!("[zippy] not writing zippy_{cmd}.log: it is a symbolic link or not a regular file");
        }
        sink.files.push((cmd.clone(), file));
    }
    if let Some((_, Some(file))) = sink.files.iter_mut().find(|(command, _)| *command == cmd) {
        util::best_effort(file.write_all(line.as_bytes()));
    }
}

/// Whether the index (any stage) or HEAD holds the log's path.
fn tracked(path: &Path) -> Option<bool> {
    // as the filter finds its repository: GIT_DIR first
    let folder = path.parent()?;
    let repo = filter_process::discover().ok().or_else(|| git2::Repository::discover(folder).ok())?;
    let rel = folder
        .canonicalize()
        .ok()?
        .join(path.file_name()?)
        .strip_prefix(repo.workdir()?.canonicalize().ok()?)
        .ok()?
        .to_path_buf();
    let in_index = repo.index().is_ok_and(|i| (0..=3).any(|stage| i.get_path(&rel, stage).is_some()));
    Some(in_index || repo.head().ok()?.peel_to_tree().ok()?.get_path(&rel).is_ok())
}

/// The log is in the working tree, which a repository fills: a commit can
/// put a symbolic link (or, elsewhere, a pipe) at the log's name. Only a
/// regular file is appended to, and a link is never followed.
fn open_log(path: &Path) -> Option<File> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && !meta.is_file()
    {
        return None;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// Log a detail; the text is only built when it is written.
#[macro_export]
macro_rules! debug {
    ($($t:tt)*) => { if $crate::log::enabled($crate::log::Level::Debug) { $crate::log::write($crate::log::Level::Debug, &format!($($t)*)) } };
}
/// Log what was done; the text is only built when it is written.
#[macro_export]
macro_rules! info {
    ($($t:tt)*) => { if $crate::log::enabled($crate::log::Level::Info) { $crate::log::write($crate::log::Level::Info, &format!($($t)*)) } };
}
/// Log a warning.
#[macro_export]
macro_rules! warning {
    ($($t:tt)*) => { $crate::log::write($crate::log::Level::Warning, &format!($($t)*)) };
}
/// Log an error.
#[macro_export]
macro_rules! error {
    ($($t:tt)*) => { $crate::log::write($crate::log::Level::Error, &format!($($t)*)) };
}
