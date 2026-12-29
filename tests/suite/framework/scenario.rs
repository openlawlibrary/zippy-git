//! A test's world: one bare origin (the "server") and the clients that clone it.
//!
//!     <test folder>/origin/repo.git   the remote, reached over file://
//!     <test folder>/client/<name>/    one clone per user
//!     <test folder>/push.log          every byte any client pushed
//!     <test folder>/fetch.log         every byte the origin sent (clones not counted)
//!
//!     <test folder>/gitconfig         the users' global git configuration
//!
//! Every document a test writes is recorded by its sha256, so the checks
//! compare a checkout with the bytes that went in, not only with the pointer's
//! HASH. Git LFS uses its own file transfer: objects land in the origin's
//! lfs/objects, and no server is needed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::documents::{Doc, Spec};
use super::env::{ENV, TestDir};
use super::git::{Repo, sha256};

pub struct World {
    pub origin: Repo,
    pub url: String,
    known: Mutex<HashMap<String, Doc>>,
    edits: AtomicUsize,
    pub dir: TestDir,
}

#[derive(Clone)]
pub struct Scenario(Arc<World>);

impl std::ops::Deref for Scenario {
    type Target = World;
    fn deref(&self) -> &World {
        &self.0
    }
}

/// A user's clone. Everything a Repo can do, and the user's actions (tasks.rs).
#[derive(Clone)]
pub struct Client {
    repo: Repo,
    pub scenario: Scenario,
}

impl std::ops::Deref for Client {
    type Target = Repo;
    fn deref(&self) -> &Repo {
        &self.repo
    }
}

impl Client {
    /// The test's own object for the document now in the working tree.
    #[track_caller]
    pub fn document(&self, path: &str) -> Doc {
        let data = self.read(path);
        self.scenario.known(&sha256(&data)).unwrap_or_else(|| Doc::Raw(Arc::new(data)))
    }
}

/// For a command line that a shell reads.
pub fn quoted(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\\', "/").replace('\'', "'\\''"))
}

pub fn file_url(path: &Path) -> String {
    let p = path.to_str().unwrap().replace('\\', "/").replace('%', "%25").replace(' ', "%20");
    if p.starts_with('/') { format!("file://{p}") } else { format!("file:///{p}") }
}

