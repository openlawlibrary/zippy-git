//! A small LFS server over HTTP on this machine that wants a login.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;

use super::checks::lfs_path;

pub const USER: &str = "ana";
pub const PASSWORD: &str = "s3cret";

/// Serves the objects of a repository's LFS store to USER; anyone else is told
/// to log in.
pub struct LfsServer {
    pub url: String,
    /// The ids handed out.
    pub served: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    address: std::net::SocketAddr,
}

impl LfsServer {
    /// `git_dir` holds lfs/objects.
    pub fn new(git_dir: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("http://{address}/org/repo");
        let served = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped, base) = (served.clone(), stop.clone(), url.clone());
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let (seen, base, git_dir) = (seen.clone(), base.clone(), git_dir.clone());
                std::thread::spawn(move || answer(connection, &git_dir, &base, &seen));
            }
        });
        LfsServer { url, served, stop, address }
    }
}

impl Drop for LfsServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.address); // wakes the listener
    }
}

/// One request; the connection is closed after it.
fn answer(mut to: TcpStream, git_dir: &std::path::Path, base: &str, served: &Mutex<Vec<String>>) -> Option<()> {
    let mut from = BufReader::new(to.try_clone().ok()?);
    let mut line = String::new();
    from.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, path) = (words.next()?.to_string(), words.next()?.to_string());
    let (mut length, mut login) = (0, String::new());
    loop {
        let mut header = String::new();
        from.read_line(&mut header).ok()?;
        let Some((name, value)) = header.trim_end().split_once(": ") else { break };
        match name.to_lowercase().as_str() {
            "content-length" => length = value.parse().ok()?,
            "authorization" => login = value.to_string(),
            _ => {}
        }
    }
    let mut asked = vec![0; length];
    from.read_exact(&mut asked).ok()?;
    let asked = String::from_utf8_lossy(&asked).into_owned();

    let wanted = base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"));
    let (status, body) = if method == "GET" {
        let oid = path.rsplit('/').next()?.to_string();
        let data = std::fs::read(git_dir.join(lfs_path(&oid))).ok()?;
        served.lock().unwrap().push(oid);
        ("200 OK", data)
    } else if login != format!("Basic {wanted}") {
        ("401 Unauthorized\r\nLFS-Authenticate: Basic realm=\"lfs\"", b"{\"message\": \"login required\"}".to_vec())
    } else if !path.ends_with("/objects/batch") {
        ("404 Not Found", b"{\"message\": \"not here\"}".to_vec())
    } else {
        ("200 OK", batch(&asked, base).into_bytes())
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    to.write_all(head.as_bytes()).ok()?;
    to.write_all(&body).ok()?;
    // Close only after the client did: Windows can drop an answer that is still
    // on its way when the connection is closed.
    to.shutdown(Shutdown::Write).ok()?;
    to.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let _ = from.read_to_end(&mut Vec::new());
    Some(())
}

/// The answer to a batch request: where to download each object it names.
fn batch(asked: &str, base: &str) -> String {
    let value = |object: &str, key: &str| {
        let rest = object.split_once(&format!("\"{key}\":"))?.1.trim_start().trim_start_matches('"');
        Some(rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>())
    };
    let list = asked.split_once("\"objects\":").map_or("", |(_, l)| l);
    let objects: Vec<String> = list
        .split('{')
        .filter_map(|o| Some((value(o, "oid")?, value(o, "size")?)))
        .map(|(oid, size)| {
            format!(
                "{{\"oid\": \"{oid}\", \"size\": {size}, \"authenticated\": true, \
                 \"actions\": {{\"download\": {{\"href\": \"{base}/data/{oid}\"}}}}}}"
            )
        })
        .collect();
    format!("{{\"transfer\": \"basic\", \"objects\": [{}]}}", objects.join(", "))
}
