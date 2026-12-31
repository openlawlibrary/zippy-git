//! Standard output for the protocol alone.

use std::fs::File;
use std::io;

/// A private copy of stdout for the protocol, with stdout itself pointed at
/// stderr so that stray prints cannot corrupt the pkt-line stream.
#[cfg(unix)]
pub fn private_stdout() -> io::Result<File> {
    use std::os::fd::AsFd as _;
    let proto = io::stdout().as_fd().try_clone_to_owned()?;
    // SAFETY: dup2 takes two numbers and touches no memory of ours; what
    // stdout was lives on in `proto`.
    unsafe {
        libc::dup2(2, 1);
    }
    Ok(File::from(proto))
}

/// Windows: duplicate the standard output handle, then make stderr's handle
/// the process's standard output (std's stdout looks it up on every write),
/// and point the C runtime's fd 1 at stderr too for the C libraries.
#[cfg(windows)]
pub fn private_stdout() -> io::Result<File> {
    use std::os::windows::io::{AsHandle as _, AsRawHandle as _, RawHandle};
    /// `STD_OUTPUT_HANDLE`, which Windows defines as the DWORD of -11.
    const STD_OUTPUT_HANDLE: u32 = (-11_i32).cast_unsigned();
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetStdHandle(which: u32, handle: RawHandle) -> i32;
    }
    let proto = io::stdout().as_handle().try_clone_to_owned()?;
    let err = io::stderr().as_handle().as_raw_handle();
    // SAFETY: `err` is this process's own stderr, which stays open; what
    // stdout was lives on in `proto`.
    if unsafe { SetStdHandle(STD_OUTPUT_HANDLE, err) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: dup2 takes two numbers and touches no memory of ours.
    unsafe {
        libc::dup2(2, 1);
    }
    Ok(File::from(proto))
}
