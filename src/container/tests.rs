use super::*;

#[test]
fn sha1_matches_known_digests() {
    assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    let long = vec![b'a'; 1000];
    assert_eq!(sha1_hex(&long), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
}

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
    let dir = std::env::temp_dir().join(format!("zippy-merge-{}", std::process::id()));
    let repo = Repository::init_bare(&dir).unwrap();
    let tree = |entries: &[(&str, Oid)]| {
        let mut b = repo.treebuilder(None).unwrap();
        entries.iter().for_each(|(name, id)| drop(b.insert(name, *id, MODE_TREE).unwrap()));
        b.write().unwrap()
    };
    // parts trees that begin alike, so that their folders are shared
    let mut parts: Vec<String> = (0..2000).map(|i| tree(&[(&format!("p{i}"), tree(&[]))]).to_string()).collect();
    parts.sort();
    let pair = parts.windows(2).position(|w| w[0][..2] == w[1][..2] && w[0][2..4] != w[1][2..4]).unwrap();
    let container = |names: &[String]| {
        let id = with_trees(&repo, None, names).unwrap().unwrap();
        repo.find_tree(id).unwrap()
    };
    let (one, both) = (container(&parts[pair..=pair]), container(&parts[pair..pair + 2]));
    assert_eq!(merged(&repo, Some(&one), &both).unwrap(), Some(both.id()));
    assert_eq!(merged(&repo, None, &both).unwrap(), Some(both.id()));
    assert_eq!(merged(&repo, Some(&both), &one).unwrap(), None);
    assert_eq!(merged(&repo, Some(&both), &both).unwrap(), None);
    // only trees are held
    let blob = repo.blob(b"text").unwrap().to_string();
    assert!(hold(&repo, &[blob]).unwrap_err().0.contains("is not a parts tree"));
    assert!(hold(&repo, &["1".repeat(40)]).unwrap_err().0.contains("is not in this repository"));
    std::fs::remove_dir_all(&dir).unwrap();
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
