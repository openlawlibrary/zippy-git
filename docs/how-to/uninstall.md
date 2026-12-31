# How to uninstall zippy-git

This guide shows you how to remove zippy-git from a machine or a repository.

## Remove it from one repository

From inside the repository:

```bash
git zippy uninstall --local
```

This removes the repository's filter configuration, zippy-git's hooks and the container fetch refspecs, and prints a line for each. Documents, pointers and `refs/zippy/parts` are kept. If the repository uses Git LFS, git-lfs's own hooks are put back (`git lfs update`).

If it says that `refs/zippy/local` or `refs/zippy/staged` still hold versions that were never pushed: they stay in the clone, and from now on nothing stops `git push --mirror` from publishing them. Delete them with `git update-ref -d <ref>` if you don't want that. The `transfer.hideRefs` setting that hides them from people fetching from this clone also stays (see [limitations](../explanation/limitations.md#a-working-clone-that-others-fetch-from)).

If the filter is also configured globally, the repository still uses it. To stop tracking documents in the repository for everyone, also remove the patterns:

```bash
git zippy untrack "*.docx"
git add .gitattributes
git commit -m "Stop storing documents with zippy-git"
```

## Remove it from the machine

```bash
git zippy uninstall
```

This removes the configuration from `~/.gitconfig`. Run it inside a repository to also remove that repository's hooks and refspecs. It cannot reach other repositories: their hooks stay, so run `git zippy uninstall --local` in each first. Then delete the binary: `~/.local/bin/git-zippy` on Linux, or on Windows the folder `%LOCALAPPDATA%\Programs\zippy-git`, which you also remove from your `PATH`.

## If a push says that git-zippy was not found

```
[zippy] not pushing: this repository stores documents with git-zippy, which was not found at
[zippy]     /home/ana/.local/bin/git-zippy
```

The binary is gone, but this repository's hooks are still there. A commit still works, with a one-line note; a push stops, because the parts of its documents would stay behind.

- To keep using zippy-git, [install it](install.md) again and run `git zippy install` in the repository.
- If you no longer use it, delete the two hooks:

  ```bash
  rm .git/hooks/pre-push .git/hooks/post-commit
  ```

  If the repository uses Git LFS, put git-lfs's own hooks back:

  ```bash
  git lfs update
  ```

  Only do this if you don't push commits that change documents: nobody could check those out.

> **Caution:** Without zippy-git, repositories that track documents check out pointer files instead of documents, and `git status` may show them as modified. Uninstall only on machines that no longer work with those repositories.
