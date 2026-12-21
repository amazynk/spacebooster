# Contributing to Spacebooster

A useful report can be as small as a cache the catalogue misses, a label that
misleads or an item that was ticked when it shouldn't have been. Please follow
the [code of conduct](CODE_OF_CONDUCT.md).

## Reporting a problem

Search the existing issues first. Include the Spacebooster version, your
operating system and the steps that reproduced the problem. Say what you
expected and what happened. `spacebooster doctor` prints a self-check that is
safe to paste.

Keep personal data private. Scan output and screenshots list your files,
folders and projects. Trim them, or reproduce the problem on a made-up home
folder (`docs/design/sample-home.sh` builds one). For a possible security
problem, use the [private reporting process](SECURITY.md).

## Making a change

1. Build with `cargo build --locked`. The toolchain is pinned in
   `rust-toolchain.toml` and rustup installs it on the first build.
2. Keep the change focused. Tests run against made-up systems
   (`crates/spacebooster-testkit`), never the machine's real files: add or
   extend one for what you change.
3. Anything that removes files must stay undoable or ask first. Personal
   files (photos, videos, documents, music) are never ticked by default.
4. Window text goes through `tr!` or `@tr`. Run
   `python3 crates/spacebooster-ui-markup/tools/extract.py` after changing it,
   so the translation catalogues follow.
5. Run the checks CI runs and say in the pull request which systems you tried
   it on:

   ```bash
   cargo fmt --all --check
   cargo clippy --workspace --all-targets --all-features -- -D warnings
   cargo test --workspace
   ```

Do not commit screenshots of a real computer, scan output from one, or signing
credentials. Changes to the vendored renderer need a note in
[patches/README.md](patches/README.md).

## Other ways to help

Review a translation (the German, Spanish, French and Dutch catalogues are in
`crates/spacebooster-ui-markup/translations/`), try the app with a screen
reader, or help someone in the
[community](https://amazynk.com/discord/?source=spacebooster).
