# zippy-git - handoff

A git extension that stores zip-based documents (.docx, .odt, .epub) **unpacked** in git and rebuilds them **byte for byte** at checkout.

- Names: the project, package and repository are `zippy-git`; the binary is `git-zippy`, because git finds the command `git zippy` by that file name. Every pointer starts with `ZIPPY-POINTER git-zippy document`; changing that text changes every pointer.
- Source: `github.com/openlawlibrary/zippy-git`, public. **Never commit** real documents or their pointers, names of private repositories, folders or documents, or security audit findings.
- Version 0.1.0, not released yet. Pointer format 1.0.
- `github.com/openlawlibrary/docx-git-extension-python` is the earlier implementation in Python: frozen, and its pointers are not read. The tests here were ported from its `tests/`.

This file is for whoever works on the code. What users need is in `docs/`; do not repeat it here.

## 1. Where things are

| To learn | Read |
|---|---|
| What it does and why | `docs/explanation/` |
| The pointer, line by line, and its version rules | `docs/reference/pointer-format.md` |
| Commands, settings, environment variables, refs | `docs/reference/` |
| What is tested, and how to write a test | `tests/README.md` |
| Which source file does what | `README.md`, "Layout", and the header of each file in `src/` |

`docs/` follows Diátaxis (diataxis.fr): tutorial, how-to, reference and explanation are kept apart.

## 2. Build and test

Needs Rust 1.89 or newer, a C compiler and CMake.

```bash
cargo build --release
cargo suite            # every test; one file: cargo suite branches::
cargo coverage         # the lines of src/ that no test runs; needs cargo-llvm-cov
cargo perf             # slower than origin/main? See tests/README.md, "Performance"
cargo downloads        # the download for this system, into dist/; cargo test-downloads installs from it
```

Before every commit, both without a complaint:

```bash
cargo fmt --all --check                    # layout: rustfmt.toml, lines up to 120
cargo clippy --workspace --all-targets --features fault-injection -- -D warnings
```

Run clippy on Windows too when code for Windows changed, and once without `--features fault-injection` when `debug_fail` did.

CI (`.github/workflows/ci.yml`) runs both, the suite on Linux and Windows, coverage, and `cargo perf` against the version before (reports only). Its Rust version is fixed there; raise it by hand. It also builds with the oldest version that `Cargo.toml` names (`rust-version`), so a newer library function fails there.

`packaging/` is a package of its own in the workspace, never published, so that what it needs stays out of the program. `.github/workflows/release.yml` turns a tag into a draft release (`docs/how-to/publish-a-release.md`).

All of clippy's rules are on. The few that are off for the whole program are listed in `src/main.rs`, each with its reason. Elsewhere:

- A warning that is wrong gets `#[expect(clippy::<rule>, reason = "...")]` on that one function. `expect` complains itself once it is no longer needed; `allow` does not.
- No `unwrap()`. `expect("...")` only where it cannot fail, and the text says why.
- Every `unsafe` block says in a `// SAFETY:` comment why it is sound.
- Every item has a doc comment, private ones too.
- Numbers change type through `src/num.rs`, not with `as`.

The test suite has the `pedantic` rules on; its exceptions are in `tests/suite/main.rs`.

The tests are described in `tests/README.md`. They run the finished program. Unit tests, for what git cannot reach, are in a `tests.rs` in the folder of their module, apart from the code so that coverage counts only the program.

- `cargo suite` builds with `--features fault-injection` into `target-test`, so that tests can make zippy fail on purpose. `git-zippy version` then says `(test build: fault injection)`. Never ship that one.
- On Windows run it with `ZIPPY_TEST_AUTOCRLF=true`, what Git for Windows sets; CI does. On Linux one test turns the setting on, so a second run is needed only when the handling of line ends changes. `ZIPPY_CORPUS=<folder>` adds your own documents, which stay outside the repository.
- Cover every change with a test, and see that test fail without the change.

