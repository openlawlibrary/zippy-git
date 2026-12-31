use std::{env, fs, process};

use super::local::staged_entries;
use super::publish::safe_remote;
use super::refs::signature;
use super::tracking::{hold, tracking_ref};
use super::trees::{merged, with_trees};
use super::*;
use crate::git::MODE_TREE;
use git2::{Oid, Repository};

#[test]
fn a_url_is_shown_without_its_login() {
    for (url, shown) in [
        ("https://ana:s3cret@git.example/r.git", "https://git.example/r.git"),
        ("https://git.example/a@b", "https://git.example/a@b"),
        ("origin", "origin"),
        ("git@git.example:r.git", "git@git.example:r.git"),
    ] {
        assert_eq!(safe_remote(url), shown);
    }
}

/// Two containers that share folders: only what is missing is added, and only
/// when this repository has it.
#[test]
fn containers_are_merged_by_what_is_missing() {
    let dir = env::temp_dir().join(format!("zippy-merge-{}", process::id()));
    let repo = Repository::init_bare(&dir).unwrap();
    let tree = |entries: &[(&str, Oid)]| {
        let mut builder = repo.treebuilder(None).unwrap();
        for (name, id) in entries {
            builder.insert(name, *id, MODE_TREE).unwrap();
        }
        builder.write().unwrap()
    };
    // parts trees that begin alike, so that their folders are shared
    let mut parts: Vec<Oid> = (0..2000).map(|i| tree(&[(&format!("p{i}"), tree(&[]))])).collect();
    parts.sort();
    let pair = parts
        .iter()
        .zip(&parts[1..])
        .position(|(one, two)| one.as_bytes()[0] == two.as_bytes()[0] && one.as_bytes()[1] != two.as_bytes()[1])
        .unwrap();
    let container = |names: &[Oid]| {
        let id = with_trees(&repo, None, names).unwrap().unwrap();
        repo.find_tree(id).unwrap()
    };
    let (one, both) = (container(&parts[pair..=pair]), container(&parts[pair..pair + 2]));
    assert_eq!(merged(&repo, Some(&one), &both).unwrap(), Some(both.id()));
    assert_eq!(merged(&repo, None, &both).unwrap(), Some(both.id()));
    assert_eq!(merged(&repo, Some(&both), &one).unwrap(), None);
    assert_eq!(merged(&repo, Some(&both), &both).unwrap(), None);
    // only trees are held
    let blob = repo.blob(b"text").unwrap();
    assert!(hold(&repo, &[blob]).unwrap_err().message.contains("is not a parts tree"));
    assert!(
        hold(&repo, &[Oid::from_str(&"1".repeat(40)).unwrap()])
            .unwrap_err()
            .message
            .contains("is not in this repository")
    );
    fs::remove_dir_all(&dir).unwrap();
}

/// A remote is a name, a URL or a path: each gets a ref name git accepts.
#[test]
fn every_remote_has_a_tracking_ref() {
    assert_eq!(tracking_ref("origin"), "refs/zippy-remotes/origin/parts");
    for remote in ["..", ".", "", "../a.git", "a..b", "x.lock", "https://git.example/r.git"] {
        let name = tracking_ref(remote);
        assert!(
            name.starts_with("refs/zippy-remotes/url-") && git2::Reference::is_valid_name(&name),
            "{remote}: {name}"
        );
    }
}

/// A name in refs/zippy/staged that is no object id is passed over.
#[test]
fn a_damaged_staged_ref_is_read() {
    let dir = env::temp_dir().join(format!("zippy-staged-{}", process::id()));
    let repo = Repository::init_bare(&dir).unwrap();
    let within = |name: &str, id: Oid| {
        let mut builder = repo.treebuilder(None).unwrap();
        builder.insert(name, id, MODE_TREE).unwrap();
        builder.write().unwrap()
    };
    let empty = repo.treebuilder(None).unwrap().write().unwrap();
    let root = repo.find_tree(within("ab", within("cd", within("x", empty)))).unwrap();
    let sig = signature(&repo).unwrap();
    repo.commit(Some(STAGED), &sig, &sig, "damaged", &root, &[]).unwrap();
    assert!(staged_entries(&repo).unwrap().is_empty());
    drop(root);
    fs::remove_dir_all(&dir).unwrap();
}
