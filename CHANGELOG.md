# Changelog

What changes for the people who use zippy-git. Changes inside the code are in the commits.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html). The pointer format has its own version, which `git zippy version` does not show and `git zippy profiles` does; [the pointer format](docs/reference/pointer-format.md) says how it changes.

## [Unreleased]

Nothing is released yet. This will be version 0.1.0, with pointer format 1.0.

### Added

- Zip-based documents (.docx, .odt, .epub and others) are stored unpacked in git and rebuilt byte for byte at checkout.
- `git zippy install` and `uninstall` set up the filter and the hooks, for the machine or for one repository.
- `git zippy track`, `untrack` and `convert` choose which files are stored unpacked. With `--lfs`, images inside documents go to Git LFS.
- `git zippy checkout`, `verify`, `sync` and `prune` restore, check, publish and tidy the stored parts.
- `git zippy env` and `profiles` show what is installed and which compressors are known.
- Downloads for Linux and Windows (x86-64) with install scripts can be built with `packaging/build.py`.

[Unreleased]: https://github.com/openlawlibrary/zippy-git/commits/main
