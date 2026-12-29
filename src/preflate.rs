//! The fallback compression, preflate-rs, linked in. Its version
//! and configuration decide the bytes of the corrections, so pointers name
//! the version.

use crate::num::{to_u64, to_usize};
use crate::util::{self, Error, Result};
use crate::zlib;
use std::env;
use std::io;
use std::result;
use std::sync::Mutex;
use std::thread;

/// The release of preflate-rs that Cargo.toml pins.
pub const PREFLATE_VERSION: &str = "0.7.6";

/// Decides the bytes of the corrections, like the version does.
const CONFIG: preflate_rs::PreflateConfig =
    preflate_rs::PreflateConfig { max_chain_length: 4096, plain_text_limit: usize::MAX, verify_compression: true };

/// 'preflate-rs/0.7.6': what pointers record in FALLBACK.
pub fn version() -> String {
    format!("preflate-rs/{PREFLATE_VERSION}")
}

/// preflate-rs takes about 30 microseconds per block, whatever the block
/// holds: a stream of millions of empty blocks is left to the residual tier.
const MAX_BLOCKS: usize = 1 << 16;

/// The corrections for one raw deflate stream, or why there are none.
fn split_one(comp: &[u8]) -> result::Result<Vec<u8>, String> {
    if zlib::more_blocks_than(comp, MAX_BLOCKS).map_err(|err| err.0)? {
        return Err(format!("the stream has more than {MAX_BLOCKS} blocks"));
    }
    let (res, _plain) = preflate_rs::preflate_whole_deflate_stream(comp, &CONFIG)
        .map_err(|err| format!("preflate could not model this stream: {err:?}"))?;
    if res.compressed_size != comp.len() {
        return Err(format!(
            "preflate modelled {} of {} bytes (trailing data after the deflate stream)",
            res.compressed_size,
            comp.len()
        ));
    }
    Ok(res.corrections)
}

/// The deflate stream from its plain bytes and corrections, rebuilt in this process.
fn recreate_one(plain: &[u8], corrections: &[u8]) -> result::Result<Vec<u8>, String> {
    preflate_rs::recreate_whole_deflate_stream(plain, corrections)
        .map_err(|err| format!("preflate could not recreate the stream: {err:?}"))
}

/// Runs job(0..n) on up to `available_parallelism` threads, results in order.
pub use crate::util::{parallel, parallel_n};

/// Corrections for each raw deflate stream: Ok(corrections) or Err(reason).
#[expect(clippy::indexing_slicing, reason = "`parallel` counts up to the length it is given")]
pub fn split(streams: &[&[u8]]) -> Vec<result::Result<Vec<u8>, String>> {
    parallel(streams.len(), |i| split_one(streams[i]))
}

/// Corrections up to this size are applied in this process. They are the
/// pointer author's: preflate-rs rebuilds as many blocks as they describe,
/// an empty block costs them 0.07 bits and this process about 100 bytes
/// (measured: 24 KB of pointer, 2 million blocks, 213 MB). 1 KiB is at most
/// some 85,000 blocks, 12 MB and under a second; the corrections of real
/// documents are far below it (median 64 bytes on the 20k set).
const INLINE_MAX: usize = 1 << 10;

/// Larger corrections are applied in a child process that may allocate
/// this much and no more, one at a time.
fn helper_cap(plain: usize) -> usize {
    let base = env::var("ZIPPY_PREFLATE_MAX_MB")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(256);
    // the part's share has a ceiling of its own: a large plain part must not
    // buy a rebuild of any size
    base.saturating_mul(1 << 20).saturating_add(plain.saturating_mul(32).min(PLAIN_SHARE_MAX))
}

/// The most that the size of a plain part can add to the helper's memory: 1 GiB.
const PLAIN_SHARE_MAX: usize = 1 << 30;

/// Held while a helper process runs, so that there is one at a time.
static HELPER: Mutex<()> = Mutex::new(());

/// `git-zippy preflate-recreate <cap>`: stdin is the plain length (8 bytes,
/// little endian), the plain bytes, then the corrections; stdout the stream.
pub fn helper_main(cap: usize) -> i32 {
    use std::io::{Read as _, Write as _};
    let mut input = Vec::new();
    util::best_effort(io::stdin().lock().read_to_end(&mut input));
    let split =
        input.split_first_chunk::<8>().and_then(|(n, rest)| rest.split_at_checked(to_usize(u64::from_le_bytes(*n))));
    let Some((plain, corrections)) = split else { return 2 };
    util::cap_allocations(cap.saturating_add(input.capacity()));
    match util::guard(|| recreate_one(plain, corrections).map_err(util::Error)) {
        Ok(out) => {
            let mut so = io::stdout().lock();
            i32::from(so.write_all(&out).and_then(|()| so.flush()).is_err())
        }
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

/// The same as `recreate_one`, in a child process whose memory has a limit.
#[expect(clippy::expect_used, reason = "The child was started with a pipe as its stdin")]
fn recreate_capped(plain: &[u8], corrections: &[u8]) -> result::Result<Vec<u8>, String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let _one = util::lock(&HELPER);
    let cap = helper_cap(plain.len());
    let exe = env::current_exe().map_err(|err| format!("cannot find this program to run the rebuild in: {err}"))?;
    let mut child = Command::new(exe)
        .args(["preflate-recreate", &cap.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot start the rebuild process: {err}"))?;
    let mut stdin = child.stdin.take().expect("stdin is a pipe");
    let out = thread::scope(|scope| {
        scope.spawn(move || {
            util::best_effort(stdin.write_all(&to_u64(plain.len()).to_le_bytes()));
            util::best_effort(stdin.write_all(plain));
            util::best_effort(stdin.write_all(corrections));
        });
        child.wait_with_output()
    })
    .map_err(|err| format!("the rebuild process failed: {err}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let said = stderr.trim();
    if out.status.code() == Some(1) && !said.is_empty() {
        return Err(said.to_owned());
    }
    // it says why it failed; only the end its allocator makes comes without a word
    Err(format!(
        "preflate could not recreate the stream: its {} bytes of corrections describe a stream that needs more than {} MiB to rebuild (ZIPPY_PREFLATE_MAX_MB raises the limit)",
        corrections.len(),
        cap >> 20
    ))
}

/// The original deflate stream for each (plain part, corrections) pair.
#[expect(clippy::indexing_slicing, reason = "`parallel` counts up to the length it is given")]
pub fn recreate(pairs: &[(&[u8], &[u8])]) -> Result<Vec<Vec<u8>>> {
    parallel(pairs.len(), |i| {
        // ZIPPY_DEBUG_FAIL=preflate-helper: the suite sends every rebuild through the helper
        let always = cfg!(feature = "fault-injection")
            && env::var("ZIPPY_DEBUG_FAIL").is_ok_and(|value| value == "preflate-helper");
        let (plain, corrections) = pairs[i];
        if corrections.len() > INLINE_MAX || always {
            recreate_capped(plain, corrections)
        } else {
            recreate_one(plain, corrections)
        }
    })
    .into_iter()
    .map(|result| result.map_err(Error))
    .collect()
}

#[cfg(test)]
mod tests;
