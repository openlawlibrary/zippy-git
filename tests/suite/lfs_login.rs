//! Images on an LFS server that wants a login, and a computer that has none.
//! Its login is separate from git's: a clone over SSH works, and only the
//! images are missing.
//!
//! - the git command finishes and the documents hold their pointer text;
//! - git-lfs is asked once, not once per image: the answer is the same;
//! - the report gives git-lfs's reason and how to sign in, and that works.

use crate::framework::documents::Spec;
use crate::framework::git::is_pointer;
use crate::framework::lfs_server::{LfsServer, PASSWORD, USER};
use crate::framework::scenario::quoted;
use crate::framework::tasks::make_executable;
use crate::framework::*;

const NO_LOGIN: &str = "git-lfs has no login for the LFS server";

/// Six documents with three images each, a clone without images, and the LFS
/// server that has them.
struct Images {
    scenario: Scenario,
    publisher: Client,
    reader: Client,
    server: LfsServer,
    paths: Vec<String>,
}

fn images() -> Images {
    let paths: Vec<String> = (0..6).map(|i| format!("d{i}.docx")).collect();
    let doc = |i: u64| document("docx").text(3, i).images(3, 50_000, i);
    let documents = paths.iter().zip(0..).map(|(p, i)| (p.clone(), Spec::from(doc(i)))).collect();
    let (scenario, publisher) = pushed(Pushed { documents, ..Pushed::default() });
    let server = LfsServer::new(publisher.path.join(".git"));
    let reader = scenario.clone_with("reader", &["--no-checkout"], &[]);
    reader.run(&["config", "lfs.url", &server.url]);
    let store = format!("store --file={}", quoted(&scenario.dir.join("logins")));
    reader.run(&["config", "credential.helper", &store]);
    Images { scenario, publisher, reader, server, paths }
}

impl Images {
    /// As git's store helper writes it.
    fn save_login(&self) {
        let host = self.server.url.split('/').nth(2).unwrap();
        std::fs::write(self.scenario.dir.join("logins"), format!("http://{USER}:{PASSWORD}@{host}\n")).unwrap();
    }

    #[track_caller]
    fn all_restored(&self) {
        for path in &self.paths {
            assert!(self.reader.read(path) == self.publisher.read(path), "{path}");
        }
    }
}

/// One download is tried. The report names the reason and the server for each
/// document and gives the advice once. After signing in as advised, `git zippy
/// checkout` restores every document.
fn missing_login_is_asked_for_once_and_explained(jobs: &str) {
    let all = images();
    let (r, server) = (&all.reader, &all.server);
    let out = r.cmd(&["checkout", "main"]).env("ZIPPY_JOBS", jobs).run().check();
    checks::no_crash(&out);
    let said = out.stderr();
    // git-lfs writes one log file per failed smudge
    let failures = std::fs::read_dir(r.path.join(".git/lfs/logs")).map_or(0, Iterator::count);
    assert_eq!(failures, 1, "{said}");
    assert!(server.served.lock().unwrap().is_empty());
    for path in &all.paths {
        assert!(is_pointer(&r.read(path)));
        let line = format!("{path}: {NO_LOGIN} (Git credentials for {} not found)", server.url);
        assert!(said.contains(&line), "{line}\n{said}");
    }
    assert!(!said.contains("Downloading"), "{said}");
    assert_eq!(said.matches("git lfs fetch --all origin").count(), 1, "{said}");
    checks::status_clean(r);

    // as advised; the script stands in for the person who types the login
    let ask = all.scenario.dir.join("ask.sh");
    let script = format!("#!/bin/sh\ncase \"$1\" in Username*) echo {USER};; *) echo {PASSWORD};; esac\n");
    std::fs::write(&ask, script).unwrap();
    make_executable(&ask);
    let ask = ask.to_str().unwrap().replace('\\', "/");
    r.cmd(&["lfs", "fetch", "--all", "origin"]).env("GIT_ASKPASS", ask).run().check();
    let saved = std::fs::read_to_string(all.scenario.dir.join("logins")).unwrap();
    assert!(saved.contains(USER), "the login is kept for the next time");
    r.cmd(&["zippy", "checkout"]).env("ZIPPY_JOBS", jobs).run().check();
    all.all_restored();
}

cases! { missing_login_is_asked_for_once_and_explained: one_job => ("1"), eight_jobs => ("8") }

fn with_a_login_every_image_is_downloaded_once(jobs: &str) {
    let all = images();
    all.save_login();
    let out = all.reader.cmd(&["checkout", "main"]).env("ZIPPY_JOBS", jobs).run().check();
    assert!(!out.stderr().contains("could not be rebuilt"), "{out}");
    all.all_restored();
    let mut served = all.server.served.lock().unwrap().clone();
    let count = served.len();
    served.sort();
    served.dedup();
    assert!(count == 18 && served.len() == count, "{count} downloads of {} images", served.len());
}

cases! { with_a_login_every_image_is_downloaded_once: one_job => ("1"), eight_jobs => ("8") }

/// Only a missing login ends the downloads: an image the server cannot deliver
/// fails its document alone, with git-lfs's reason.
#[test]
fn another_failure_does_not_stop_the_other_documents() {
    let all = images();
    let r = &all.reader;
    all.save_login();
    r.run(&["checkout", "main"]);
    let oid = all.server.served.lock().unwrap()[0].clone();
    let stored = all.publisher.path.join(".git").join(checks::lfs_path(&oid));
    let size = std::fs::metadata(&stored).unwrap().len() as usize;
    env::remove_all(&r.path.join(".git/lfs/objects"));
    let _ = std::fs::remove_file(&stored); // git-lfs may have made it read-only
    std::fs::write(&stored, vec![b'x'; size]).unwrap();
    all.paths.iter().for_each(|p| r.remove(p));
    let said = r.run(&["checkout", "--", "."]).stderr();
    let failed: Vec<_> = all.paths.iter().filter(|p| r.read(p) != all.publisher.read(p)).collect();
    assert_eq!(failed.len(), 1, "{said}");
    assert!(said.contains(&format!("{}: git lfs smudge failed for {oid}: ", failed[0])), "{said}");
    assert!(!said.contains("Downloading") && !said.contains(NO_LOGIN), "{said}");
}