Last full results (2026-12-31): Linux 606 passed, with `core.autocrlf` false and true; Windows 576, with true (30 tests need Linux); unit tests 98 on both. Coverage on Linux: 99% of lines; `tests/README.md` says which lines stay red.

## 3. Rules that must hold

- **Byte-identical checkout.** Smudge never writes a document whose SHA-256 differs from the pointer's `HASH`. The file then keeps the pointer text and is reported.
- **Deterministic clean.** The same document gives the same pointer on every machine; otherwise `git status` shows unchanged documents as modified.
- **Smudge never searches.** The pointer names everything needed to rebuild.
- **The compressors are part of the format.** zlib and zlib-ng are built in; `libz-sys` is pinned to `=1.1.33`, and `libz-ng-sys` to `=1.1.23` because it is the release with zlib-ng 2.2.5. The pins are in `Cargo.toml`, because `cargo install` without `--locked` ignores `Cargo.lock`. An upgrade that changes the output is a new pointer version, and all pointers are renormalized. Earlier commits keep their pointers, so the old library has to stay for reading.
- **preflate-rs 0.7.6 stays in every later build**, for reading. A newer one is added next to it.
- **Every pointer version ever released stays readable.** The golden documents in the test suite check this.
- **Profiles are append-only** (`docs/how-to/add-a-compression-profile.md`).
- **A push publishes parts before the branch**, and only parts of the commits being pushed. `refs/zippy/staged` and `refs/zippy/local` never leave the clone.
- **Calls go one way:** `cli` → `integration` → `document` → `storage` → `pointer` → `compression` → the single files in `src/`. A command or a filter brings two of them together (`filter_process::after_clean`, `cli::parts::pre_push`), not the lower one. `tests/suite/layers.rs` fails when a file uses a layer above it.
- Windows is a first-class platform: paths with spaces, `core.autocrlf=true`, Git Bash and GUI clients.

## 4. Decided, do not reopen without a new reason

| Topic | Decision |
|---|---|
| Platforms | Linux x86-64 and Windows x86-64 (MSVC). macOS is to be supported too, not started (section 5). Others are untested. |
| Compression methods | Deflate and stored. Parts with bzip2, LZMA or another method are kept packed (`opaque=1`): no document seen so far has them. |
| Downloads | One archive per system with an install script, for the current user, like git-lfs. Linux is built for glibc 2.28 with `cargo zigbuild` and stripped, the symbols are a separate file; Windows has the C++ runtime built in (`packaging/`). |
| Where it is published | GitHub Releases for everyone, crates.io for people with Rust. The crate holds only the source, the readme, the changelog and the licence (`include` in `Cargo.toml`). |
| Repositories | SHA-1 only. |
| Partial clones, `git push --mirror` from a working clone | Refused, not supported. |
| Log files | In the working tree, where people see them; not in `.git/`. |
| Uninstall | Prints how to clean other repositories by hand; no list of repositories is kept. |
| Plain documents in history | Left as they are until edited; `git zippy convert` on request. |
| Checkout threads | On by default, up to 8 (`ZIPPY_JOBS`). Parts that documents share are read and compressed once per command (`src/document/reuse.rs`). What is left is unpacking and compressing, and libgit2's process-wide lock on pack files; only worker processes would avoid the lock (about 15% more, not done). |
| `git zippy verify REV` | Reads today's `.gitattributes`, not those of REV. |
| Settings | Three environment variables for users: `ZIPPY_JOBS`, `ZIPPY_LOG`, `ZIPPY_FULL_CLEAN`. Limits are fixed: some decide what a pointer says. The test build alone reads `ZIPPY_MAX_UNPACKED_MB`, `ZIPPY_MAX_SEARCH_MB`, `ZIPPY_PREFLATE_MAX_MB` and `ZIPPY_DELAY_MEMORY` (`util::test_limit`), so that a small document reaches them. |
| Performance | No faster clean was found that keeps the pointers. The cost is the compressor search in documents no profile matches. On Windows, antivirus scanning of new files adds as much again. |

