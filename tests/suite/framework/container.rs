//! Git trees made by hand, and refs/zippy/parts: a tree that lists each parts
//! tree at ab/cd/<object id>.

use std::collections::BTreeSet;

use super::git::Repo;

pub const PARTS: &str = "refs/zippy/parts";
/// Where a clone keeps the origin's.
pub const TRACKING: &str = "refs/zippy-remotes/origin/parts";

/// The place of a parts tree in a container.
pub fn key(tree: &str) -> String {
    format!("{}/{}/{tree}", &tree[..2], &tree[2..4])
}

/// A line for `Repo::tree`.
pub fn tree_line(oid: &str, name: &str) -> String {
    format!("040000 tree {oid}\t{name}")
}

pub fn blob_line(oid: &str, name: &str) -> String {
    format!("100644 blob {oid}\t{name}")
}

impl Repo {
    /// A tree of `git ls-tree` lines, in any order.
    #[track_caller]
    pub fn tree(&self, lines: &[String]) -> String {
        let input: String = lines.iter().map(|l| format!("{l}\0")).collect();
        self.cmd(&["mktree", "--missing", "-z"]).input(input).run().check().stdout().trim().to_string()
    }

    #[track_caller]
    pub fn tree_lines(&self, tree: &str) -> Vec<String> {
        let out = self.run(&["ls-tree", "-z", tree]).out;
        String::from_utf8(out).unwrap().split('\0').filter(|l| !l.is_empty()).map(String::from).collect()
    }

    /// `tree` with a tree or blob at a path (a/b/c); the folders on the way are
    /// written anew.
    #[track_caller]
    pub fn tree_with(&self, tree: &str, path: &str, line: impl Fn(&str) -> String) -> String {
        let (name, rest) = path.split_once('/').unwrap_or((path, ""));
        let mut lines = if tree.is_empty() { Vec::new() } else { self.tree_lines(tree) };
        let at = lines.iter().position(|l| l.split_once('\t').unwrap().1 == name);
        let old = at.map(|i| lines.remove(i));
        lines.push(if rest.is_empty() {
            line(name)
        } else {
            let old = old.map_or(String::new(), |l| l.split(['\t', ' ']).nth(2).unwrap().to_string());
            tree_line(&self.tree_with(&old, rest, line), name)
        });
        self.tree(&lines)
    }

    /// A tree that lists one subtree `fan` times on each of `levels` levels,
    /// with a file at the end: few objects, very many paths.
    #[track_caller]
    pub fn repeating_tree(&self, file: &[u8], levels: usize, fan: usize) -> String {
        let mut tree = self.tree(&[blob_line(&self.hash_object(file), "f")]);
        for _ in 0..levels {
            tree = self.tree(&(0..fan).map(|i| tree_line(&tree, &format!("d{i:02}"))).collect::<Vec<_>>());
        }
        tree
    }

    /// The parts trees a container lists.
    pub fn listed(&self, container: &str) -> BTreeSet<String> {
        if !self.succeeds(&["rev-parse", "-q", "--verify", container]) {
            return BTreeSet::new();
        }
        let out = self.git(&["ls-tree", "-r", "-t", "--name-only", container]);
        out.lines().filter(|p| p.matches('/').count() == 2).map(|p| p[6..].to_string()).collect()
    }

    /// Make a tree the container, as a commit after the present one.
    #[track_caller]
    pub fn set_container(&self, tree: &str) -> String {
        let commit = self.git(&["commit-tree", tree, "-p", PARTS, "-m", "by hand"]);
        self.run(&["update-ref", PARTS, &commit]);
        commit
    }

    /// The parts trees of every document in every commit of a branch.
    pub fn trees_of(&self, branch: &str) -> BTreeSet<String> {
        self.commits(&[branch]).iter().flat_map(|c| super::checks::trees_at(self, c).into_values()).collect()
    }
}
