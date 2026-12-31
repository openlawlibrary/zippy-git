//! `git zippy verify`: whether every pointer of a revision can be checked out.

use std::collections::HashSet;
use std::fmt;

use git2::{Oid, Repository, Tree};

use crate::pointer;
use crate::storage::container::LOCAL;
use crate::storage::container::local::{Published, staged_entries};
use crate::storage::container::scan::{PointerAt, UnreadableAt, documents_in, zippy_filtered};
use crate::storage::container::sync::{holds, remote_tips};
use crate::storage::container::tracking::tracking_ref;
use crate::storage::container::trees::{contains, exists, is_tree, tree_at};
use crate::text;
use crate::util::{ErrorKind, Result};

/// What verify says below its list when parts are missing on a remote.
const NOT_PUBLISHED_HELP: &str = "
NOT PUBLISHED: the commit is on a branch of the named remote, but that
remote's parts container (as last fetched or pushed here) lacks these parts;
this clone has them. Nobody who clones from that remote can check these
documents out. Likely causes: the branch was pushed without zippy's pre-push
hook ('git push --no-verify', hooks turned off with core.hooksPath, a tool
that does not run hooks), or the push of the container failed.
To fix it, run in this clone, for each remote named:
    git zippy sync <remote>
It publishes the parts of commits that are already on the remote. Then run
'git zippy verify' again. Other clones that failed to check these documents
out: 'git fetch', then 'git zippy checkout'.";

/// What verify says below its list when documents are stored whole.
const PLAIN_HELP: &str = "
PLAIN DOCUMENT: these files have filter=zippy, but the commit holds the
document itself (added where zippy was not installed, uploaded through a web
interface, or older than zippy in this repository). Nothing is wrong: they
check out as they are and stay that way until someone changes them; the
changed version is then stored unpacked like any other. To store them
unpacked now: git zippy convert [PATH...], then commit.";

/// What verify found out about the parts of one pointer.
enum State {
    /// Whoever can see the commit can check the document out.
    Good,
    /// So can this clone; the commit is not pushed yet.
    Unpushed,
    /// The parts tree is not in this repository.
    Missing,
    /// There is another object under its id.
    NotATree,
    /// This clone has the parts, but the named remotes lack them.
    NotPublished(Vec<String>),
    /// No container holds the tree: `git gc` may remove it.
    NotHeld,
}

/// A remote that has the commit on a branch, and its container as this clone knows it.
type RemoteWithCommit<'repo> = (String, Option<Tree<'repo>>);

/// Where the parts of a revision's documents may be.
struct Places<'repo> {
    /// the repository
    repo: &'repo Repository,
    /// the containers of what is published
    published: Published<'repo>,
    /// refs/zippy/local
    local: Option<Tree<'repo>>,
    /// the parts trees of refs/zippy/staged
    staged: HashSet<Oid>,
    /// The remotes whose branches hold the commit: each must have the parts in
    /// its own container (as last fetched or pushed), not merely some remote.
    on_remotes: Vec<RemoteWithCommit<'repo>>,
}

impl<'repo> Places<'repo> {
    /// The places for the documents of `commit`.
    fn new(repo: &'repo Repository, commit: Oid) -> Result<Self> {
        let mut on_remotes = Vec::new();
        for name in repo.remotes()?.iter().flatten() {
            if remote_tips(repo, name)?.iter().any(|&tip| holds(repo, tip, commit)) {
                on_remotes.push((name.to_owned(), tree_at(repo, &tracking_ref(name))));
            }
        }
        Ok(Places {
            repo,
            published: Published::load(repo)?,
            local: tree_at(repo, LOCAL),
            staged: staged_entries(repo)?.into_values().collect(),
            on_remotes,
        })
    }

    /// How it is with the parts tree `tree`.
    fn state_of(&self, tree: Oid) -> State {
        if !exists(self.repo, tree) {
            return State::Missing;
        }
        if !is_tree(self.repo, tree) {
            return State::NotATree;
        }
        let kept_here = contains(self.local.as_ref(), tree) || self.staged.contains(&tree);
        let lacking = self.on_remotes.iter().filter(|(_, container)| !contains(container.as_ref(), tree));
        let lacking_names: Vec<String> = lacking.map(|(name, _)| name.clone()).collect();
        match (self.on_remotes.is_empty(), self.published.has(tree)) {
            (false, _) if lacking_names.is_empty() => State::Good,
            (true, true) => State::Good,
            (true, false) if kept_here => State::Unpushed,
            (false, published) if published || kept_here => State::NotPublished(lacking_names),
            _ => State::NotHeld,
        }
    }
}

