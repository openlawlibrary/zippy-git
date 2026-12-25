//! The fallback compression (preflate_fallback.py), linked in: the Python
//! extension runs preflate-rs in a helper process; here it is a library
//! call, with the same configuration and the same version tag, so the
//! corrections are the same bytes and the pointers interchangeable.



use crate::util::{Error, Result};

pub const PREFLATE_VERSION: &str = "0.7.6";

const CONFIG: preflate_rs::PreflateConfig = preflate_rs::PreflateConfig {
    max_chain_length: 4096,
    plain_text_limit: usize::MAX,
    verify_compression: true,
};

/// 'preflate-rs/0.7.6': what pointers record in FALLBACK.
pub fn version() -> String {
    format!("preflate-rs/{PREFLATE_VERSION}")
}

/// The Python extension finds its helper through $ZIPPY_PREFLATE; pointing
/// it nowhere turns the fallback off (bench_versions' `no-helper` runs).
/// Here the library is always linked, so only that switch matters:
/// unset or empty → on; set → on only when it names an existing file.
pub fn is_available() -> bool {
    match std::env::var_os("ZIPPY_PREFLATE") {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => std::path::Path::new(&v).is_file(),
    }
}

/// preflate-rs takes about 30 microseconds per block, whatever the block
/// holds: a stream of millions of empty blocks is left to the residual tier.
const MAX_BLOCKS: usize = 1 << 16;

fn split_one(comp: &[u8]) -> std::result::Result<Vec<u8>, String> {
    if crate::zlib::more_blocks_than(comp, MAX_BLOCKS) {
        return Err(format!("the stream has more than {MAX_BLOCKS} blocks"));
    }
    let (res, _plain) = preflate_rs::preflate_whole_deflate_stream(comp, &CONFIG)
        .map_err(|e| format!("preflate could not model this stream: {e:?}"))?;
    if res.compressed_size != comp.len() {
        return Err(format!(
            "preflate modelled {} of {} bytes (trailing data after the deflate stream)",
            res.compressed_size,
            comp.len()
        ));
    }
    Ok(res.corrections)
}

fn recreate_one(plain: &[u8], corrections: &[u8]) -> std::result::Result<Vec<u8>, String> {
    preflate_rs::recreate_whole_deflate_stream(plain, corrections)
        .map_err(|e| format!("preflate could not recreate the stream: {e:?}"))
}

/// Runs job(0..n) on up to available_parallelism threads, results in order.
pub use crate::util::{parallel, parallel_n};

/// Corrections for each raw deflate stream: Ok(corrections) or Err(reason).
pub fn split(streams: &[&[u8]]) -> Vec<std::result::Result<Vec<u8>, String>> {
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
    let base = std::env::var("ZIPPY_PREFLATE_MAX_MB").ok().and_then(|v| v.parse::<usize>().ok()).filter(|&v| v > 0).unwrap_or(256);
    // the part's share has a ceiling of its own: a large plain part must not
    // buy a rebuild of any size
    base.saturating_mul(1 << 20).saturating_add(plain.saturating_mul(32).min(PLAIN_SHARE_MAX))
}

const PLAIN_SHARE_MAX: usize = 1 << 30;

static HELPER: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `git-zippy preflate-recreate <cap>`: stdin is the plain length (8 bytes,
/// little endian), the plain bytes, then the corrections; stdout the stream.
pub fn helper_main(cap: usize) -> i32 {
    use std::io::{Read, Write};
    let mut input = Vec::new();
    if std::io::stdin().lock().read_to_end(&mut input).is_err() || input.len() < 8 {
        return 2;
    }
    let n = u64::from_le_bytes(input[..8].try_into().unwrap()) as usize;
    if n > input.len() - 8 {
        return 2;
    }
    let (plain, corrections) = input[8..].split_at(n);
    crate::util::cap_allocations(cap.saturating_add(input.capacity()));
    match recreate_one(plain, corrections) {
        Ok(out) => {
            let mut so = std::io::stdout().lock();
            if so.write_all(&out).and_then(|_| so.flush()).is_ok() { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn recreate_capped(plain: &[u8], corrections: &[u8]) -> std::result::Result<Vec<u8>, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let _one = HELPER.lock().unwrap_or_else(|e| e.into_inner());
    let cap = helper_cap(plain.len());
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program to run the rebuild in: {e}"))?;
    let mut child = Command::new(exe)
        .args(["preflate-recreate", &cap.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start the rebuild process: {e}"))?;
    let mut stdin = child.stdin.take().unwrap();
    let out = std::thread::scope(|s| {
        s.spawn(move || {
            let _ = stdin.write_all(&(plain.len() as u64).to_le_bytes());
            let _ = stdin.write_all(plain);
            let _ = stdin.write_all(corrections);
        });
        child.wait_with_output()
    })
    .map_err(|e| format!("the rebuild process failed: {e}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = said.trim();
    if out.status.code() == Some(1) && !said.is_empty() {
        return Err(said.to_string());
    }
    // The capped allocator aborts the child: no exit code on Unix (a
    // signal), 0xC0000409 / 3 on Windows. Anything else is another failure.
    let aborted = match out.status.code() {
        None => true,
        Some(c) => cfg!(windows) && (c == 3 || c as u32 == 0xC000_0409 || c as u32 == 0x4000_0015),
    };
    if !aborted {
        return Err(format!("the rebuild process ended with {} {}", out.status, crate::util::q(said.lines().last().unwrap_or(""))));
    }
    Err(format!(
        "preflate could not recreate the stream: its {} bytes of corrections describe a stream that needs more than {} MiB to rebuild (ZIPPY_PREFLATE_MAX_MB raises the limit)",
        corrections.len(),
        cap >> 20
    ))
}

/// The original deflate stream for each (plain part, corrections) pair.
pub fn recreate(pairs: &[(&[u8], &[u8])]) -> Result<Vec<Vec<u8>>> {
    parallel(pairs.len(), |i| {
        // ZIPPY_DEBUG_FAIL=preflate-helper: the suite sends every rebuild through the helper
        let always = cfg!(feature = "fault-injection") && std::env::var("ZIPPY_DEBUG_FAIL").is_ok_and(|v| v == "preflate-helper");
        if pairs[i].1.len() > INLINE_MAX || always {
            recreate_capped(pairs[i].0, pairs[i].1)
        } else {
            recreate_one(pairs[i].0, pairs[i].1)
        }
    })
        .into_iter()
        .map(|r| r.map_err(Error))
        .collect()
}
