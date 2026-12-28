# Configuration, environment variables and files

## Requirements

| Component | Version | Needed for |
|---|---|---|
| git | 2.11 or newer for the long-running filter; 2.25 or newer for `git zippy checkout` (`--pathspec-from-file`) | everything |
| `git-zippy` binary | built from the Rust source with Rust 1.89 or newer, a C compiler and CMake | everything |
| Git LFS | | `zippy-lfs` |

zlib, zlib-ng 2.2.5 and the fallback compressor (preflate-rs 0.7.6) are compiled into the binary, at fixed versions. No Python, shared zlib or helper program is needed. The binary is built and tested on Linux and on Windows (MSVC).

## Git configuration

`git zippy install` writes these keys, to `~/.gitconfig` or, with `--local`, to the repository. `<binary>` is the full path of the `git-zippy` that ran `install`:

| Key | Value |
|---|---|
| `filter.zippy.process` | `"<binary>" filter-process`: one filter process per git command (git 2.11+). Git prefers it to `clean` and `smudge`. |
| `filter.zippy.clean` | `"<binary>" clean %f`: one process per document, for older git |
| `filter.zippy.smudge` | `"<binary>" smudge %f` |
| `filter.zippy.required` | `true`: a filter failure fails the git command for that file |

Each repository gets these on its first filter run, or when `git zippy install` sets it up:

| Key | Value |
|---|---|
| `remote.<name>.fetch` | an added `+refs/zippy/parts:refs/zippy-remotes/<name>/parts` for each remote (also added for a new remote at its first push) |
| `transfer.hideRefs` | `refs/zippy/staged` and `refs/zippy/local`: someone who fetches from this clone is not shown the refs that hold versions never pushed. Not removed by `uninstall`. This hides the two ref names, not the objects: a server that allows fetching by object id, or a commit on a branch you serve, still gives out those parts. Do not serve a clone that holds unpushed documents to people who must not read them. |
| (not a key) `.git/info/exclude` | set-up adds the line `zippy_*.log`, so the filters' logs in the working tree are not offered to `git add`. Not removed by `uninstall`. |
| `zippy.setup` | the setup version (`6`); when the binary's differs, the repository is set up again on the next filter run, hooks included |
| `zippy.exe` | the binary the hooks were written for. When the binary runs from another path (an upgrade into a new folder), the hooks are rewritten on the next filter run. |
| `zippy.hooks` | `ok`, or `missing:<names>` when git does not run zippy's hooks here (`core.hooksPath`, a foreign hook). While missing, adding a new document version prints the lines to add to your hooks. |
| `zippy.replacedLfsHooks` | `true` when set-up replaced git-lfs's hooks; `uninstall` then restores them with `git lfs update`. |

## Environment variables

