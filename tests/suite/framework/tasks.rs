//! What a user does, as git commands. Documents written here are recorded in
//! the scenario, so the checks know the exact bytes that went in.

use std::time::{Duration, SystemTime};

use super::documents::{Doc, Document, Spec};
use super::git::{Output, Repo, fields, sha256};
use super::scenario::{Client, Lfs, PATTERNS, Scenario};

pub struct PushResult {
    pub output: Output,
    /// Sent to the origin, the container's push included (LFS uploads not).
    pub bytes: u64,
}

impl std::ops::Deref for PushResult {
    type Target = Output;
    fn deref(&self) -> &Output {
        &self.output
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
    Ours,
    Theirs,
}

impl Client {
    // --- documents ---

    /// Track the usual document types, with images in LFS, and commit.
    #[track_caller]
    pub fn track(&self) {
        self.track_as(PATTERNS, Lfs::Images);
        self.commit("track documents");
    }

    /// `git zippy track`, staged as docs/how-to/track-documents.md says.
    #[track_caller]
    pub fn track_as(&self, patterns: &[&str], lfs: Lfs) {
        let lfs: &[&str] = if lfs == Lfs::Images { &["--lfs"] } else { &[] };
        self.cmd(&["zippy", "track"]).args(patterns).args(lfs).run().check();
        self.run(&["add", ".gitattributes", ".gitignore"]);
    }

    /// Write and stage documents: a preset name, a Document or bytes each.
    #[track_caller]
    pub fn add_documents<S: Into<Spec> + Clone>(&self, documents: &[(&str, S)]) {
        for (n, (path, spec)) in documents.iter().enumerate() {
            self.write(path, self.scenario.register(spec.clone().into().at(path, n as u64)));
        }
        let paths: Vec<&str> = documents.iter().map(|(p, _)| *p).collect();
        self.run(&[&["add", "--"], &paths[..]].concat());
    }

    /// One new document, staged. Returns its bytes.
    #[track_caller]
    pub fn add_document(&self, path: &str, spec: impl Into<Spec>) -> Vec<u8> {
        let data = self.scenario.register(spec.into().at(path, 0));
        self.write(path, &data);
        self.run(&["add", "--", path]);
        data
    }

    /// Replace a document in place and stage it.
    #[track_caller]
    pub fn put(&self, path: &str, new: Document) -> Document {
        let data = self.scenario.register(new.clone());
        self.write(path, &data);
        self.stage(path, &data);
        new
    }

    /// `git add` of a document just rewritten in place; the index then has to
    /// hold its pointer. A one-character edit can keep the size, and within
    /// the second of git's cached stat data `git add` may take the file as
    /// unchanged: git's own cache, not zippy's, so that is tried again with
    /// --renormalize, which ignores it.
    #[track_caller]
    pub fn stage(&self, path: &str, data: &[u8]) {
        let staged = || fields(&self.index_blob(path)).get("HASH").cloned();
        self.run(&["add", "--", path]);
        if staged().as_deref() == Some(&sha256(data)) {
            return;
        }
        eprintln!("{}:{path}: git add kept the previous pointer; again with --renormalize", self.name);
        self.run(&["add", "--renormalize", "--", path]);
        assert_eq!(staged(), Some(sha256(data)), "{}:{path}: the index holds another version", self.name);
    }

    /// A one-character edit, staged. No two edits in a scenario are equal.
    #[track_caller]
    pub fn edit(&self, path: &str) -> Document {
        let n = self.scenario.next_edit();
        self.put(path, self.document(path).made().edit_text(n))
    }

    #[track_caller]
    pub fn edit_and_commit(&self, path: &str, message: &str) -> Document {
        let new = self.edit(path);
        self.commit(message);
        new
    }

    #[track_caller]
    pub fn add_paragraph(&self, path: &str) -> Document {
        let n = self.scenario.next_edit() as u64;
        self.put(path, self.document(path).made().add_paragraph(10_000 + n))
    }

    #[track_caller]
    pub fn add_image(&self, path: &str, size: usize) -> Document {
        let n = self.scenario.next_edit() as u64;
        self.put(path, self.document(path).made().add_image(20_000 + n, size))
    }

    /// Is the document one an edit can change?
    pub fn editable(&self, path: &str) -> bool {
        matches!(self.document(path), Doc::Made(_))
    }

    // --- the remote ---

    /// Push the current branch; it has to succeed.
    #[track_caller]
    pub fn push(&self) -> PushResult {
        self.push_ref(&self.current_branch())
    }

