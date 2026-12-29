# Commands

All commands run as `git zippy <command>`. The `git-zippy` binary must be on `PATH`. The same binary is the filter (`clean`, `smudge`, `filter-process`) and what the hooks call.

| Command | Purpose |
|---|---|
| [`install`](#install) | Configure the filter for the machine or one repository |
| [`uninstall`](#uninstall) | Remove the configuration |
| [`track`](#track) | Add `.gitattributes` lines, or list them |
| [`untrack`](#untrack) | Remove `.gitattributes` lines |
| [`checkout`](#checkout) | Replace files that hold pointer text with their documents |
| [`env`](#env) | Show what is configured, found and missing |
| [`convert`](#convert) | Store documents committed without zippy-git unpacked |
| [`profiles`](#profiles) | List the compression profiles and the pointer format |
| [`verify`](#verify) | Check that every pointer has its parts tree |
| [`sync`](#sync) | Send a remote the parts it lacks for commits it already has |
| [`prune`](#prune) | Drop unpushed versions that nothing names any more |
| [`version`](#version) | Print the version |
| [`hook`](#hook) | Entry point for the git hooks |

`git zippy help` lists the commands, and `git zippy help <command>` or `git zippy <command> -h` prints what one takes. (`git zippy --help` looks for a manual page instead, as git does for every command; `git-zippy --help` works.)

| Exit status | When |
|---|---|
| 0 | It worked, or help was asked for. |
| 1 | It failed, or it needs a repository and was run outside one. |
| 2 | The command line is wrong: no command, an unknown one, an argument it does not take or one that is missing. The message says which. |

A path or pattern that starts with a hyphen goes after `--`: `git zippy checkout -- -draft.docx`.

## install

```
git zippy install [--local] [--force]
```

Writes the filter configuration, naming the binary that runs the command by its full path.

| Option | Effect |
|---|---|
| `--local` | Write to the current repository's config instead of `~/.gitconfig`. Fails with status 1 outside a repository. |
| `--force` | Inside a repository, rewrite its hooks even if they are not zippy-git's or git-lfs's. |

Writes these keys (see [Configuration](configuration.md#git-configuration)): `filter.zippy.clean`, `filter.zippy.smudge`, `filter.zippy.process`, `filter.zippy.required`. Removes a `zippy.python` left by the Python extension.

Prints `git zippy <version>: filter configured (<where>), binary <path>`.

Run inside a repository that tracks documents (its `.gitattributes` has a `filter=zippy` line), or with `--local`, it also sets that repository up immediately (hooks, fetch refspecs, hidden refs) and prints what it did. Otherwise each repository sets itself up on the first filter run.

In a repository that tracks documents, it also lists the files that still hold pointer text instead of a document (a clone made before zippy-git was installed) and suggests [`git zippy checkout`](#checkout).

Prints a note when `git-lfs` is not found.

## uninstall

```
git zippy uninstall [--local]
```

Removes the `filter.zippy` section from `~/.gitconfig`, or from the repository config with `--local`. Inside a repository, with or without `--local`, it also removes zippy-git's hooks (a hook that is not zippy-git's is left alone), the container fetch refspecs and the `zippy.*` keys, and prints one line for each. Documents, pointers and `refs/zippy/parts` are kept. So is `transfer.hideRefs`: the refs it hides stay too.

If the repository uses Git LFS (zippy-git replaced git-lfs's hooks at set-up, or `.gitattributes` has a `filter=lfs` line), it runs `git lfs update` so git-lfs's own hooks are back, and says so.

It can only reach the repository it runs in. Other repositories zippy-git set up keep their hooks, which go on publishing document parts at each push; run `git zippy uninstall --local` in each (a plain `uninstall` prints this note). The refs that hold versions never pushed (`refs/zippy/local`, `refs/zippy/staged`) stay, and uninstall names the ones that exist when it removed a hook: without the pre-push hook nothing stops `git push --mirror` from publishing them.

## track

```
git zippy track [PATTERN...] [--lfs | --lfs=EXT,EXT,... | --no-lfs]
```

For each pattern, adds or replaces one line in the repository's top-level `.gitattributes`:

```
PATTERN filter=zippy merge=binary -text [zippy-lfs=EXTS]
```

| Option | `zippy-lfs` value written |
|---|---|
| none, or `--no-lfs` | none: no parts go to LFS |
| `--lfs` | `jpg,jpeg,png` |
| `--lfs=gif,png` | the listed extensions, lowercased, leading dots removed |

- Spaces in a pattern are written as `[[:space:]]`; a leading `#` is escaped.
- Duplicate lines for the same pattern are collapsed into one. Attributes on such a line that are not zippy-git's (`diff=...`, `eol=...`) are kept; `filter`, `merge`, `text` and `zippy-lfs` are replaced. Other lines are left as they are.
- Adds the office lock-file patterns `~$*` and `.~lock.*#` to the top-level `.gitignore`, if they are not there.
- Refuses to read or change a `.gitattributes` or `.gitignore` that is a symbolic link or not a regular file (status 1).
- If files matching a pattern are already committed, says so and prints the [`git zippy convert`](#convert) command that stores them unpacked.

The last of these options on the command line counts.

Without patterns, lists every `filter=zippy` line and flags lines missing `merge=binary` or `-text`.

## untrack

```
git zippy untrack PATTERN...
```

Removes the `filter=zippy` line for each pattern from `.gitattributes`, and says `"PATTERN" was not tracked` for a pattern that has none. Committed documents are not changed.

## checkout

```
git zippy checkout [PATH...]
```

Replaces files that still hold pointer text with the documents they describe, like `git lfs checkout`. Use it after a checkout that reported documents it could not rebuild, once the cause is fixed, or in a clone made before zippy-git was installed.

It picks the files that `.gitattributes` gives `filter=zippy` and whose content is exactly the pointer in the index, deletes them and checks them out again, so the smudge filter rebuilds each one. Files you changed, including a pointer edited by hand, and your staged changes are left alone. Without paths it checks the whole repository; paths are relative to the current folder, as in git.

Before rebuilding, it fetches the remotes' parts containers when a parts tree is missing.

Prints `restored N of M document(s)`, or `no pointer files to restore`. Exit status 1 if a document could not be rebuilt (the filter prints why) or the zippy filter is not configured, when no tracked file matches a `PATH` given, and outside a repository.

## env

```
git zippy env
```

Prints, one item per line:

- zippy-git version and the path of the binary
- the pointer format it writes and the oldest it reads
- the versions of the built-in zlib and zlib-ng
- the built-in fallback (`preflate-rs/<version>`)
- `git-lfs` version, or `MISSING`
- zippy-git configuration in the global and local config

Inside a repository, also:

- each tracked pattern, `ok` or which attributes are missing
- the state of the `post-commit` and `pre-push` hooks: `zippy`, `lfs`, `foreign`, `missing`, or `core.hooksPath is set`
- for each remote, whether the container fetch refspec is present
- the number of parts trees in `refs/zippy/parts`, `refs/zippy/local`, `refs/zippy/staged` and each `refs/zippy-remotes/<remote>/parts`, or `absent`

Works outside a repository; exit status 0.

## convert

```
git zippy convert [PATH...]
```

Stages as pointers the tracked documents under `PATH` (default: the whole repository) that git holds as the documents themselves, and prints `converted  <path>` for each, then how many were staged, or `nothing to convert`. Files without `filter=zippy` and documents that are pointers already are not touched. Commit afterwards. See [How to store documents committed without zippy-git unpacked](../how-to/convert-documents-committed-without-zippy.md).

Without this command such a document stays as it is while unchanged and is stored unpacked at its first edit.

## profiles

```
git zippy profiles
```

Prints the pointer format this build writes and the oldest it reads, then one line per compression profile clean chooses from: the [profile text](pointer-format.md#profile-text) as a pointer holds it, and the profile's name. Works outside a repository.

## verify

```
git zippy verify [REV]
```

Checks every pointer in the tree of `REV` (default `HEAD`). For each problem it prints one line:

| Line | Meaning |
|---|---|
| `MISSING OBJECT  <path>  <tree>` | The parts tree is not in the object store. |
| `NOT A TREE  <path>  <oid>` | The pointer's `TREE` names an object that is not a tree. |
| `UNREADABLE POINTER  <path>  <reason>` | The file starts like a pointer but has no usable `TREE` line, is larger than 1 MiB, or names its profile instead of describing it (`pointer of another format`: written before format 1.0 was final; verify prints how to rewrite it). |
| `NOT IN CONTAINER  <path>  <tree>` | The tree exists, but neither the container, a remote's container, `refs/zippy/local` nor `refs/zippy/staged` holds it. |
| `NOT PUBLISHED  <path>  <tree>  (not in the container of: <remotes>)` | `REV` is on a branch of each named remote, but that remote's parts container lacks the tree: the branch was pushed there without the hooks (`git push --no-verify`, `core.hooksPath`). Each remote is judged by its own container, as last fetched or pushed. `verify` then prints the likely causes and the fix, `git zippy sync <remote>`. |
| `PLAIN DOCUMENT  <path>  (...)` | A note, not a problem: a tracked file committed as the document itself. See [`convert`](#convert). |
| `POINTER TEXT  <path>` | Only without `REV`: the working-tree file holds its pointer text instead of the document. A checkout could not rebuild it, or the clone was made before zippy-git was installed. Fix: [`git zippy checkout`](#checkout). |

A tree only in `refs/zippy/local` or `refs/zippy/staged` is fine while `REV` is on no remote branch: it is a version not pushed yet. Ends with `N pointer(s) at REV: X ok, Y problem(s)`, with `, Z not pushed yet (refs/zippy/local)` after the ok count when there are such trees.

Documents stored whole are counted at the end of the summary line (`; Z document(s) stored whole`) and do not change the exit status. Neither do files that start like a pointer at a path without `filter=zippy` and name no parts tree this repository has: they are the project's own files, counted as `; Z file(s) that only look like pointers ignored (no filter=zippy)`.

Exit status 0 when there are no problems, so CI can run `git zippy verify` after a checkout; 1 when there is a problem or a `POINTER TEXT` line, when `REV` is not a commit, and outside a repository. It works in a bare repository.

Which paths are tracked is read from the `.gitattributes` of the working tree, the index, then `HEAD`, not from `REV`'s.

A revision deeper than 512 folder levels, or with more than 5,000,000 files, is refused ("not verified", exit 1). A folder with nothing to report that appears again under another name is not read again.

## sync

```
git zippy sync [REMOTE]
```

Fetches `REMOTE`'s parts container (default `origin`), then sends it the parts trees it lacks for commits that are on `REMOTE`'s branches (pushed with `--no-verify`, by a tool that runs no hooks, or lost when the remote's container was replaced), wherever this clone holds them: `refs/zippy/local`, `refs/zippy/staged`, `refs/zippy/parts` or another remote's container. What is pushed is a commit on top of the remote's own container; parts of commits that are not on `REMOTE` stay in this clone. If the remote's container moves meanwhile, it is fetched and the push is built again, up to 3 attempts. Prints how many parts trees were added, or nothing when the remote lacks none. Exit status 1 when the remote's container cannot be read or pushed.

A branch or tag counts as "on `REMOTE`" only when two things agree: `REMOTE` lists it now (`git ls-remote` of the place pushes go to, so a `pushurl` or a changed URL is respected), and this clone has seen that commit on one of `REMOTE`'s branches (`refs/remotes/REMOTE/*`: fetched from it or pushed to it). A remote's own listing is not proof that it was sent a commit.

A ref that lacks parts but fails the second test is not repaired, and `sync` names it:

```
note: refs/tags/v1.0 on origin lacks document parts and was NOT repaired.
  Why: this clone has not seen that commit on a branch of origin, and a remote's own listing is not taken as proof.
  To repair it:
    1. git push origin release      (a branch that holds the commit; this sends its parts)
    2. git zippy sync origin      (checks again; this note is gone when it worked)
  Pushing refs/tags/v1.0 itself again does nothing: git skips a ref that is up to date.
```

When no local branch holds the commit, the steps start with `git branch zippy-repair <commit>`.

This is typically a tag pushed with `--no-verify` whose commit is on no branch of the remote. Pushing the tag again does nothing (git does not send a ref that is up to date); push a branch that holds the commit, as the note says.

## prune

```
git zippy prune
```

Drops from `refs/zippy/local` the parts trees that no branch, tag, remote branch, stash or reflog entry, in any worktree, names any more, and that no staged pointer names: versions amended or rebased away, and deleted branches, once git has expired their reflog entries. Prints `refs/zippy/local: N parts tree(s) dropped, M kept`. Dropped trees are removed by the next `git gc` (after `gc.pruneExpire`, two weeks by default).

## version

```
git zippy version
```

Prints `git-zippy <version>`. `git-zippy --version` and `-V` do the same.

## hook

```
git zippy hook post-commit
git zippy hook pre-push REMOTE URL
```

Called by the hooks zippy-git installs; not meant to be run by hand.

- `post-commit` adds the parts trees of the documents the commit changed to `refs/zippy/local`, then keeps in `refs/zippy/staged` only the versions not committed yet that the staging area or a stash still holds.
- `pre-push` reads the refs being pushed from standard input. It refuses the push (`not pushing: ...`) if it would send `refs/zippy/local`, `refs/zippy/staged` or a `refs/zippy-remotes/*` ref (`git push --mirror` from a working clone; push with `--all` and `--tags` instead), or if a pointer in the pushed commits, at a path with `filter=zippy`, has no usable `TREE` line or names a parts tree this repository doesn't have. Then it adds the parts trees of the pushed commits to the remote's container: it pushes a commit built on the container that remote has, holding those trees and nothing else of this clone (documents published only to another remote stay there). A push that brings no new document version sends no container. The trees are also kept in the clone's `refs/zippy/parts` and leave `refs/zippy/local`. If the container push fails, the hook fails, so git doesn't push the branch.
