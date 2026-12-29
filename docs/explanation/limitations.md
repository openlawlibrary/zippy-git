# About known limitations

zippy-git is in beta. These are its known limitations, and the reasons behind them.

## Clones download every version of every document

The parts container is shared by all branches and holds every version, so the first fetch of it downloads all of them (LFS parts excepted). Shallow clones don't help, because the container's newest commit already references every tree. Partial clones don't work either: the library zippy-git uses to read parts can't fetch missing objects later.

Later fetches bring only what is new. The cost matters most for CI and for one-off checkouts of large repositories. Fetching parts trees one by one, on demand, is one option being considered.

## A committed document can't be removed from history yet

Rewriting branch history (for example with `git filter-repo`) doesn't remove a document's parts: they remain in the remote's container, which every clone fetches, and in the `refs/zippy/parts` of every clone that has fetched it. A `git zippy forget` command is planned. Until then, treat any document you commit as permanent.

## Every machine that adds documents needs zippy-git

A machine without zippy-git commits plain documents. Nothing breaks: such a document checks out as it is, shows as unmodified, and is stored unpacked the first time someone with zippy-git changes it; `git zippy verify` lists it as `PLAIN DOCUMENT`. But until then each version costs the whole document.

Machines should also run the same zippy-git version. The compressors and the profile table are part of the binary, so two versions can write different pointers for the same document.

Pointers written by builds from before format 1.0 was final (they name a profile, such as `PROFILE msword`) are not read; see [Pointers from before 1.0 was final](../reference/pointer-format.md#pointers-from-before-10-was-final).

## A working clone that others fetch from

Versions you staged or committed but never pushed are kept under `refs/zippy/staged` and `refs/zippy/local`. Set-up hides these two refs from anyone who fetches from your clone (`transfer.hideRefs`). That hides the ref names, not the objects: a fetch that asks for an object by its id can still get the parts, if your git server setting allows it, and a version whose push failed is listed in `refs/zippy/parts`, which is not hidden. If people who must not read your unpushed documents can fetch from your working clone, do not serve it to them; push to a shared repository instead.

## Clone before install needs a manual step

A repository cloned before zippy-git was installed contains pointers instead of documents. Each pointer says how to get the documents back; see [How to get documents out of a clone made before installing](../how-to/recover-clone-before-install.md).

## Large parts stay in git

Only parts listed in `zippy-lfs` go to LFS, matched by name. A huge XML part, such as a 170 MB `document.xml`, ends up as a git blob and can exceed the hosting service's file size limit. See [How to push a document with a part over the host's size limit](../how-to/push-large-parts.md).

## Performance

One filter process serves a whole git command. Adding a document costs more than checking it out, because clean has to work out how each part was compressed, and most when no profile fits and it has to search. A first `git add` of tens of thousands of documents takes minutes.

A checkout reads each document's parts and compresses them again, on up to 8 threads (`ZIPPY_JOBS`). That is slower than Git LFS, which keeps a finished copy of every document and only copies it: switching to a branch with 20,000 documents that the current branch doesn't have takes about half a minute on a laptop. Between branches that share most documents, git only asks for those that differ. If you often switch to a branch without the documents, give it a folder of its own with [`git worktree add`](https://git-scm.com/docs/git-worktree), and the documents stay in place.

LFS parts missing from the local store are fetched with one `git lfs smudge` process each. The first one runs alone: if git-lfs has no login for the server, the others are not started.

## Platforms and formats

- Supported: Linux (x86-64) and Windows (x86-64, built with MSVC). These are built and tested. macOS, ARM processors and the Windows GNU toolchain are untested: nobody has built them yet.
- Only SHA-1 repositories are supported (git's default object format).
- Partial clones (`--filter`) are not supported: documents keep their pointer text.
- `git push --mirror` from a working clone is refused, because it would publish the refs that hold unpushed versions. Push with `--all` and `--tags`. A mirror clone can be pushed with `--mirror`.
- Encrypted parts, and parts compressed with a method other than deflate (bzip2, LZMA and Deflate64, for example), are kept as their stored bytes: each version of such a part costs its whole size. The document's other parts are unpacked as usual.
- Empty (0-byte) files and other files that aren't zips are stored whole.
- Producers without a profile yet (for example Google Docs, Apple Pages and WPS/OnlyOffice exports) are handled by the fallback, at a small extra cost per part.
