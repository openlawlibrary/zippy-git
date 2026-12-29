//! Random sequences of what users do. Three users share one origin; each step
//! one of them edits, adds, renames or deletes a document, branches, switches,
//! amends, merges, rebases, cherry-picks, pulls, pushes, syncs or runs gc.
//! After every push the branch has to verify; at the end everyone pushes
//! everything, and every version of every document has to check out in a new
//! clone. A failure prints the seed and the steps.
//!
//!     ZIPPY_TEST_SEEDS=20 ZIPPY_TEST_STEPS=40 cargo suite random_operations

use std::sync::atomic::{AtomicU64, Ordering};

use crate::framework::env::setting;
use crate::framework::random::Random;
use crate::framework::tasks::Side;
use crate::framework::*;

const OPERATIONS: [(&str, usize); 15] = [
    ("edit", 5),
    ("grow", 1),
    ("add", 1),
    ("rename", 1),
    ("delete", 1),
    ("branch", 2),
    ("switch", 2),
    ("amend", 1),
    ("merge", 1),
    ("rebase", 1),
    ("cherry-pick", 1),
    ("pull", 2),
    ("push", 3),
    ("sync", 1),
    ("gc", 1),
];

fn unpushed(user: &Client) -> bool {
    user.git(&["branch", "-r", "--contains", "HEAD"]).is_empty()
}

fn a_side(random: &mut Random) -> Side {
    *random.choice(&[Side::Ours, Side::Theirs])
}

fn push(user: &Client, random: &mut Random) -> String {
    let branch = user.current_branch();
    let first = user.try_push(&[&branch]).ok();
    if !first {
        user.pull(Some(a_side(random)));
        user.push();
    }
    checks::verify(user, &[&branch]);
    if first { "pushed" } else { "rejected, pulled, pushed" }.into()
}

fn step(user: &Client, operation: &str, random: &mut Random, step: u64) -> String {
    let documents: Vec<String> = user.documents("HEAD").into_iter().filter(|p| user.editable(p)).collect();
    let current = user.current_branch();
    let others: Vec<String> = user.branches().into_iter().filter(|b| *b != current).collect();
    let document = |random: &mut Random| random.choice(&documents).clone();
    match operation {
        "edit" if !documents.is_empty() => {
            let path = document(random);
            user.edit_and_commit(&path, &format!("{} edits {path}", user.name));
            path
        }
        "grow" if !documents.is_empty() => {
            let path = document(random);
            if random.chance(30) {
                user.add_image(&path, 50_000);
            } else {
                user.add_paragraph(&path);
            }
            user.commit(&format!("grow {path}"));
            path
        }
        "add" | "edit" | "grow" => {
            let path = format!("{}/doc-{step}.{}", user.name, random.choice(&["docx", "docx", "odt", "epub"]));
            let preset = *random.choice(&["small", "text", "with_image"]);
            user.add_document(&path, documents::Spec::from(preset).at(&path, step));
            user.commit(&format!("add {path}"));
            path
        }
        "rename" if !documents.is_empty() => {
            let old = document(random);
            let new = format!("renamed/{step}-{}", old.rsplit('/').next().unwrap());
            user.rename(&old, &new);
            user.commit(&format!("rename {old}"));
            format!("{old} -> {new}")
        }
        "delete" if documents.len() > 1 => {
            let path = document(random);
            user.delete(&path);
            user.commit(&format!("delete {path}"));
            path
        }
        "branch" => {
            let name = format!("{}-b{step}", user.name);
            user.create_branch(&name);
            name
        }
        "switch" => {
            let remote = checks::remote_branches(user);
            let mut names: Vec<String> = remote.iter().map(|b| b.split_once('/').unwrap().1.to_string()).collect();
            names.extend(user.branches());
            names.sort();
            names.dedup();
            let name = random.choice(&names).clone();
            user.checkout(&name);
            name
        }
        "amend" if !documents.is_empty() && unpushed(user) => {
            let path = document(random);
            user.edit(&path);
            user.amend();
            path
        }
        "merge" if !others.is_empty() => {
            let other = random.choice(&others);
            let conflict = user.merge(other, Some(a_side(random)));
            format!("{other}{}", if conflict { " (conflict resolved)" } else { "" })
        }
        "cherry-pick" if !others.is_empty() => {
            let other = random.choice(&others);
            if user.succeeds(&["merge-base", "--is-ancestor", other, "HEAD"]) {
                return format!("skipped ({other} already in)");
            }
            if !user.try_run(&["cherry-pick", other]).ok() {
                user.try_run(&["cherry-pick", "--abort"]); // a conflict, or nothing left to pick
                return format!("{other}: aborted");
            }
            other.clone()
        }
        // never rewrite what others have
        "rebase" if !others.is_empty() && unpushed(user) => {
            let other = random.choice(&others);
            if !user.try_run(&["rebase", "-q", other]).ok() {
                user.try_run(&["rebase", "--abort"]);
                return format!("onto {other}: aborted (conflict)");
            }
            format!("onto {other}")
        }
        "pull" => if user.pull(Some(a_side(random))) { "conflict resolved" } else { "ok" }.into(),
        "push" => push(user, random),
        "sync" => {
            user.run(&["zippy", "sync"]);
            "ok".into()
        }
        "gc" => {
            user.gc_prune();
            "ok".into()
        }
        _ => "skipped".into(),
    }
}

/// Prints the steps when the test fails.
struct Log(u64, Vec<String>);

impl Log {
    fn done(&mut self, what: &str) {
        self.1.last_mut().unwrap().push_str(what);
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("seed {}, steps:\n{}", self.0, self.1.join("\n"));
        }
    }
}

fn run(seed: u64) {
    let mut random = Random::new(seed);
    let (scenario, publisher) = pushed(Pushed::docs(&[("a.docx", "with_image"), ("b.odt", "text")]));
    let users = [publisher, scenario.clone("bob"), scenario.clone("carol")];
    let weighted: Vec<&str> = OPERATIONS.iter().flat_map(|(o, n)| vec![*o; *n]).collect();
    let mut log = Log(seed, Vec::new());
    for n in 0..setting("ZIPPY_TEST_STEPS", 15) {
        let user = random.choice(&users);
        let operation = *random.choice(&weighted);
        log.1.push(format!("{n:3} {:<9} on {:<16} {operation:<11} ", user.name, user.current_branch()));
        let what = step(user, operation, &mut random, n);
        log.done(&what);
        checks::worktree(user);
    }
    for user in &users {
        for branch in user.branches() {
            user.checkout(&branch);
            log.1.push(format!("end {:<9} push {branch}: ", user.name));
            let what = push(user, &mut random);
            log.done(&what);
        }
        checks::worktree(user);
    }
    checks::fresh_clone(&scenario);
}

/// Three at a time.
#[test]
fn random_operations() {
    let first = setting("ZIPPY_TEST_FIRST_SEED", 0);
    let (next, end) = (AtomicU64::new(first), first + setting("ZIPPY_TEST_SEEDS", 3));
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= end {
                        return;
                    }
                    run(seed);
                }
            });
        }
    });
}