    #[track_caller]
    pub fn push_ref(&self, what: &str) -> PushResult {
        let r = self.try_push(&[what]);
        assert!(r.ok(), "failed: {}", r.output);
        r
    }

    /// `git push -q OPTIONS origin REFS`, whatever the result: options start
    /// with a dash.
    #[track_caller]
    pub fn try_push(&self, args: &[&str]) -> PushResult {
        self.try_push_env(args, &[])
    }

    #[track_caller]
    pub fn try_push_env(&self, args: &[&str], env: &[(&str, &str)]) -> PushResult {
        let before = self.scenario.pushed_bytes();
        let (options, refs): (Vec<&str>, Vec<&str>) = args.iter().partition(|a| a.starts_with('-'));
        let output = self.cmd(&["push", "-q"]).args(&options).arg("origin").args(&refs).envs(env).run();
        PushResult { output, bytes: self.scenario.pushed_bytes() - before }
    }

    /// A push the test expects to fail.
    #[track_caller]
    pub fn push_rejected(&self, args: &[&str]) -> PushResult {
        let r = self.try_push(args);
        assert!(!r.ok(), "expected to fail: {}", r.output);
        r
    }

    /// `git fetch`; returns the bytes the origin sent.
    #[track_caller]
    pub fn fetch(&self) -> u64 {
        let before = self.scenario.fetched_bytes();
        self.run(&["fetch", "-q", "origin"]);
        self.scenario.fetched_bytes() - before
    }

    /// Fetch and merge. Returns whether there was a conflict.
    #[track_caller]
    pub fn pull(&self, on_conflict: Option<Side>) -> bool {
        self.fetch();
        let theirs = format!("origin/{}", self.current_branch());
        self.rev_parse(&theirs).is_some() && self.merge(&theirs, on_conflict)
    }

    /// The origin cannot be reached while `what` runs. The scripts that count
    /// bytes are taken out too: `tee | git receive-pack` would wait for ever.
    #[track_caller]
    pub fn offline<T>(&self, what: impl FnOnce() -> T) -> T {
        let url = self.git(&["remote", "get-url", "origin"]);
        let keys = ["remote.origin.receivepack", "remote.origin.uploadpack"];
        let scripts = keys.map(|k| self.try_run(&["config", "--get", k]).stdout().trim().to_string());
        self.set_origin_url(self.path.join("no-such-remote.git").to_str().unwrap());
        for (k, _) in keys.iter().zip(&scripts).filter(|(_, v)| !v.is_empty()) {
            self.run(&["config", "--unset", k]);
        }
        let result = what();
        self.set_origin_url(&url);
        for (k, v) in keys.iter().zip(&scripts).filter(|(_, v)| !v.is_empty()) {
            self.run(&["config", k, v]);
        }
        result
    }
}

impl Repo {
    #[track_caller]
    pub fn commit(&self, message: &str) -> String {
        self.run(&["commit", "-q", "-m", message]);
        self.head()
    }

    #[track_caller]
    pub fn amend(&self) -> String {
        self.run(&["commit", "-q", "--amend", "--no-edit"]);
        self.head()
    }

    #[track_caller]
    pub fn delete(&self, path: &str) {
        self.run(&["rm", "-q", "--", path]);
    }

    #[track_caller]
    pub fn rename(&self, old: &str, new: &str) {
        std::fs::create_dir_all(self.path.join(new).parent().unwrap()).unwrap();
        self.run(&["mv", "--", old, new]);
    }

    /// Give every document another time, so that git runs clean on it again.
    pub fn touch_documents(&self) {
        let later = SystemTime::now() + Duration::from_secs(5);
        for path in self.documents("HEAD") {
            set_time(&self.path.join(path), later);
        }
    }

    #[track_caller]
    pub fn create_branch(&self, name: &str) {
        self.run(&["checkout", "-q", "-b", name]);
    }

    #[track_caller]
    pub fn checkout(&self, rev: &str) {
        self.run(&["checkout", "-q", rev]);
    }

    #[track_caller]
    pub fn reset_hard(&self, rev: &str) {
        self.run(&["reset", "-q", "--hard", rev]);
    }

    #[track_caller]
    pub fn conflicts(&self) -> Vec<String> {
        self.git(&["diff", "--name-only", "--diff-filter=U"]).lines().map(String::from).collect()
    }

