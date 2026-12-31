# The test suite

The tests run the finished program the way a user does, through `git` and `git zippy`, and read the results back the same way. They need nothing but Rust, git and git-lfs.

Unit tests are in `src/`, each in a `tests.rs` in the folder of its module. They are for what a user cannot reach through git, or only with a very unusual document: the searches in `deduce` and `breaks`, the pointer parser, damaged zip structures. Everything else belongs in the suite.

```bash
cargo suite                    # every test, one to two minutes on Linux, about 17 on Windows
cargo suite branches::         # one file
cargo suite push_race          # every test with this in its name
```

`cargo suite` is short for `cargo test` with the build in which tests can make zippy fail on purpose (`.cargo/config.toml`). With a plain `cargo test --release` those tests show as ignored.

## Settings

Environment variables, so they work with every form of the command:

| Variable | Default | |
|---|---|---|
| `ZIPPY_BIN` | the program cargo built | test another `git-zippy`, for example an unpacked download |
| `ZIPPY_CORPUS` | none | a folder with your own documents to test, or measure, as well. Never commit them. |
| `ZIPPY_TEST_AUTOCRLF` | `false` | `core.autocrlf` everywhere; `true` is the usual setting on Windows |
| `ZIPPY_TEST_TIMEOUT` | `600` | seconds one git command may take |
| `ZIPPY_TEST_SEEDS`, `ZIPPY_TEST_STEPS` | `3`, `15` | random scenarios: how many, and how long |
| `ZIPPY_TEST_FIRST_SEED` | `0` | repeat one random scenario: its number is in the failure |
| `ZIPPY_UPDATE_GOLDEN` | off | `1` writes the saved pointers instead of comparing |

```bash
ZIPPY_TEST_AUTOCRLF=true cargo suite
ZIPPY_CORPUS=~/documents cargo suite corpus
ZIPPY_BIN=/tmp/zippy/git-zippy cargo test --release --test suite
```

Each test has its own home folder, git settings, origin and clones in the system's temporary folder. Your own git settings are not read or changed.

## Coverage

```bash
cargo install cargo-llvm-cov   # once
cargo coverage
```

This runs every test again and writes `target/llvm-cov/html/index.html`: each file of `src/`, with the lines no test ran in red. Processes that git starts, filters and hooks, are counted too. It takes several times as long as `cargo suite`, so time limits in tests are longer then.

Some fifteen lines stay red on purpose: checks of zippy's own work that only a bug could fail, words that only the debug log uses, the limit of 4 GiB of parts, and the process that ends itself at its memory limit, which leaves no record. Any other red line is new code without a test, or code nothing reaches: test it or remove it.

A line that ran is not a line that was checked.

## Performance

```bash
cargo perf                              # the code as it is now, against origin/main
cargo perf --old v0.1.0                 # against another commit, tag or branch
cargo perf --old HEAD --rounds 2        # what you have not committed, quickly
ZIPPY_CORPUS=~/documents cargo perf     # with your own documents
```

`cargo perf` builds the older version, then lets both versions do the same session in turn, five times each: add documents, add some whose compressor is unknown, add after an edit, checkout, `verify`, `status`, push and clone. It takes a minute or two on Linux and about seven on Windows, and longer the first time it builds a version. It fails when a step is more than 20% slower or needs 20% more memory (memory on Linux only), after measuring a second time to be sure. `cargo perf --help` lists the options.

- The fastest of the runs counts. Compared with itself on a quiet laptop, a program stayed within 5% on Linux and 13% on Windows. Close other programs, and use mains power.
- No times are saved for later comparisons: they are only worth something next to others from the same computer and hour. Many small slowdowns stay under the limit, so before a release compare with the last one.
- It also says whether both versions write the same pointers. If not, that has to be on purpose.
- The documents are generated (`benches/perf/documents.rs`), with sizes and producers like a large real collection. Their times say whether zippy became slower, not how long your documents take.
- The numbers are saved in `target-perf/results.jsonl`, without the names of any documents.

An accepted slowdown needs no exception: once it is on `main`, it is what the next version is compared with.

## CI

`.github/workflows/ci.yml` runs for every pull request and every push to `main`: format and lint, a build with the oldest Rust that `Cargo.toml` promises, `cargo suite` on Linux and Windows, coverage, and `cargo perf` against the version before, on both systems. The speed table is on the run's summary page; it does not fail the run yet, until we know how much GitHub's machines vary. The coverage table is on the run's summary page, and the pages with the lines are its `coverage` download.

## What is tested where

| Files in `suite/` | |
|---|---|
| `roundtrip`, `plain_documents`, `windows_names` | documents of every kind come back byte for byte |
| `golden` | saved documents and pointers in `golden/<pointer version>/`: every released version stays readable, and the same document still gives the same pointer |
| `clean`, `filter_modes`, `parallel_checkout` | the filters: what is skipped, the long-running and the single-file filter, threads |
| `branches`, `history`, `git_features` | what git can do with a repository: switch, merge, rebase, stash, gc, worktrees, archive, patches and bundles |
| `collaboration`, `local_ref`, `data_safety`, `partial_clone` | several users and remotes; unpushed and staged versions survive |
| `verify`, `install` | those commands |
| `errors_*`, `robustness` | broken documents, pointers, arguments and pushes: nothing is lost, and the message says what to do |
| `failures` | what stands around zippy fails: git or git-lfs is missing, a file is locked, the disk is full |
| `settings` | the logs, the number of threads, what cannot be set, `lfs.storage` |
| `limits`, `messages`, `remotes` | bounds on memory and time; what is printed and logged; what goes to a remote and what is taken from it |
| `perf` | `cargo perf` itself: it notices a slower program |
| `lfs_login` | an LFS server that wants a login |
| `random_operations` | random user actions, with every check after each step |
| `known_gaps` | known problems. A test here fails once its problem is solved: move it then. |

## Write a test

```rust
#[test]
fn second_user_gets_the_edit() {
    // an origin and a clone that pushed a.docx, with an image in LFS
    let (scenario, ana) = pushed(Pushed::default());
    let ben = scenario.clone("ben");

    let edited = ana.edit_and_commit("a.docx", "new title");
    ana.push();
    ben.pull(None);

    assert!(ben.read("a.docx") == edited.bytes());
    checks::fresh_clone(&scenario); // every pushed version, in a new clone
}
```

- Put it in the file of its topic. One test, one behaviour; the name says what must hold.
- The same test for several inputs: the `cases!` macro in `suite/main.rs`.
- Documents are generated: `document("docx").text(20, 1).images(2, 5000, 1)`. Never add a real one.
- `scenario.rs` has the users and remotes, `tasks.rs` what they do, `checks.rs` what must hold, `git.rs` single commands and pointers, `container.rs` trees made by hand.
- To see a test fail, break the code it covers. A test that never failed proves little.

## A new pointer version

`ZIPPY_UPDATE_GOLDEN=1 cargo suite golden::` writes the pointers of the version this build writes to `golden/<version>/`, for the documents of the newest set. It never changes an older set. If it changes files of a version that is already released, the build is wrong, not the saved pointer.
