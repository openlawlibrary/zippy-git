//! `git zippy env` and `git zippy profiles`: what this build and this
//! repository have.

use std::path::Path;

use super::{VERSION, repo_dir};
use crate::compression::{preflate, profiles, zlib};
use crate::document::pointer;
use crate::git;
use crate::integration::{setup, track};
use crate::storage::container;
use crate::text;

/// `git zippy env`: what is installed and how this repository is set up.
pub fn env() -> i32 {
    program();
    let Some(repo) = repo_dir() else {
        println!("(not inside a repository)");
        return 0;
    };
    attributes(&repo);
    hooks_and_remotes(&repo);
    refs(&repo);
    0
}

/// Versions, and the filter's configuration.
fn program() {
    println!("git-zippy {VERSION}   binary {}", setup::exe().display());
    println!(
        "pointers    writes {}, reads {}.0 and later",
        pointer::format_version(pointer::VERSION),
        pointer::OLDEST_MAJOR
    );
    println!("zlib        {} (built in)", zlib::zlib_version());
    println!("zlib-ng     {} (built in)", zlib::zlib_ng_version());
    println!("fallback    {} (built in)", preflate::version());
    let (_, lfs) = git::run(&["lfs", "version"], None);
    println!("git-lfs     {}", if lfs.trim().is_empty() { "MISSING" } else { lfs.trim() });
    for (name, scope) in [("global", "--global"), ("local", "--local")] {
        let (_, out) = git::run(&["config", scope, "--get-regexp", r"^(filter\.zippy\.|zippy\.)"], None);
        if !out.trim().is_empty() {
            println!("config {name}:");
            for line in out.trim().lines() {
                println!("  {line}");
            }
        }
    }
}

/// The tracked patterns, and what their lines lack.
fn attributes(repo: &Path) {
    let lines = track::zippy_lines(repo);
    if lines.is_empty() {
        println!("attributes  no filter=zippy pattern in .gitattributes (git zippy track \"*.docx\")");
    }
    for (pattern, line) in &lines {
        let bad = track::problems(line);
        if bad.is_empty() {
            println!("attributes  {pattern}: ok");
        } else {
            println!(
                "attributes  {pattern}: missing {} - fix with: git zippy track {}",
                bad.join(" "),
                text::command_word(pattern)
            );
        }
    }
}

/// Whether the hooks run zippy and a fetch brings the parts.
fn hooks_and_remotes(repo: &Path) {
    let folder = setup::hooks_dir(repo);
    for name in setup::HOOK_NAMES {
        let state = match &folder {
            Some(path) => setup::classify_hook(&path.join(name)).to_string(),
            None => "core.hooksPath is set".to_owned(),
        };
        println!("hook {name:<12} {state}");
    }
    let (_, remotes) = git::run(&["remote"], Some(repo));
    for remote in remotes.split_whitespace() {
        let (_, specs) = git::run(&["config", "--get-all", &format!("remote.{remote}.fetch")], Some(repo));
        let has = specs.split_whitespace().any(|spec| spec.contains(container::REF));
        println!("fetch {remote:<10} {}", if has { "container refspec present" } else { "container refspec MISSING" });
    }
}

/// How many parts trees each of zippy's refs holds.
fn refs(repo: &Path) {
    let (_, more) = git::run(&["for-each-ref", "--format=%(refname)", "refs/zippy-remotes/"], Some(repo));
    let mut names = vec![container::REF.to_owned(), container::LOCAL.to_owned(), container::STAGED.to_owned()];
    names.extend(more.split_whitespace().map(str::to_owned));
    for refname in names {
        // three levels only: what a remote listed is not walked into
        let state = match git2::Repository::open(repo).ok().and_then(|opened| {
            let commit = container::commit_at(&opened, &refname)?;
            Some(container::leaves(&opened, Some(&commit.tree().ok()?)).len())
        }) {
            Some(n) => format!("{n} parts tree(s)"),
            None => "absent".to_owned(),
        };
        println!("{refname:<36} {state}");
    }
}

/// `git zippy profiles`: the profiles clean tries, as a pointer writes them, with their names.
pub fn profiles() -> i32 {
    println!(
        "pointer format {} (reads {}.0 and later)",
        pointer::format_version(pointer::VERSION),
        pointer::OLDEST_MAJOR
    );
    println!("PROFILE / profile= is <engine>-<level>-<memLevel>-<windowBits>-<strategy>[+tune<a.b.c.d>][+sync|+full]");
    println!();
    for profile in profiles::table() {
        println!("{:<36} {}", profile.listed_spec, profile.name);
    }
    println!();
    println!("A pointer holds only the left column; the name is a label for people.");
    0
}
