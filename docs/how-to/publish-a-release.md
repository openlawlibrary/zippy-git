# How to publish a release

This guide shows you how to publish a new version of zippy-git: the downloads on GitHub, and the package on crates.io. Only maintainers can do this.

## Before you start

You need:

- the right to push tags to the repository and to publish its releases
- for crates.io, an account that may publish `zippy-git`, logged in with `cargo login`

A released version is final: crates.io never lets you replace or delete one, and every pointer format that was released has to stay readable.

## 1. Try it without releasing

On GitHub, open *Actions*, *Release*, *Run workflow*. This builds and tests the downloads for both systems and attaches them to the run. No release is made.

## 2. Set the version

1. In `Cargo.toml`, set `version`, then run `cargo check` to update `Cargo.lock`.
2. In `CHANGELOG.md`, turn `## [Unreleased]` into the version and date, for example `## [0.1.0] - 2027-01-31`, and add a new, empty `## [Unreleased]` above it. The section becomes the text of the release.
3. Commit, push, and wait until CI has passed.

## 3. Push the tag

```bash
git tag v0.1.0
git push origin v0.1.0
```

The *Release* workflow stops if the tag, `Cargo.toml` and `CHANGELOG.md` do not name the same version. Otherwise it builds and tests the downloads and puts them, with `SHA256SUMS`, into a **draft** release that only maintainers see.

## 4. Publish the downloads

Open the draft under *Releases* on GitHub. Read the text, install from one of the downloads, then choose *Publish release*.

## 5. Publish the package

From the commit with the tag:

```bash
cargo publish --package zippy-git --dry-run
cargo publish --package zippy-git
```

The first command does everything but the upload. Do this last: a mistake in the downloads can still be corrected before, a published package cannot.

## If something is wrong

- **The workflow failed:** nothing was published. Delete the tag (`git push --delete origin v0.1.0` and `git tag -d v0.1.0`), correct the mistake and push the tag again.
- **A published version is broken:** release a new one. `cargo yank --version 0.1.0 zippy-git` keeps new users from getting the old one from crates.io.

## Related

- [How to build the downloads](build-the-downloads.md) on your own computer
