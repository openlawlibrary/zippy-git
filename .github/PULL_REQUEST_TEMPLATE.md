<!-- What changes, and why. Name the issue if there is one. -->

## Before merging

- [ ] One change only; unrelated fixes have their own pull request
- [ ] The title and the commit messages say what changes and why
- [ ] A test covers the change, and it fails without it
- [ ] `docs/` describes the new behaviour, if users see a difference
- [ ] `CHANGELOG.md` has a line under "Unreleased", if users see a difference
- [ ] No real documents or their pointers, and no names of private repositories, folders or documents

The checks that run here also run on your own machine:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --features fault-injection -- -D warnings
cargo suite
```
