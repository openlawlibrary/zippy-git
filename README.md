# zippy-git

A git extension that stores zip-based documents (`.docx`, `.odt`, `.epub`) unpacked in git and rebuilds them byte for byte at checkout. One binary: it is the `git zippy` command, the clean/smudge filter and what the git hooks call.

## Install

One download per system, with an install script: see [docs/how-to/install.md](docs/how-to/install.md). `python packaging/build.py` makes them ([how](docs/how-to/build-the-downloads.md)).

## Build

Needs Rust 1.89 or newer, a C compiler and CMake. Everything else (libgit2, zlib, zlib-ng, bzip2, xz, preflate-rs) is built in and linked statically.

```bash
git clone https://github.com/openlawlibrary/zippy-git
cd zippy-git
cargo build --release
cargo test --release
```

Before a commit, format with `cargo fmt` and check with `cargo clippy --all-targets -- -D warnings`.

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

The user documentation is in [`docs/`](docs/index.md): a tutorial, how-to guides, reference and explanation. Known limitations: [docs/explanation/limitations.md](docs/explanation/limitations.md).

`cargo test` runs the unit tests. The black-box test suite is in the [`docx-git-extension-python`](https://github.com/openlawlibrary/docx-git-extension-python) repository, under `tests/`. It drives only `git` and `git zippy`:

```bash
python -m pytest tests -n auto --zippy <this folder>/target/release --zippy-install=""
```

## Layout

| Path | Holds |
|---|---|
| `src/clean.rs`, `src/smudge.rs`, `src/reuse.rs`, `src/filter_process.rs` | the filters |
| `src/pointer.rs` | the pointer format (writer and parser) |
| `src/profiles.rs`, `src/profiles.json` | compression profiles clean chooses from |
| `src/deduce.rs`, `src/breaks.rs`, `src/preflate.rs` | reproducing a compressor that no profile matches |
| `src/container.rs` | parts container, hooks, `verify`, `sync`, `prune` |
| `src/setup.rs`, `src/track.rs`, `src/main.rs` | set-up, `.gitattributes`, the command line |
| `packaging/` | the downloads: build script, install scripts and their tests |

## License

Apache-2.0, see `LICENSE`. The binary links libgit2 (GPLv2 with linking exception), zlib, zlib-ng, bzip2, xz, preflate-rs and, through it, cabac (LGPL-3.0-or-later); their licences apply to those parts. The downloads carry all of them in `THIRD-PARTY-LICENSES.txt`.
