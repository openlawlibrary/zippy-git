# How to build the downloads

This guide shows you how to make the files people install zippy-git from. You run the same command once on Linux and once on Windows; each system builds its own download. For a release, GitHub does this: see [How to publish a release](publish-a-release.md).

## Before you start

You need what [installing from source](install.md#install-from-source) needs. On Linux also `objcopy` (package `binutils`) and [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) with zig, which is easiest to get with pip:

```bash
pip install cargo-zigbuild ziglang
```

They build for glibc 2.28, so the program also runs on Linux systems older than yours.

## Build

```bash
cargo downloads
```

The result is in `dist/`:

| File | Holds |
|---|---|
| `zippy-git-<version>-linux-x64.tar.gz` | `git-zippy`, `install.sh`, a readme and the licences |
| `zippy-git-<version>-windows-x64.zip` | `git-zippy.exe`, `install.cmd`, `install.ps1`, a readme and the licences |
| `...-symbols.*` | debug symbols, to read a crash report; users don't need them |
| `SHA256SUMS` | a checksum for each of these files that is in `dist/` |

The version comes from `Cargo.toml`. `THIRD-PARTY-LICENSES.txt` is collected from the packages in `Cargo.lock` at each build.

To have one `SHA256SUMS` for both systems, copy the Windows files into `dist/` on Linux and run `cargo downloads --no-build`.

## Test

```bash
cargo test-downloads
```

This installs from the newest download in `dist/` with a temporary home folder, stores and restores a document, and upgrades. Your own git settings and `PATH` stay as they are.

Run the test suite against the unpacked program too, because it is built with other settings than `cargo build` uses:

```bash
ZIPPY_BIN=/path/to/unpacked/git-zippy cargo test --release --no-fail-fast --test suite
```

In PowerShell, set the variable first: `$env:ZIPPY_BIN = "C:\path\to\unpacked\git-zippy.exe"`.
