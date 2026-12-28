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

This removes the configuration from `~/.gitconfig`. Run it inside a repository to also remove that repository's hooks and refspecs. It cannot reach other repositories: their hooks stay and fail every push once the binary is gone, so run `git zippy uninstall --local` in each first. Then delete the binary: `~/.local/bin/git-zippy` on Linux, or on Windows the folder `%LOCALAPPDATA%\Programs\zippy-git`, which you also remove from your `PATH`.

> **Caution:** Without zippy-git, repositories that track documents check out pointer files instead of documents, and `git status` may show them as modified. Uninstall only on machines that no longer work with those repositories.
