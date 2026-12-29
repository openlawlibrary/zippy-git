use super::*;

/// How large a document is decides only when it is rebuilt: a tree that is too
/// deep, or lists too much, is not walked to its end.
#[test]
fn a_parts_tree_is_measured_within_limits() {
    let dir = std::env::temp_dir().join(format!("zippy-size-{}", std::process::id()));
    let repo = Repository::init_bare(&dir).unwrap();
    let odb = repo.odb().unwrap();
    let tree = |entries: &[(&str, git2::Oid, i32)]| {
        let mut b = repo.treebuilder(None).unwrap();
        entries.iter().for_each(|(name, id, mode)| drop(b.insert(name, *id, *mode).unwrap()));
        b.write().unwrap()
    };
    let (small, large) = (repo.blob(b"12345").unwrap(), repo.blob(&[0; 1000]).unwrap());
    let sub = tree(&[("s", small, 0o100644)]);
    let root = tree(&[("a", sub, 0o040000), ("b", sub, 0o040000), ("c", small, 0o100644), ("d", large, 0o100644)]);
    let size = |id, limit| parts_size(&repo, &odb, &repo.find_tree(id).unwrap(), limit).unwrap();
    assert_eq!((size(root, 1 << 20), size(root, 12)), (1015, 15));
    let few = |mut left: usize| {
        let root = repo.find_tree(root).unwrap();
        parts_size_at(&repo, &odb, &root, 1 << 20, 0, &mut left, &mut HashMap::new()).unwrap()
    };
    assert_eq!((few(0), few(2), few(3)), (0, 5, 1015));
    let mut deep = sub;
    for _ in 0..crate::util::MAX_NAME_DEPTH + 10 {
        deep = tree(&[("d", deep, 0o040000)]);
    }
    assert_eq!(size(deep, 1 << 20), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}