## 5. Open topics

Waiting for the owner:

| Topic | Recommendation |
|---|---|
| CI: licences and advisories | Add `cargo deny` to `.github/workflows/ci.yml`. |
| CI: a minimum for coverage | 98% of lines (`--fail-under-lines 98`); it is 99% now. |
| Real documents in the public tests | A small set by many different programs, changed so that it can be published. The generated documents only imitate four. Which ones, and what to change in them, is open. |

Proposed for the next release:

- **Built-in profiles for SharePoint's other settings.** Parts that SharePoint writes with zlib level 1 and memLevel 7 or 8 match no profile, so the compressor search runs for each. With these in `profiles.json` the search stays, but is rarely needed: adding 160 such documents took 4.3 s without the search and 14.3 s with it.
  - Most of these parts end with a sync flush (`events=<n>S`): `"flush": "sync"` describes them already, so that is only new entries.
  - About a third end with a partial and a sync flush (`events=<n>PS`): that needs a new value of `flush` and new profile text, which builds from before cannot read. After 0.1.0 is released that is a new pointer version.
  - Documents with such parts get another pointer when they are next added in full. Append the entries, check that no other golden pointer changes, and measure with `cargo perf` and real documents.
- **A repository's own profiles.** `profiles.json` is built into the program, so a new profile needs a new build. A committed file, for example `.zippy-profiles.json` in the format of `profiles.json`, would add profiles to one repository without that. It stays JSON for this reason.
  - Everybody on the same commit has the same list, so clean stays deterministic. Checkout does not need the file: a pointer holds the settings themselves.
  - Built-in profiles come first, so documents that match one keep their pointers. The others can get a new pointer when they are next added.
  - The file comes from the repository, so it is checked as strictly as a pointer, with a limit on its size and number of entries. A mistake in it is reported and must not stop a commit.
  - Open: which version of the file counts while it is being changed or merged (working tree or index), and its name.

To do, no decision needed:

- macOS (Apple silicon, perhaps Intel): build it, run the suite and the golden pointers there, add it to CI and to `packaging/`. Check first that zlib-ng gives the same bytes on ARM, where it uses other code; the pointers depend on it.
- CI: remove `--report-only` from the speed job once some runs show how much GitHub's machines vary.
- Release 0.1.0: `docs/how-to/publish-a-release.md`; then take "not published yet" out of `docs/how-to/install.md`. Later: signing the Windows program, winget, Homebrew with macOS, `.deb`/`.rpm`.
- Profiles for Google Docs, Apple Pages, WPS and OnlyOffice: no sample documents yet. They work through the slower tiers.
- `git zippy forget`: remove a document from history. The container's commits are cumulative, so each one since the document was added has to be rewritten, and other clones must not bring it back.
- Clones download every version of every document. Option: fetch parts trees by id when a checkout needs them; GitHub's support for that is not checked.
- One `git lfs smudge` process runs per missing image; a batch would be faster.
- `refs/zippy/local` is rebuilt at each commit: about 60 ms with 5,000 unpushed versions.
- Not tested: a CPU with AVX-512 (zlib-ng then uses other code), uploads to an LFS server over HTTP, and pull request merges on GitHub, which run no hooks.

## 6. Working agreements

- Commit or push only when the owner asks; the owner approves commit messages. They start with a tag (`feat:`, `fix:`, `perf:`, `refactor:`, `test:`, `docs:`, `style:`, `build:`, `ci:`, `chore:`), then a plain sentence that begins in lower case.
- Before building a design, state what matters most (repository size, ease of use, speed) and compare the options against it.
- Update this file when something is decided or done, and move finished topics out of section 5.
- Security: do not describe weaknesses in this file, in commits or in issues. Reports are kept privately by the owner.
