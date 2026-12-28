//! The filters' logs (utils.configure_logging): zippy_<command>.log in the
//! current directory, warnings and errors only unless ZIPPY_LOG=info|debug,
//! created on the first message. Format: "%(asctime)s %(levelname)s: %(message)s".

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Level {
    Debug = 10,
    Info = 20,
    Warning = 30,
    Error = 40,
}

static LEVEL: AtomicU8 = AtomicU8::new(0);

struct Sink {
    command: String,
    /// None: the log could not be opened safely; nothing is written.
    files: Vec<(String, Option<File>)>,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

pub fn level() -> Level {
    match LEVEL.load(Ordering::Relaxed) {
        10 => Level::Debug,
        20 => Level::Info,
        30 => Level::Warning,
        40 => Level::Error,
        _ => {
            let l = match std::env::var("ZIPPY_LOG").unwrap_or_default().trim().to_lowercase().as_str() {
                "debug" => Level::Debug,
                "info" => Level::Info,
                _ => Level::Warning,
            };
            LEVEL.store(l as u8, Ordering::Relaxed);
            l
        }
    }
}

pub fn enabled(l: Level) -> bool {
    l >= level()
}

/// Send what follows to zippy_<command>.log (the long-running filter
/// switches between clean and smudge per request).
pub fn use_command(command: &str) {
    let mut s = SINK.lock().unwrap();
    match s.as_mut() {
        Some(sink) => sink.command = command.to_string(),
        None => *s = Some(Sink { command: command.to_string(), files: Vec::new() }),
    }
}

/// Like Python's logging: local time with milliseconds.
#[cfg(unix)]
fn timestamp() -> String {
    unsafe {
        let mut tv: libc::timeval = std::mem::zeroed();
        libc::gettimeofday(&mut tv, std::ptr::null_mut());
        let t: libc::time_t = tv.tv_sec;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            tv.tv_usec / 1000
        )
    }
}

/// Like Python's logging: local time with milliseconds (GetLocalTime).
#[cfg(windows)]
fn timestamp() -> String {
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
        fn GetLocalTime(st: *mut SystemTime);
    }
    let mut st = SystemTime::default();
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03}",
        st.year, st.month, st.day, st.hour, st.minute, st.second, st.milliseconds
    )
}

pub fn write(l: Level, msg: &str) {
    if !enabled(l) {
        return;
    }
    let name = match l {
        Level::Debug => "DEBUG",
        Level::Info => "INFO",
        Level::Warning => "WARNING",
        Level::Error => "ERROR",
    };
    // One message, one line: text from a repository cannot start a line of its own.
    let line = format!("{} {}: {}\n", timestamp(), name, crate::util::q(msg));
    let mut s = SINK.lock().unwrap();
    let sink = s.get_or_insert_with(|| Sink { command: "zippy".into(), files: Vec::new() });
    let cmd = sink.command.clone();
    if !sink.files.iter().any(|(c, _)| *c == cmd) {
        let path = std::env::current_dir().unwrap_or_default().join(format!("zippy_{cmd}.log"));
        // A repository can also carry the log's name as an ordinary file:
        // lines written into it would be part of the user's next commit.
        let f = if tracked(&path) {
            eprintln!("[zippy] not writing zippy_{cmd}.log: this repository tracks a file of that name");
            None
        } else {
            open_log(&path)
        };
        if f.is_none() && !tracked(&path) && std::fs::symlink_metadata(&path).is_ok() {
            eprintln!("[zippy] not writing zippy_{cmd}.log: it is a symbolic link or not a regular file");
        }
        sink.files.push((cmd.clone(), f));
    }
    if let Some((_, Some(f))) = sink.files.iter_mut().find(|(c, _)| *c == cmd) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Whether the index (any stage) or HEAD holds the log's path.
fn tracked(path: &std::path::Path) -> bool {
    // as the filter finds its repository: GIT_DIR first
    let Ok(repo) =
        crate::filter_process::discover().or_else(|_| git2::Repository::discover(path.parent().unwrap_or(path)))
    else {
        return false;
    };
    let Some(rel) = repo.workdir().and_then(|w| {
        let w = w.canonicalize().ok()?;
        path.parent()?.canonicalize().ok()?.join(path.file_name()?).strip_prefix(&w).ok().map(|p| p.to_path_buf())
    }) else {
        return false;
    };
    let in_index = repo.index().is_ok_and(|i| (0..=3).any(|stage| i.get_path(&rel, stage).is_some()));
    in_index || repo.head().ok().and_then(|h| h.peel_to_tree().ok()).is_some_and(|t| t.get_path(&rel).is_ok())
}

/// The log is in the working tree, which a repository fills: a commit can
/// put a symbolic link (or, elsewhere, a pipe) at the log's name. Only a
/// regular file is appended to, and a link is never followed.
fn open_log(path: &std::path::Path) -> Option<File> {
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if !m.file_type().is_file() {
            return None;
        }
    }
    let mut o = OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself
    }
    let f = o.open(path).ok()?;
    if !f.metadata().ok()?.file_type().is_file() {
        return None;
    }
    Some(f)
}

#[macro_export]
macro_rules! debug {
    ($($t:tt)*) => { if $crate::log::enabled($crate::log::Level::Debug) { $crate::log::write($crate::log::Level::Debug, &format!($($t)*)) } };
}
#[macro_export]
macro_rules! info {
    ($($t:tt)*) => { if $crate::log::enabled($crate::log::Level::Info) { $crate::log::write($crate::log::Level::Info, &format!($($t)*)) } };
}
#[macro_export]
macro_rules! warning {
    ($($t:tt)*) => { $crate::log::write($crate::log::Level::Warning, &format!($($t)*)) };
}
#[macro_export]
macro_rules! error {
    ($($t:tt)*) => { $crate::log::write($crate::log::Level::Error, &format!($($t)*)) };
}