fn size(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

impl Scenario {
    /// An empty origin.
    pub fn new() -> Self {
        let dir = TestDir::new();
        let path = dir.join("origin").join("repo.git");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::create_dir(dir.join("client")).unwrap();
        let mut origin = Repo::new(path);
        origin.name = "origin".into();
        // of its own: a test may install or uninstall
        std::fs::copy(ENV.home.join(".gitconfig"), dir.join("gitconfig")).unwrap();
        origin.set_env("GIT_CONFIG_GLOBAL", dir.join("gitconfig"));
        origin.run(&["init", "-q", "--bare"]);
        for (log, script, what) in [
            ("push.log", "receive-pack.sh", "tee -a LOG | git receive-pack \"$@\""),
            ("fetch.log", "upload-pack.sh", "git upload-pack \"$@\" | tee -a LOG"),
        ] {
            std::fs::write(dir.join(log), "").unwrap();
            let line = what.replace("LOG", &quoted(&dir.join(log)));
            std::fs::write(dir.join(script), format!("#!/bin/sh\n{line}\n")).unwrap();
        }
        let url = file_url(&origin.path);
        Scenario(Arc::new(World { origin, url, known: Mutex::default(), edits: AtomicUsize::new(0), dir }))
    }

    /// `git clone` of the origin into client/<name>.
    #[track_caller]
    pub fn clone(&self, name: &str) -> Client {
        self.clone_with(name, &[], &[])
    }

    /// The same with more arguments for `git clone`, and an environment.
    #[track_caller]
    pub fn clone_with(&self, name: &str, args: &[&str], env: &[(&str, &str)]) -> Client {
        self.clone_from(&self.url, name, args, env)
    }

    #[track_caller]
    pub fn clone_from(&self, url: &str, name: &str, args: &[&str], env: &[(&str, &str)]) -> Client {
        let folder = self.client_dir();
        self.at(&folder).cmd(&["clone", "-q"]).args(args).args(&[url, name]).envs(env).run().check();
        let client = self.client_at(folder.join(name));
        for (key, script) in [("receivepack", "receive-pack.sh"), ("uploadpack", "upload-pack.sh")] {
            let command = format!("sh {}", quoted(&self.dir.join(script)));
            client.run(&["config", &format!("remote.origin.{key}"), &command]);
        }
        client
    }

    /// A user working in a repository the test made some other way.
    pub fn client_at(&self, path: PathBuf) -> Client {
        Client { repo: self.at(path), scenario: Scenario(self.0.clone()) }
    }

    /// git run in some folder, with the scenario's configuration.
    pub fn at(&self, path: impl Into<PathBuf>) -> Repo {
        let mut repo = Repo::new(path);
        repo.extra = self.origin.extra.clone();
        repo
    }

    /// The global configuration of a computer without zippy, for
    /// `GIT_CONFIG_GLOBAL`.
    pub fn config_without_zippy(&self) -> String {
        let path = self.dir.join("no-zippy.gitconfig");
        std::fs::write(&path, "[user]\n\tname = Test\n\temail = test@example.invalid\n").unwrap();
        path.to_str().unwrap().into()
    }

    /// From now on git runs the filter once per document, not as one
    /// long-running process.
    pub fn single_filter(&self) {
        self.origin.run(&["config", "--global", "--unset", "filter.zippy.process"]);
    }

    /// A second, empty server repository; returns it and its URL.
    pub fn bare(&self, name: &str) -> (Repo, String) {
        let repo = self.at(self.dir.join(name));
        self.at(&*self.dir).run(&["init", "-q", "--bare", name]);
        let url = file_url(&repo.path);
        (repo, url)
    }

    pub fn client_dir(&self) -> PathBuf {
        self.dir.join("client")
    }

    /// A clone with a new name: what a new user (or CI) gets.
    #[track_caller]
    pub fn fresh_clone(&self) -> Client {
        self.fresh_clone_with(&[])
    }

    #[track_caller]
    pub fn fresh_clone_with(&self, args: &[&str]) -> Client {
        let name = (1..).map(|i| format!("fresh{i}")).find(|n| !self.client_dir().join(n).exists()).unwrap();
        self.clone_with(&name, args, &[])
    }

    // --- what the test knows ---

    /// Record a document; returns its bytes.
    pub fn register(&self, doc: impl Into<Doc>) -> Vec<u8> {
        let doc = doc.into();
        let data = doc.bytes();
        self.known.lock().unwrap().insert(sha256(&data), doc);
        data
    }

    pub fn known(&self, hash: &str) -> Option<Doc> {
        self.known.lock().unwrap().get(hash).cloned()
    }

    /// 1, 2, 3, ...: a different edit each time.
    pub fn next_edit(&self) -> usize {
        self.edits.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn pushed_bytes(&self) -> u64 {
        size(&self.dir.join("push.log"))
    }

    pub fn fetched_bytes(&self) -> u64 {
        size(&self.dir.join("fetch.log"))
    }
}

/// Which parts `git zippy track` sends to Git LFS.
#[derive(Clone, Copy, PartialEq)]
pub enum Lfs {
    No,
    /// `--lfs`: the usual image types.
    Images,
}

pub const PATTERNS: &[&str] = &["*.docx", "*.odt", "*.epub"];

/// An origin with documents a first user, the publisher, has pushed:
///
///     let (scenario, publisher) = pushed(Pushed { versions: 2, ..Pushed::docs(&[("a.docx", "with_image")]) });
pub struct Pushed {
    pub documents: Vec<(String, Spec)>,
    pub lfs: Lfs,
    pub patterns: &'static [&'static str],
    /// More versions, each with a one-character edit of every document.
    pub versions: usize,
    /// Also pushed, at main.
    pub branches: &'static [&'static str],
}

impl Default for Pushed {
    /// a.docx with an image, which goes to LFS.
    fn default() -> Self {
        Pushed::docs(&[("a.docx", "with_image")])
    }
}

impl Pushed {
    /// Documents by preset name; see `Spec`.
    pub fn docs(documents: &[(&str, &'static str)]) -> Self {
        Pushed {
            documents: documents.iter().map(|(p, s)| (p.to_string(), Spec::from(*s))).collect(),
            lfs: Lfs::Images,
            patterns: PATTERNS,
            versions: 0,
            branches: &[],
        }
    }

    pub fn doc(path: &str, spec: impl Into<Spec>) -> Self {
        Pushed { documents: vec![(path.into(), spec.into())], ..Pushed::docs(&[]) }
    }
}

#[track_caller]
pub fn pushed(what: Pushed) -> (Scenario, Client) {
    let scenario = Scenario::new();
    let publisher = scenario.clone("publisher");
    publisher.track_as(what.patterns, what.lfs);
    publisher.commit("track documents");
    let documents: Vec<(&str, Spec)> = what.documents.iter().map(|(p, s)| (p.as_str(), s.clone())).collect();
    publisher.add_documents(&documents);
    publisher.commit("add documents");
    for v in 0..what.versions {
        for (path, _) in &documents {
            if let Doc::Made(_) = publisher.document(path) {
                publisher.edit(path);
            }
        }
        publisher.commit(&format!("version {}", v + 2));
    }
    publisher.push();
    for branch in what.branches {
        publisher.run(&["branch", branch]);
        publisher.push_ref(branch);
    }
    (scenario, publisher)
}

impl From<super::documents::Document> for Doc {
    fn from(d: super::documents::Document) -> Self {
        Doc::Made(d)
    }
}

impl From<Vec<u8>> for Doc {
    fn from(b: Vec<u8>) -> Self {
        Doc::Raw(Arc::new(b))
    }
}
