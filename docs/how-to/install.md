# How to install zippy-git on a machine

This guide shows you how to set up zippy-git once per machine. Each repository then sets itself up the first time zippy-git runs in it, so a plain `git clone` is enough afterwards.

Install zippy-git on **every** machine that adds or changes documents. A machine without it checks out pointer text instead of documents, and commits new documents as plain files (zippy-git leaves those as they are until someone changes them).

## Before you start

You need:

- git 2.11 or newer (older versions work, but start one process per document); `git zippy checkout` needs git 2.25
- Rust 1.89 or newer (`cargo`), a C compiler and CMake, to build the binary (on Windows, Visual Studio Build Tools has both the compiler and CMake). They are not needed to run it
- Git LFS, if your repositories keep images in LFS

Nothing else: zlib, zlib-ng and the fallback compressor are compiled into the binary. Linux and Windows (MSVC toolchain) are built and tested.

## Install

1. Get the source and build the binary:

   ```bash
   git clone https://github.com/openlawlibrary/zippy-git
   cd zippy-git
   cargo build --release
   ```

   The result is `target/release/git-zippy` (`git-zippy.exe` on Windows).

2. Put the binary on your `PATH`. A symlink is fine:

   ```bash
   ln -s "$PWD/target/release/git-zippy" ~/.local/bin/git-zippy
   ```

   On Windows, copy `git-zippy.exe` to a folder that is on `PATH`, or add its folder to `PATH`.

3. Configure git:

   ```bash
   git zippy install
   ```

   This writes the filter configuration to `~/.gitconfig`, naming the binary by its full path. To configure only the repository you are in, add `--local`.

4. Check the result:

   ```bash
   git zippy env
   ```

   No line should say `MISSING` (`git-lfs` may, if you don't use LFS). `zlib-ng` should be 2.2.5, and `fallback` should name `preflate-rs/0.7.6`.

## If you use Git LFS

Run `git lfs install` as usual. Do it before or after `git zippy install`: zippy-git replaces the hooks git-lfs writes in a repository and runs git-lfs's hook after its own.

## If a repository already has its own hooks

zippy-git never overwrites a `post-commit` or `pre-push` hook it didn't write (other than git-lfs's). It prints a message saying what line to add to the existing hook instead; so it does when `core.hooksPath` is set. Until the hooks call zippy-git, every `git add` of a new document version repeats the warning, and `git zippy sync <remote>` after each push publishes the parts. Run `git zippy env` inside the repository to see the state of each hook.

## If you upgrade or move the binary

The filter configuration and the hooks name the binary by its path. After building in the same place, nothing is needed. If the binary is now somewhere else, run `git zippy install` again with the new one; each repository rewrites its hooks the next time the filter runs in it.

## Related

- [Commands](../reference/commands.md) has every option of `install` and `env`.
- [Configuration](../reference/configuration.md) lists what `install` writes.
- [How to uninstall zippy-git](uninstall.md)
