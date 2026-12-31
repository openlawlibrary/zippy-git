# zippy-git

A git extension that stores zip-based documents (`.docx`, `.odt`, `.epub`) unpacked in git and rebuilds them byte for byte at checkout. One binary: it is the `git zippy` command, the clean/smudge filter and what the git hooks call.

## Install

One download per system, with an install script: see [docs/how-to/install.md](docs/how-to/install.md). `cargo downloads` makes them ([how](docs/how-to/build-the-downloads.md)).

## Build

Needs Rust 1.89 or newer, a C compiler and CMake. Everything else (libgit2, zlib, zlib-ng, preflate-rs) is built in and linked statically.

```bash
git clone https://github.com/openlawlibrary/zippy-git
cd zippy-git
cargo build --release
cargo suite
```

Before a commit, format with `cargo fmt` and check with `cargo clippy --all-targets --features fault-injection -- -D warnings`.

Put `target/release/git-zippy` on your `PATH`, then:

```bash
git zippy install
git zippy env
```

Tested on Linux and on Windows (MSVC toolchain).

## Use

```bash
git zippy track "*.docx" --lfs
git add .gitattributes report.docx
git commit -m "Add report"
```

`git zippy help` lists the commands.

## Documentation and tests

The user documentation is in [`docs/`](docs/index.md): a tutorial, how-to guides, reference and explanation. Known limitations: [docs/explanation/limitations.md](docs/explanation/limitations.md). What changed between versions: [CHANGELOG.md](CHANGELOG.md).

`cargo suite` runs every test: the unit tests, and the suite in [`tests/`](tests/README.md), which drives the finished program through `git` and `git zippy` only. It needs git-lfs and takes about a minute on Linux.

## Layout

| Path | Holds |
|---|---|
| `src/cli/` | the command line: one file per group of commands |
| `src/integration/` | how git calls zippy: set-up, hooks, `.gitattributes`, the filter process |
| `src/document/` | a document to parts and a pointer (`clean`), and back (`smudge`) |
| `src/storage/` | where parts are kept: the container in git, with its hooks, `verify`, `sync` and `prune`; Git LFS |
| `src/pointer.rs`, `src/pointer/` | the pointer format: what a pointer says, its parser and its writer |
| `src/compression/` | which compressor wrote a part: known programs (`profiles`), a search (`deduce`), its flushes (`fit`), corrections (`preflate`) |
| the other files in `src/` | what all of these use: running git (`git`), text for people (`text`), limits, threads, the log |
| `benches/` | `cargo perf`, which compares the speed of two versions |
| `tests/` | the test suite and the saved documents it compares with |
| `packaging/` | the downloads: `cargo downloads`, which builds them, the install scripts and their tests |

Each folder of `src/` uses only what stands below it in the table; a test (`layers`) checks that.

## License

Apache-2.0, see `LICENSE`. The binary links libgit2 (GPLv2 with linking exception), zlib, zlib-ng, preflate-rs and, through it, cabac (LGPL-3.0-or-later); their licences apply to those parts. The downloads carry all of them in `THIRD-PARTY-LICENSES.txt`.
