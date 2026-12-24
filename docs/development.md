# Development

## Building

Needs a current stable Rust toolchain and a C compiler.

```sh
cargo build --release
```

## Tests

```sh
cargo test                                                # rules, paths, configuration, logins
cargo build && python3 tests/e2e.py                       # real clients, local storage
scripts/with-garage.sh python3 tests/e2e.py --storage s3  # the same tests on S3
```

The end-to-end tests start the real binary and use Python's `ftplib`, `curl`, `lftp`, `wget`
and the three common versions of the `ftp` command: `tnftp`, `inetutils-ftp` and `ftp-ssl`. They need
Python 3.11 or later, `curl` and `openssl`. Tests for any other client that is not installed are
skipped, unless `--require-clients` is given, as in CI. `with-garage.sh` also needs `garage` 2.3 or later; it starts a
temporary server and removes it afterwards.

To test another S3 service, set `TEST_S3_ENDPOINT`, `TEST_S3_REGION`, `TEST_S3_BUCKET`,
`TEST_S3_ACCESS_KEY_ID` and `TEST_S3_SECRET_ACCESS_KEY`, and use `--storage s3`. The tests write
under a random `e2e-` prefix and leave it there.

## Continuous integration

`.github/workflows/ci.yml` runs on every pull request and on `main`: formatting, lints with
warnings as errors, unit tests, and the end-to-end tests on local storage and on Garage.

## Releases

Set `version` in `Cargo.toml`, then push a matching tag such as `v0.1.0`.
`.github/workflows/release.yml` builds static binaries for x86-64 and ARM64, runs the end-to-end
tests against each, and publishes them with SHA-256 checksums.
