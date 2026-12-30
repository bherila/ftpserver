#!/usr/bin/env python3
"""Run the FTP server's client tests against a local libunftp checkout."""

import json
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent


def build(source, work):
    # Cargo needs to update the lockfile for path dependencies. Keep both the
    # release input and the normal debug binary untouched.
    shutil.copytree(ROOT / "src", work / "src")
    for name in ("Cargo.toml", "Cargo.lock", "ftpserver.example.yaml"):
        shutil.copy(ROOT / name, work)
    crates = {"libunftp": source, "unftp-core": source / "crates/unftp-core"}
    with (work / "Cargo.toml").open("a") as manifest:
        print('\n[patch."https://github.com/bherila/libunftp"]', file=manifest)
        for name, path in crates.items():
            print(f"{name}.path = {json.dumps(str(path))}", file=manifest)

    # An unused Cargo patch is just a warning. Check the actual build inputs
    # so that testing the pinned dependency by mistake fails the job.
    result = subprocess.run(
        ["cargo", "build", "--message-format=json-render-diagnostics",
         "--target-dir", ROOT / "target/interop"],
        cwd=work, stdout=subprocess.PIPE, text=True, check=True,
    )
    artifacts = [json.loads(line) for line in result.stdout.splitlines()]
    manifests = {pathlib.Path(item["manifest_path"]).resolve() for item in artifacts
                 if item["reason"] == "compiler-artifact"}
    for path in crates.values():
        if path / "Cargo.toml" not in manifests:
            raise RuntimeError(f"Cargo did not build {path}")
    return next(item["executable"] for item in artifacts
                if item["reason"] == "compiler-artifact" and item["target"]["name"] == "ftpserver")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit("Usage: scripts/test-libunftp.py LIBUNFTP_DIR [e2e.py arguments...]")
    with tempfile.TemporaryDirectory() as directory:
        binary = build(pathlib.Path(sys.argv[1]).resolve(strict=True), pathlib.Path(directory))
        subprocess.run([sys.executable, ROOT / "tests/e2e.py", "--binary", binary, *sys.argv[2:]], check=True)
