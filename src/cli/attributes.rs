//! `git zippy track` and `git zippy untrack`: the patterns in .gitattributes.

use super::{needed_repo_dir, print_lines};
use crate::integration::track;
use crate::util::Result;

/// `git zippy track`: list the tracked patterns, or add some.
///
/// `lfs`: the extensions of the images that go to Git LFS.
pub fn track(patterns: &[String], lfs: Option<&[String]>) -> Result<i32> {
    let repo = needed_repo_dir()?;
    if patterns.is_empty() {
        list(&track::zippy_lines(&repo));
    } else {
        print_lines(&track::track(&repo, patterns, lfs.and_then(track::lfs_value).as_deref())?);
    }
    Ok(0)
}

/// Print the lines of .gitattributes that are zippy's, and what they lack.
fn list(tracked: &[(String, String)]) {
    if tracked.is_empty() {
        println!("Nothing is tracked by git zippy (.gitattributes)");
        return;
    }
    println!("Tracked by git zippy:");
    for (_, line) in tracked {
        let missing = track::problems(line);
        let note = if missing.is_empty() { String::new() } else { format!("    <- missing {}", missing.join(" ")) };
        println!("    {}{note}", line.trim());
    }
}

/// `git zippy untrack`: take patterns out of .gitattributes.
pub fn untrack(patterns: &[String]) -> Result<i32> {
    print_lines(&track::untrack(&needed_repo_dir()?, patterns)?);
    Ok(0)
}
