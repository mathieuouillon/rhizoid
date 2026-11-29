<!-- What this changes, and why. Link the issue it closes, if any. -->

## Checks

- [ ] A test fails without this change.
- [ ] `cargo fmt --all`, `cargo clippy --workspace --all-targets --all-features -- -D warnings` and `cargo test --workspace --all-features` pass.
- [ ] A change to a reader passes the corpus tests; a change to what is written is read by ROOT and uproot ([how](https://github.com/mathieuouillon/rhizoid/blob/main/CONTRIBUTING.md#the-cross-checks)).
- [ ] `CHANGELOG.md` says what users will notice.
