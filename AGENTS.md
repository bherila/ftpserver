# Agent instructions

A small FTP and FTPS server in Rust. Start with [docs/overview.md](docs/overview.md) for the scope
and a map of the source files.

## Checks

Run these before pushing. CI runs the same ones.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build && python3 tests/e2e.py
scripts/with-garage.sh python3 tests/e2e.py --storage s3   # needs the garage binary
shellcheck scripts/*.sh
```

The two end-to-end runs take about 10 seconds each and can run at the same time.

## Rules

- **Both kinds of storage behave the same to a client.** A change to `src/storage.rs` needs a test
  in `tests/e2e.py` that passes on local storage and on S3. `has_real_dirs` marks where they differ.
- **Every path from a client goes through `target()`** in `src/storage.rs`. It confines the path to
  the account's home and looks up its rights. Check those rights before touching storage.
- **Never lose a file.** An upload that fails leaves the old file unchanged. A rename deletes the
  source only after every copy has succeeded.
- **Safe by default.** Plain FTP must be permitted by both the address range and the account.
  Unknown configuration keys are errors.
- **Keep secrets out of logs.** libunftp's tracing spans contain the whole session, which is why
  `src/main.rs` filters spans out.
- **Do not advertise `FEATURE_RESTART`** until libunftp clears the `REST` offset after a failed
  transfer. See [Resuming transfers](docs/protocol.md#resuming-transfers).
- **`docs/` is the specification.** Update it in the same pull request as the behavior, along with
  `ftpserver.example.yaml` if the configuration changes. A unit test parses that file.
- This repository is public. Use `example.test` host names and documentation addresses such as
  `198.51.100.10`, and never real hosts, accounts or credentials.

## Pull requests and releases

- Work on a branch and squash-merge once CI is green. Do not push to `main`.
- Pin GitHub Actions to a commit SHA, with the version in a comment.
- To release, set `version` in `Cargo.toml`, merge, then push a matching tag such as `v0.1.0`.