/// Everything verify found at a revision.
pub struct Report {
    /// the revision, as the user gave it
    rev: String,
    /// the usable pointers and how it is with their parts
    documents: Vec<(PointerAt, State)>,
    /// the pointers nobody can use
    unreadable: Vec<UnreadableAt>,
    /// paths of documents that are stored as themselves
    plain: Vec<String>,
    /// how many files only look like pointers
    ignored: usize,
}

/// Checks that every pointer at `rev` has its parts tree, kept from gc.
pub fn verify(repo: &Repository, rev: &str) -> Result<Report> {
    let commit = repo.revparse_single(rev)?.peel_to_commit()?;
    let places = Places::new(repo, commit.id())?;
    let mut found = documents_in(repo, &commit.tree()?)?;
    // Text that starts like a pointer at a path zippy does not filter is the
    // project's own file (a test fixture, documentation), unless it works.
    let before = found.pointers.len() + found.unreadable.len();
    found.unreadable.retain(|bad| zippy_filtered(repo, &bad.path));
    found.pointers.retain(|pointer| is_tree(repo, pointer.tree) || zippy_filtered(repo, &pointer.path));
    let ignored = before - found.pointers.len() - found.unreadable.len();
    let documents = found
        .pointers
        .into_iter()
        .map(|pointer| {
            let state = places.state_of(pointer.tree);
            (pointer, state)
        })
        .collect();
    Ok(Report { rev: rev.to_owned(), documents, unreadable: found.unreadable, plain: found.plain, ignored })
}

impl Report {
    /// How many documents nobody, or not everybody, can check out.
    pub fn problems(&self) -> usize {
        let good = |state: &State| matches!(state, State::Good | State::Unpushed);
        self.unreadable.len() + self.documents.iter().filter(|(_, state)| !good(state)).count()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // a file name is the repository's text: one line each, control characters visible
        for bad in &self.unreadable {
            writeln!(f, "UNREADABLE POINTER  {}  {}", text::one_line(&bad.path), bad.why)?;
        }
        if self.unreadable.iter().any(|bad| bad.why.kind == ErrorKind::OtherFormat) {
            writeln!(f, "  {}", pointer::OTHER_FORMAT_HINT)?;
        }
        for path in &self.plain {
            writeln!(
                f,
                "PLAIN DOCUMENT  {}  (committed as the document itself; stored whole until it changes)",
                text::one_line(path)
            )?;
        }
        let (mut unpushed, mut not_published) = (0, 0);
        for (PointerAt { path, tree }, state) in &self.documents {
            let shown = text::one_line(path);
            match state {
                State::Good => {}
                State::Unpushed => unpushed += 1,
                State::Missing => writeln!(f, "MISSING OBJECT  {shown}  {tree}")?,
                State::NotATree => writeln!(f, "NOT A TREE  {shown}  {tree}")?,
                State::NotPublished(remotes) => {
                    not_published += 1;
                    writeln!(f, "NOT PUBLISHED  {shown}  {tree}  (not in the container of: {})", remotes.join(", "))?;
                }
                State::NotHeld => writeln!(f, "NOT IN CONTAINER  {shown}  {tree}")?,
            }
        }
        let (total, problems) = (self.documents.len() + self.unreadable.len(), self.problems());
        write!(f, "{total} pointer(s) at {}: {} ok", self.rev, total - problems)?;
        if unpushed > 0 {
            write!(f, ", {unpushed} not pushed yet ({LOCAL})")?;
        }
        write!(f, ", {problems} problem(s)")?;
        if !self.plain.is_empty() {
            write!(f, "; {} document(s) stored whole", self.plain.len())?;
        }
        if self.ignored > 0 {
            write!(f, "; {} file(s) that only look like pointers ignored (no filter=zippy)", self.ignored)?;
        }
        writeln!(f)?;
        if not_published > 0 {
            writeln!(f, "{NOT_PUBLISHED_HELP}")?;
        }
        if !self.plain.is_empty() {
            writeln!(f, "{PLAIN_HELP}")?;
        }
        Ok(())
    }
}