    /// Take one side of every conflict and commit.
    #[track_caller]
    pub fn resolve(&self, side: Side) -> Vec<String> {
        let paths = self.conflicts();
        let (stage, option) = match side {
            Side::Ours => ("2", "--ours"),
            Side::Theirs => ("3", "--theirs"),
        };
        for p in &paths {
            let unmerged = self.git(&["ls-files", "-u", "--", p]);
            if unmerged.lines().any(|l| l.split_whitespace().nth(2) == Some(stage)) {
                self.run(&["checkout", option, "--", p]);
                self.run(&["add", "--", p]);
            } else {
                self.delete(p); // that side deleted or renamed it
            }
        }
        self.run(&["commit", "-q", "--no-edit"]);
        paths
    }

    /// Merge; a conflict is resolved with one side, or fails the test.
    /// Returns whether there was one.
    #[track_caller]
    pub fn merge(&self, branch: &str, on_conflict: Option<Side>) -> bool {
        let out = self.try_run(&["merge", "-q", "--no-edit", branch]);
        if out.ok() {
            return false;
        }
        match on_conflict {
            Some(side) if !self.conflicts().is_empty() => self.resolve(side),
            _ => panic!("failed: {out}"),
        };
        true
    }

    /// Drop everything unreachable now.
    #[track_caller]
    pub fn gc_prune(&self) {
        self.run(&["reflog", "expire", "--expire=now", "--all"]);
        self.run(&["gc", "-q", "--prune=now"]);
    }

    #[track_caller]
    pub fn set_origin_url(&self, url: &str) {
        self.run(&["remote", "set-url", "origin", url]);
    }

    // --- what only a mistake or another tool would leave behind ---

    /// Put bytes in the index as they are: no filter runs. Returns the blob.
    #[track_caller]
    pub fn stage_blob(&self, path: &str, data: impl AsRef<[u8]>) -> String {
        self.stage_blob_as(path, data, "100644")
    }

    #[track_caller]
    pub fn stage_blob_as(&self, path: &str, data: impl AsRef<[u8]>, mode: &str) -> String {
        let oid = self.hash_object(data);
        self.run(&["update-index", "--add", "--cacheinfo", &format!("{mode},{oid},{path}")]);
        oid
    }

    /// Write a blob to the object store.
    #[track_caller]
    pub fn hash_object(&self, data: impl AsRef<[u8]>) -> String {
        let out = self.cmd(&["hash-object", "-w", "--no-filters", "--stdin"]).input(data).run().check();
        out.stdout().trim().to_string()
    }

    /// Commit bytes as the pointer at a path, without clean. The working tree
    /// is left alone.
    #[track_caller]
    pub fn commit_pointer(&self, path: &str, text: impl AsRef<[u8]>) -> String {
        self.stage_blob(path, text);
        self.commit("pointer as given")
    }

    /// A tree object from `git mktree` lines.
    #[track_caller]
    pub fn mktree(&self, lines: impl AsRef<[u8]>) -> String {
        self.cmd(&["mktree"]).input(lines).run().check().stdout().trim().to_string()
    }

    /// A hook on this repository (the origin, say).
    pub fn install_hook(&self, name: &str, script: &str) {
        let path = self.path.join(self.git(&["rev-parse", "--git-path", "hooks"])).join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
        make_executable(&path);
    }
}

pub fn make_executable(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let _ = path;
}

pub fn set_time(path: &std::path::Path, time: SystemTime) {
    std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
}

/// The pointer with header lines replaced (`("HASH", Some("00.."))`) or
/// dropped (None).
#[track_caller]
pub fn rewrite_pointer(text: &[u8], changes: &[(&str, Option<&str>)]) -> Vec<u8> {
    let text = String::from_utf8(text.to_vec()).unwrap();
    let mut used = Vec::new();
    let mut out = Vec::new();
    for line in text.split('\n') {
        let key = line.split(' ').next().unwrap();
        match changes.iter().find(|(k, _)| *k == key && !used.contains(k)) {
            Some((k, value)) => {
                used.push(*k);
                out.extend(value.map(|v| format!("{key} {v}")));
            }
            None => out.push(line.to_string()),
        }
    }
    assert_eq!(used.len(), changes.len(), "the pointer lacks some of these lines: {changes:?}");
    out.join("\n").into_bytes()
}

impl Scenario {
    /// A script that runs on the origin when somebody pushes.
    pub fn origin_hook(&self, name: &str, script: &str) {
        self.origin.install_hook(name, script);
    }
}
