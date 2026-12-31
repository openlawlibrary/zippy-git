//! `git zippy checkout` and `git zippy convert`: the documents in the working tree.

use std::collections::BTreeMap;
use std::env;
use std::path::Path;
use std::process::Command;

use super::needed_repo_dir;
use crate::document::clean;
use crate::git;
use crate::integration::checkout;
use crate::text;
use crate::util::{Error, Result};

/// `git zippy checkout`: rebuild documents that still hold pointer text.
pub fn checkout(paths: &[String]) -> Result<i32> {
    let repo = needed_repo_dir()?;
    if git::run(&["config", "filter.zippy.process"], None).1.trim().is_empty()
        && git::run(&["config", "filter.zippy.smudge"], None).1.trim().is_empty()
    {
        return Err(Error::new("the zippy filter is not configured; run 'git zippy install'".into()));
    }
    let cwd = env::current_dir().ok();
    let found = checkout::pointer_files(&repo, paths, cwd.as_deref())?;
    if found.is_empty() {
        if !paths.is_empty() {
            let mut args = vec!["ls-files", "--"];
            args.extend(paths.iter().map(String::as_str));
            if git::run(&args, None).1.trim().is_empty() {
                return Err(Error::new("no tracked file matches the path(s) given".into()));
            }
        }
        println!("no pointer files to restore");
        return Ok(0);
    }
    let status = checkout::checkout(&repo, &found).unwrap_or(1);
    let left = checkout::pointer_files(&repo, &found, None).unwrap_or_default();
    let restored = found.iter().filter(|path| !left.contains(path) && repo.join(path).exists()).count();
    println!("restored {restored} of {} document(s)", found.len());
    Ok(if status == 0 && restored < found.len() { 1 } else { status })
}

/// `git zippy convert`: documents committed as themselves (no zippy on that
/// machine) are left alone by clean while unchanged; this stages them as
/// pointers.
pub fn convert(paths: &[String]) -> Result<i32> {
    let repo = needed_repo_dir()?;
    // Only files with filter=zippy: --renormalize on anything else would
    // also re-apply line-ending rules to files this command has no business with.
    let cwd = env::current_dir().unwrap_or_else(|_| repo.clone());
    let mut args = vec!["ls-files", "-z", "--full-name", "--"];
    if paths.is_empty() {
        args.push(":/");
    } else {
        args.extend(paths.iter().map(String::as_str));
    }
    let tracked = checkout::with_zippy_filter(&repo, &git::output(&args, &cwd, None)?)?;
    let before = staged_documents(&repo);
    for chunk in tracked.chunks(100) {
        let mut command = Command::new("git");
        command.args(["--literal-pathspecs", "add", "--renormalize", "--"]).args(chunk).current_dir(&repo);
        command.env(clean::CONVERT_ENV, "1");
        // git has said why
        let code = command.status()?.code().unwrap_or(1);
        if code != 0 {
            return Ok(code);
        }
    }
    let after = staged_documents(&repo);
    let mut n = 0;
    for (path, oid) in &after {
        if before.get(path).is_some_and(|old| old != oid) {
            println!("converted  {}", text::one_line(path));
            n += 1;
        }
    }
    if n == 0 {
        println!("nothing to convert: every tracked document here is already stored unpacked");
    } else {
        println!("{n} document(s) staged as pointers; commit them (git commit)");
    }
    Ok(0)
}

/// path -> blob id of every index entry.
fn staged_documents(repo: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let (_, listed) = git::run(&["ls-files", "-s", "-z"], Some(repo));
    for rec in listed.split('\0') {
        if let Some((meta, path)) = rec.split_once('\t') {
            let mut fields = meta.split(' ').skip(1);
            if let (Some(oid), Some("0")) = (fields.next(), fields.next()) {
                out.insert(path.to_owned(), oid.to_owned());
            }
        }
    }
    out
}