| Variable | Default | Effect |
|---|---|---|
| `ZIPPY_FULL_CLEAN` | unset | When set (not empty), clean always unpacks the document, instead of keeping the index's pointer for unchanged bytes or leaving a document committed as itself alone. |
| `ZIPPY_LOG` | unset (warnings and errors only) | `info` or `debug`: write detail to the log files. |
| `ZIPPY_VERIFY_CLEAN` | unset (on) | `0`: skip the rebuild check clean runs on every new pointer (rebuild from the stored parts, compare the sha256). With the check, a pointer that would not check out is replaced by one that stores the document whole. |
| `ZIPPY_GC_WAIT_MS` | `2000` | How long the hook waits before pushing the container again when git-lfs reported an object as missing that a running `git gc` had just packed (multiplied by the attempt number; 3 attempts). |
| `ZIPPY_MAX_UNPACKED_MB` | `1024` | The most plain bytes clean unpacks from one document. Entries past it are stored as their packed bytes (`opaque=1`), so the document still checks out byte for byte; it only stores less efficiently. A checkout reads at most 4 GiB of parts for one document, or this value if larger. |
| `ZIPPY_MAX_SEARCH_MB` | `128` | The most plain bytes of one document's parts that clean searches for the compressor that wrote them (parts no profile reproduces; the largest of 20,187 real documents needs 21 MB). Parts are taken largest first; one that no longer fits is not searched and is stored by the next tier (preflate corrections, or a residual), so the document still checks out byte for byte. It is part of what decides a pointer: set it the same on every machine that adds documents, or not at all. |
| `ZIPPY_PREFLATE_MAX_MB` | `256` | A part stored with preflate corrections larger than 1 KiB is rebuilt in a child process (`git-zippy preflate-recreate`, the same binary) that may allocate this much, plus 32 times the part's size (at most 1 GiB for that share). Past it the document keeps its pointer text and is reported. Raise it only for a document you trust that says it needs more. |
| `ZIPPY_PREFLATE` | unset | A switch kept from the Python extension, where it named the helper program. Unset, empty, or the path of an existing file: the built-in fallback is used. Any other value turns the fallback off: clean gives parts that need it a residual instead, and a pointer with a `FALLBACK` line does not check out. |
| `ZIPPY_THREADS` | number of CPUs | Threads for work inside one document: the search for a deduced compressor, preflate, and compressing the parts of a document of 256 KiB or more at checkout. `1`: serial. |
| `ZIPPY_JOBS` | number of CPUs, at most 8 | Threads that rebuild documents at checkout (git's delayed checkout). Each works serially inside its document. Documents with more than 64 MiB of parts are rebuilt one at a time. `1`: one document after another, with less memory. |
| `ZIPPY_DELAY_MIN` | `0` | Bytes of parts below which a document is never rebuilt in parallel. |
| `ZIPPY_DELAY_MEMORY` | `268435456` (256 MiB) | Bytes of finished parallel rebuilds kept in memory; past it they wait in `.git/zippy-delayed-<pid>/`. Also the most pointer text held for delayed documents (at least 64 MiB); past it documents are rebuilt at once. |
| `ZIPPY_CACHE` | unset (off) | `1`: clean keeps the result of the search for a deduced compressor per part in `.git/zippy/deduce/`, so an unchanged part of a new version is not searched again. Pointers do not depend on it. |
| `ZIPPY_DEDUCE` | unset (on) | `0`: clean skips the search for a deduced compressor; such parts go to the fallback. This changes the pointers clean writes. |
| `ZIPPY_STRICT` | unset (off) | `1`: libgit2 re-hashes every object it reads and checks that every object a new tree names exists. Off by default, as in git itself. |

Set internally, don't set them: `ZIPPY_PARTS_SYNC` (while the container is pushed, so the `pre-push` hook does not run again), `ZIPPY_FETCH_NOW` (by `git zippy checkout`), `ZIPPY_CONVERT_PLAIN` (by `git zippy convert`).

Values that are not numbers are ignored and the default is used. With git-lfs's `GIT_LFS_SKIP_SMUDGE` set, LFS parts that are not in the local store cannot be fetched, and the report says so.

## Refs

| Ref | Content |
|---|---|
| `refs/zippy/parts` | In a clone: its own hold on every parts tree it has published or seen in a remote's container, at `<2 hex>/<2 hex>/<tree id>`. It keeps those trees from `git gc` whatever a remote does to its container, and is never pushed as it is. On a remote: that remote's parts container, in the same layout. The `pre-push` hook adds to it the parts trees of the commits being pushed, and nothing else the clone holds. |
| `refs/zippy/local` | Parts trees of commits not pushed yet, in the same layout: one commit with no parent, replaced on every change. Never pushed or fetched. |
| `refs/zippy/staged` | Parts trees of versions cleaned but not committed yet (staged or stashed), at `<2 hex>/<2 hex>/<pointer blob id>`, each entry pointing at its parts tree. Written by clean, tidied by `post-commit`. Never pushed or fetched. |
| `refs/zippy-remotes/<remote>/parts` | A remote's container, as last fetched or pushed. What it lists is checked before it counts: an entry must be a tree stored under its own id. Its entries are copied into the clone's `refs/zippy/parts` whenever zippy runs, so a remote that replaces its container takes nothing away. A remote whose `pushurl` differs from its `url` has a second such ref, `refs/zippy-remotes/url-<hash>/parts`, for the place pushes go to. |

## Hooks

| Hook | Runs |
|---|---|
| `post-commit` | `git-zippy hook post-commit`, then git-lfs's `post-commit` if git-lfs is installed |
| `pre-push` | `git-zippy hook pre-push`, then git-lfs's `pre-push` |

Hooks call the binary by its absolute path, and git-lfs's hook only when `git-lfs` is on `PATH`. A hook written by something other than zippy-git or git-lfs is left alone, and set-up says what line to add to it (`install --force` overwrites it). When `core.hooksPath` is set, no hook is written, set-up says to add them there by hand, and `git zippy env` reports that instead of the hook state.

## Files

| Path | Content |
|---|---|
| `zippy_clean.log`, `zippy_smudge.log` | In the working tree. Warnings and errors, or more with `ZIPPY_LOG`. Created only when there is something to write. Not written when the repository tracks a file of that name (the lines would be part of the next commit). Written only to a regular file: if a commit put a symbolic link (or anything else) at the log's name, nothing is written and the filter says so once. Names from the repository are logged on one line, control characters as `\xNN`. |
| `.git/zippy/verified` | The pointers this clone has seen rebuild their document (20 bytes each). clean keeps the index's pointer for an unchanged document only when it is listed, or after rebuilding the document from it once. Safe to delete. |
| `.git/zippy/folded` | The remote containers already copied into `refs/zippy/parts`. Safe to delete. |
| `.git/zippy/fetched` | Single-file filters only (git older than 2.11, or no `filter.zippy.process`). Its time says when a container fetch last failed to bring a parts tree; for 5 seconds the next documents do not fetch again. `git zippy checkout` always fetches. Safe to delete. |
| `.git/zippy/deduce/` | Only with `ZIPPY_CACHE=1`: one small file per part searched. Safe to delete. |
| `.git/logs/refs/zippy-remotes/<remote>/parts` | An empty file made at set-up so that git logs the moves of that ref; zippy-git copies every container the ref has named into `refs/zippy/parts` and empties the file. Without it a container seen only between two plain `git fetch` runs would not be held. |
| `.git/lfs/objects/` (or under `lfs.storage`) | LFS parts, written there directly by clean. |
| `.git/zippy-delayed-<pid>/` | Temporary, only with `ZIPPY_JOBS` > 1 when finished rebuilds exceed `ZIPPY_DELAY_MEMORY`; removed when the filter exits. |

## Paths inside a parts tree

A parts tree holds the document's entries at their own names, plus reserved paths under `.zippy/`:

| Path | Content |
|---|---|
| `.zippy/residual/<entry name>` | The patch from a part's closest deduced model to its original stream (`residual=1`) |
| `.zippy/part/<n>[.ext]` | The plain bytes of entry `n` when its name can't be used (`part=<n>`) |
| `.zippy/opaque/<n>` | The stored bytes of entry `n` when it can't be unpacked (`opaque=1`) |
| `.zippy/layout` | The layout patch (`ARCHIVE layout=1`) |
| `.zippy/raw/<entry name>` | Read but no longer written: original compressed bytes (`raw=1`) |
| `.zippy/original` | The whole document, for `PROFILE original` |
