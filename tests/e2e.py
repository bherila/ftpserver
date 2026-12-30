#!/usr/bin/env python3
"""End-to-end tests: real FTP clients against the real binary.

    python3 tests/e2e.py                                      # local directory
    scripts/with-garage.sh python3 tests/e2e.py --storage s3  # S3

For another S3 service, set the TEST_S3_* variables and run with --storage s3. Everything is
written under a random prefix, which is not removed afterwards.
"""

import argparse
import concurrent.futures
import ftplib
import hashlib
import io
import json
import os
import pathlib
import random
import shutil
import signal
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import uuid

ROOT = pathlib.Path(__file__).resolve().parent.parent
PASSWORD = "correct horse"
HOST = "127.0.0.1"
MIB = 1024 * 1024
OPTIONS = argparse.Namespace(
    binary=str(ROOT / "target/debug/ftpserver"), storage="local", require_clients=False
)


def free_port():
    with socket.create_server((HOST, 0)) as sock:
        return sock.getsockname()[1]


def binary(*args, **kwargs):
    return subprocess.run([OPTIONS.binary, *args], capture_output=True, text=True, **kwargs)


class Server:
    """A running server. JSON is valid YAML, so the configuration is written as JSON."""

    password_hash = None
    next_passive = random.randrange(20000, 28000, 200)

    def __init__(self, accounts, security="starttls_optional", **overrides):
        self.dir = tempfile.TemporaryDirectory()
        base = pathlib.Path(self.dir.name)
        if not Server.password_hash:
            result = binary("hash-password", input=PASSWORD + "\n", check=True)
            Server.password_hash = result.stdout.strip()
        self.cert = base / "cert.pem"
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
             "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
             "-keyout", base / "key.pem", "-out", self.cert],
            check=True, capture_output=True,
        )
        self.prefix = f"e2e-{uuid.uuid4().hex}"
        if OPTIONS.storage == "local":
            (base / "data").mkdir()
            storage = {"type": "local", "path": str(base / "data")}
        else:
            storage = {"type": "s3", **{
                key: os.environ[f"TEST_S3_{key.upper()}"]
                for key in ("endpoint", "region", "bucket", "access_key_id", "secret_access_key")
            }}  # fmt: skip
        self.port = free_port()
        first = Server.next_passive
        Server.next_passive += 100
        config = {
            "ports": [{"address": HOST, "port": self.port, "security": security}],
            "tls": {
                "certificate_file": str(self.cert),
                "private_key_file": str(base / "key.pem"),
            },
            "passive": {"ports": f"{first}-{first + 99}"},
            "active_mode": True,
            "ip_ranges": [{"name": "test", "addresses": [HOST], "require_tls": False}],
            "auto_ban": {"enabled": False},
            "storage": storage,
            "accounts": [
                {"password_hash": self.password_hash, "require_tls": False, **a, "home": f"/{self.prefix}{a['home']}"}
                for a in accounts
            ],
        }
        config["tls"].update(overrides.pop("tls", {}))
        config.update(overrides)
        self.port = config["ports"][0]["port"]
        self.config = base / "config.yaml"
        self.config.write_text(json.dumps(config))
        self.log = open(base / "log", "w+")
        self.process = subprocess.Popen(
            [OPTIONS.binary, "--config", self.config], stderr=self.log, stdout=self.log
        )
        deadline = time.monotonic() + 15
        while True:
            try:
                socket.create_connection((HOST, self.port), 1).close()
                return
            except OSError:
                if self.process.poll() is not None or time.monotonic() > deadline:
                    self.stop()
                    raise RuntimeError("server did not start:\n" + self.output) from None
                time.sleep(0.05)

    def stop(self):
        if self.log.closed:
            return self.process.returncode
        if self.process.poll() is None:
            self.process.send_signal(signal.SIGTERM)
        code = self.process.wait(30)
        self.log.seek(0)
        self.output = self.log.read()
        self.log.close()
        self.dir.cleanup()
        return code

    def connect(self, user, password=PASSWORD, tls=False):
        if tls:
            context = ssl.create_default_context(cafile=self.cert)
            ftp = ftplib.FTP_TLS(context=context, timeout=60)
            ftp.connect("localhost", self.port)
        else:
            ftp = ftplib.FTP(timeout=60)
            ftp.connect(HOST, self.port)
        try:
            ftp.login(user, password)
            if tls:
                ftp.prot_p()
        except BaseException:
            ftp.close()
            raise
        return ftp


def upload(ftp, path, data, command="STOR"):
    ftp.storbinary(f"{command} {path}", io.BytesIO(data))


def download(ftp, path):
    out = io.BytesIO()
    ftp.retrbinary(f"RETR {path}", out.write)
    return out.getvalue()


class TestCase(unittest.TestCase):
    def login(self, user, server=None, **kwargs):
        ftp = (server or self.server).connect(user, **kwargs)
        self.addCleanup(ftp.close)
        return ftp

    def refused(self, call, *args, **kwargs):
        with self.assertRaises(ftplib.error_perm) as caught:
            call(*args, **kwargs)
        return str(caught.exception)


class Files(TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = Server([
            {"name": "root", "home": "/", "access": "full"},
            {"name": "app", "home": "/app", "access": "full"},
            {"name": "app2", "home": "/app", "access": "full"},
            {"name": "nested", "home": "/app/in/ner", "access": "full"},
        ], transfer_timeout_seconds=15)  # fmt: skip

    @classmethod
    def tearDownClass(cls):
        code = cls.server.stop()
        assert code == 0, f"exit code {code}\n{cls.server.output}"
        assert "panicked" not in cls.server.output, cls.server.output
        assert PASSWORD not in cls.server.output, "password was logged"
        secret = os.environ.get("TEST_S3_SECRET_ACCESS_KEY")
        assert not secret or secret not in cls.server.output, "storage secret was logged"
        assert "Successful STOR" in cls.server.output, "transfers were not logged"
        assert max(map(len, cls.server.output.splitlines())) < 1000, "session dumped to the log"

    def setUp(self):
        self.ftp = self.login("app")
        self.work = f"/{self.id().rsplit('.', 1)[-1]}"
        self.ftp.mkd(self.work)
        self.ftp.cwd(self.work)

    def test_round_trip(self):
        for size in (0, 1, 8 * MIB, 17 * MIB + 3):
            data = random.randbytes(size)
            upload(self.ftp, "file.bin", data)
            self.assertEqual(self.ftp.size("file.bin"), size)
            self.assertTrue(download(self.ftp, "file.bin") == data, f"{size} bytes differ")
        self.assertRegex(self.ftp.sendcmd("MDTM file.bin"), r"^213 20\d{12}")
        self.refused(download, self.ftp, "absent")

    def test_awkward_names(self):
        for name in ("with space.txt", "ünï–code.txt", "a+b%20c&d#e.txt", " lead", "-dash"):
            upload(self.ftp, f"{self.work}/{name}", name.encode())
            self.assertEqual(download(self.ftp, f"{self.work}/{name}"), name.encode())
            self.assertIn(name, self.ftp.nlst(self.work))
        self.refused(upload, self.ftp, "x" * 256, b"")

    def test_listings(self):
        upload(self.ftp, "a.csv", b"12345")
        upload(self.ftp, "b.txt", b"")
        self.ftp.mkd("sub")
        lines = []
        self.ftp.retrlines("LIST", lines.append)
        self.assertEqual(len(lines), 3)
        a, b, sub = lines
        self.assertRegex(a, r"^-rw-r--r-- .* 5 \w{3} \d\d \d\d:\d\d a\.csv$")
        self.assertRegex(b, r"^-rw-r--r-- .* 0 .* b\.txt$")
        self.assertRegex(sub, r"^drwxr-xr-x .* sub$")
        facts = dict(self.ftp.mlsd())
        self.assertEqual((facts["a.csv"]["type"], facts["a.csv"]["size"]), ("file", "5"))
        self.assertEqual(facts["sub"]["type"], "dir")
        self.assertEqual(self.ftp.nlst(), ["a.csv", "b.txt", "sub"])
        self.assertEqual(self.ftp.nlst("*.csv"), ["a.csv"])
        self.assertEqual(self.ftp.nlst("/test_listings/?.txt"), ["b.txt"])
        self.assertEqual(self.ftp.nlst("*.none"), [])
        self.assertEqual(self.ftp.nlst("a.csv"), ["a.csv"])
        self.assertEqual(self.ftp.nlst("sub"), [])
        self.refused(self.ftp.nlst, "absent")

    def test_append(self):
        big = random.randbytes(9 * MIB)
        upload(self.ftp, "log", b"one,", "APPE")
        upload(self.ftp, "log", b"two,", "APPE")
        upload(self.ftp, "log", big, "APPE")
        self.assertTrue(download(self.ftp, "log") == b"one,two," + big)
        self.refused(self.ftp.sendcmd, "REST 4")

    def test_failed_append_keeps_the_file(self):
        if OPTIONS.storage != "local":
            self.skipTest("needs a file that can't be looked up, which is easy to make only on disk")
        upload(self.ftp, "log", b"one,")
        base = pathlib.Path(self.server.dir.name) / "data/files" / self.server.prefix
        log = base / "app" / self.work[1:] / "log"
        log.rename(log.with_name("saved"))
        log.symlink_to("log")  # A link to itself can't be looked up, not even by root.
        with self.assertRaisesRegex(ftplib.error_temp, "^451"):
            upload(self.ftp, "log", b"two,", "APPE")
        log.with_name("saved").replace(log)
        self.assertEqual(download(self.ftp, "log"), b"one,")
        # The failure must not affect the next upload.
        upload(self.ftp, "log", b"new")
        self.assertEqual(download(self.ftp, "log"), b"new")

    def test_rename(self):
        upload(self.ftp, "a.tmp", b"new")
        upload(self.ftp, "a", b"old")
        self.ftp.rename("a.tmp", "a")
        self.assertEqual(self.ftp.nlst(), ["a"])
        self.ftp.rename("a", "a")
        self.assertEqual(download(self.ftp, "a"), b"new")
        self.refused(self.ftp.rename, "absent", "b")

        self.ftp.mkd("d")
        self.ftp.mkd("d/empty")
        self.ftp.mkd("d/deep")
        upload(self.ftp, "d/deep/f", b"f")
        self.refused(self.ftp.rename, "d", "d/deep/d")
        self.refused(self.ftp.rename, "a", "d")
        self.refused(self.ftp.rename, "d", "a")
        self.ftp.rename("d", "e")
        self.assertEqual(self.ftp.nlst(), ["a", "e"])
        self.assertEqual(self.ftp.nlst("e"), ["deep", "empty"])
        self.assertEqual(download(self.ftp, "e/deep/f"), b"f")

    def test_directories(self):
        self.ftp.mkd("d")
        self.refused(self.ftp.mkd, "d")
        self.refused(upload, self.ftp, "d", b"")
        self.refused(self.ftp.delete, "d")
        upload(self.ftp, "d/only", b"")
        self.refused(self.ftp.rmd, "d")
        self.refused(self.ftp.cwd, "d/only")
        self.ftp.delete("d/only")
        self.refused(self.ftp.delete, "d/only")
        self.assertEqual(self.ftp.nlst("d"), [], "a directory must outlive its last file")
        self.ftp.cwd("d")
        self.assertEqual(self.ftp.pwd(), f"{self.work}/d")
        self.ftp.cwd("..")
        self.ftp.rmd("d")
        self.refused(self.ftp.cwd, "d")
        self.refused(self.ftp.rmd, "d")
        self.refused(self.ftp.rmd, "/")

    def test_relative_paths(self):
        ftp = self.login("app")
        ftp.mkd("sub")
        upload(ftp, "file", b"root")
        upload(ftp, "sub/file", b"in sub")
        ftp.cwd("sub")
        self.assertIn("size=6;", ftp.sendcmd("MLST file").lower())
        self.assertIn("size=4;", ftp.sendcmd("MLST /file").lower())
        self.assertIn("file", ftp.sendcmd("STAT ."))
        ftp.cwd("..")
        self.assertEqual(ftp.pwd(), "/")

        # Many clients open the data connection first, and then go to the directory of the file.
        ftp.voidcmd("TYPE I")
        with socket.create_connection(ftp.makepasv(), 10) as data:
            ftp.cwd("sub")
            ftp.sendcmd("RETR file")
            self.assertEqual(data.recv(100), b"in sub")
        ftp.voidresp()

    def test_queued_commands_run_in_order(self):
        ftp = self.login("app")
        for i in range(10):
            ftp.sock.sendall(f"MKD q{i}\r\nCWD q{i}\r\nPWD\r\nCDUP\r\nRMD q{i}\r\n".encode())
            replies = [ftp.getresp()[:3] for _ in range(5)]
            self.assertEqual(replies[:3] + replies[4:], ["257", "250", "257", "250"])

    def test_homes_overlap_and_confine(self):
        root, twin, nested = (self.login(name) for name in ("root", "app2", "nested"))
        self.assertIn("ner", root.nlst("/app/in"), "an empty nested home must be visible")
        upload(nested, "/note", b"hi")
        self.assertEqual(download(root, "/app/in/ner/note"), b"hi")
        self.assertEqual(download(self.ftp, "/in/ner/note"), b"hi")
        self.assertEqual(download(twin, "/in/ner/note"), b"hi")
        for escape in ("/../note", "../../../note", "/../../app/in/ner/note"):
            self.assertIn("550", self.refused(download, nested, escape.replace("note", "x")))
        upload(nested, "/../../escape", b"")
        self.assertIn("escape", nested.nlst("/"))
        self.assertNotIn("escape", root.nlst("/"))
        nested.delete("/note")
        nested.delete("/escape")
        self.assertIn("ner", root.nlst("/app/in"))

    def test_broken_upload_keeps_the_old_file(self):
        upload(self.ftp, "f", b"old")
        other = self.login("app")
        other.voidcmd("TYPE I")
        data = other.transfercmd(f"STOR {self.work}/f")
        data.sendall(random.randbytes(9 * MIB))
        data.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
        # Sends a reset. macOS sometimes loses it, and then the transfer timeout has to end it.
        data.close()
        with self.assertRaises(ftplib.Error):
            other.voidresp()
        self.assertEqual(download(self.ftp, "f"), b"old")
        self.assertEqual(self.ftp.nlst(), ["f"])

    def test_active_mode(self):
        self.ftp.set_pasv(False)
        upload(self.ftp, "f", b"active")
        self.assertEqual(download(self.ftp, "f"), b"active")

    def test_concurrent_transfers(self):
        """Every connection is mid-transfer at the same moment, in both directions."""
        clients = 40
        half_way = threading.Barrier(clients, timeout=60)

        def run(index):
            rng = random.Random(index)
            first, second = rng.randbytes(MIB), rng.randbytes(MIB)
            path = f"{self.work}/{index}"
            ftp = self.server.connect("app" if index % 2 else "app2", tls=index % 4 == 0)
            try:
                ftp.voidcmd("TYPE I")
                with ftp.transfercmd(f"STOR {path}") as data:
                    data.sendall(first)
                    half_way.wait()
                    data.sendall(second)
                    if isinstance(data, ssl.SSLSocket):
                        data.unwrap()
                ftp.voidresp()
                digest = hashlib.sha256()
                with ftp.transfercmd(f"RETR {path}") as data:
                    digest.update(data.recv(1))
                    half_way.wait()
                    while chunk := data.recv(65536):
                        digest.update(chunk)
                ftp.voidresp()
                return digest.digest() == hashlib.sha256(first + second).digest()
            finally:
                ftp.close()

        with concurrent.futures.ThreadPoolExecutor(clients) as pool:
            self.assertEqual(list(pool.map(run, range(clients))), [True] * clients)
        self.assertEqual(len(self.ftp.nlst()), clients)


class Clients(TestCase):
    """Clients that people use, each with its own order of commands, reply parser and TLS library."""

    @classmethod
    def setUpClass(cls):
        cls.server = Server([{"name": "app", "home": "/app", "access": "full"}])

    @classmethod
    def tearDownClass(cls):
        code = cls.server.stop()
        assert code == 0, f"exit code {code}\n{cls.server.output}"
        assert "panicked" not in cls.server.output, cls.server.output

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = pathlib.Path(temporary.name)
        self.files = {
            "empty": b"",
            "a file.txt": b"text",
            "sub/big.bin": random.randbytes(9 * MIB),
            **{f"many/{i}": str(i).encode() for i in range(30)},
        }
        for name, data in self.files.items():
            path = self.dir / "from" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)

    def run_client(self, name, *args, input=None):
        if not OPTIONS.require_clients and not shutil.which(name):
            self.skipTest(f"{name} is not installed")
        env = {**os.environ, "HOME": str(self.dir), "LC_ALL": "C.UTF-8"}
        result = subprocess.run(
            [name, *args], input=input, capture_output=True, text=True, timeout=120,
            cwd=self.dir, env=env,
        )  # fmt: skip
        self.assertEqual(result.returncode, 0, f"{result.stdout}\n{result.stderr}")
        return result.stdout

    def assert_copied(self, directory):
        copied = {
            str(path.relative_to(directory)): path.read_bytes()
            for path in directory.rglob("*") if path.is_file()
        }  # fmt: skip
        self.assertEqual(copied.keys(), self.files.keys())
        for name, data in self.files.items():
            self.assertTrue(copied[name] == data, f"{name} differs")

    def test_curl(self):
        tls = ["--ssl-reqd", "--cacert", self.server.cert]
        for number, options in enumerate(
            ([], ["--ftp-port", "-"], tls, [*tls, "--disable-epsv"], [*tls, "--ftp-port", "-"])
        ):
            with self.subTest(options=options):
                url = f"ftp://localhost:{self.server.port}/curl/{number}/"
                curl = ["curl", "-sS", "-4", "--max-time", "60", "-u", f"app:{PASSWORD}", *options]
                source, out = self.dir / "from/sub/big.bin", self.dir / "out"
                self.run_client(*curl, "--ftp-create-dirs", "-T", source, url)
                self.run_client(*curl, "-o", out, url + "big.bin")
                self.assertTrue(out.read_bytes() == source.read_bytes(), "contents differ")
                self.assertEqual(self.run_client(*curl, "-l", url).split(), ["big.bin"])
                self.run_client(*curl, "-Q", f"-DELE /curl/{number}/big.bin", url)
                self.assertEqual(self.run_client(*curl, "-l", url), "")

    def test_classic_ftp(self):
        """The `ftp` command, which has a separate implementation in each of these packages."""
        for number, (client, options) in enumerate((
            ("tnftp", ["-p"]),
            ("tnftp", ["-A"]),
            ("inetutils-ftp", ["-p"]),
            ("inetutils-ftp", ["-A"]),
            ("ftp-ssl", ["-p", "-z", "nossl"]),
            ("ftp-ssl", ["-z", "nossl"]),
        )):  # fmt: skip
            with self.subTest(client=client, options=options):
                script = f"""\
open localhost {self.server.port}
user app "{PASSWORD}"
binary
mkdir ftp{number}
cd ftp{number}
put from/sub/big.bin big.tmp
rename big.tmp big.bin
put "from/a file.txt" log
append "from/a file.txt" log
get big.bin big{number}
get log log{number}
get absent absent{number}
ls
delete log
nlist . names{number}
delete big.bin
cd ..
rmdir ftp{number}
quit
"""
                output = self.run_client(client, "-n", "-v", "-i", *options, input=script)
                got = {name: self.dir / f"{name}{number}" for name in ("big", "log", "names")}
                for path in got.values():
                    self.assertTrue(path.exists(), output)
                self.assertTrue(got["big"].read_bytes() == self.files["sub/big.bin"], output)
                self.assertEqual(got["log"].read_bytes(), b"texttext", output)
                self.assertEqual(got["names"].read_text().split(), ["big.bin"], output)
                self.assertRegex(output, r"-rw-r--r-- .* 8 .* log")
                self.assertRegex(output, r"(?m)^550 ")
        self.assertFalse([n for n in self.login("app", self.server).nlst("/") if n.startswith("ftp")])

    def test_ftp_ssl_over_tls(self):
        """Closes TLS connections without saying so. An upload that was cut off looks the same."""
        ftp = self.login("app", self.server)
        ftp.mkd("ssl")
        upload(ftp, "ssl/old", self.files["sub/big.bin"])
        tls = ["-z", "secure", "-z", "verify=1", "-z", f"cacert={self.server.cert}"]
        script = f"""\
open localhost {self.server.port}
user app "{PASSWORD}"
binary
cd ssl
get old old
put from/empty old
put from/many/1 new
quit
"""
        output = self.run_client("ftp-ssl", "-n", "-v", "-i", "-p", *tls, input=script)
        self.assertTrue((self.dir / "old").read_bytes() == self.files["sub/big.bin"], output)
        self.assertEqual(output.count("\n451 "), 2, output)
        self.assertEqual(ftp.nlst("ssl"), ["old"])
        self.assertEqual(ftp.size("ssl/old"), len(self.files["sub/big.bin"]))

    def test_lftp(self):
        for number, (tls, passive, sync) in enumerate(
            ((True, True, True), (True, False, True), (False, True, True), (True, True, False))
        ):
            with self.subTest(tls=tls, passive=passive, sync=sync):
                back = self.dir / f"back{number}"
                script = f"""
                    set cmd:fail-exit yes
                    set net:max-retries 1
                    set net:timeout 30
                    set ssl:ca-file {self.server.cert}
                    set ftp:ssl-allow {tls}
                    set ftp:ssl-force {tls}
                    set ftp:ssl-protect-data {tls}
                    set ftp:passive-mode {passive}
                    # Off: send commands without waiting for the replies to earlier ones.
                    set ftp:sync-mode {sync}
                    open -u "app,{PASSWORD}" ftp://localhost:{self.server.port}
                    mirror --reverse --parallel=3 from lftp{number}
                    mirror --parallel=3 lftp{number} {back}
                    rm -r lftp{number}
                """
                self.run_client("lftp", "--norc", "-c", script)
                self.assert_copied(back)
        self.assertFalse([n for n in self.login("app", self.server).nlst("/") if n.startswith("lftp")])

    def test_wget(self):
        ftp = self.login("app", self.server)
        for directory in ("wget", "wget/sub", "wget/many"):
            ftp.mkd(directory)
        for name, data in self.files.items():
            upload(ftp, f"wget/{name}", data)
        for scheme, options in (
            ("ftp", []),
            ("ftp", ["--no-passive-ftp"]),
            ("ftps", [f"--ca-certificate={self.server.cert}"]),
        ):
            with self.subTest(scheme=scheme, options=options):
                back = self.dir / f"{scheme}{len(options)}"
                url = f"{scheme}://localhost:{self.server.port}/wget/"
                self.run_client(
                    "wget", "--no-config", "-nv", "-4", "--tries=1", "--timeout=30", "--user=app",
                    f"--password={PASSWORD}", "-r", "-nH", "--cut-dirs=1", "-P", back, *options, url,
                )  # fmt: skip
                self.assert_copied(back)


class Permissions(TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = Server([
            {"name": "admin", "home": "/", "access": "full"},
            {"name": "user", "home": "/u", "access": "read_only", "rules": {
                "/inbox": ["list", "write"],
                "/inbox/drafts": "full",
                "/blind": ["write"],
                "/hidden": "none",
                "/hidden/shared": "read_only",
                "/bin": ["list", "write", "delete"],
            }},
        ])  # fmt: skip
        admin = cls.server.connect("admin")
        for path in ("pub", "pub/deep", "hidden/secret"):
            admin.mkd(f"/u/{path}")
        for path in ("pub/deep/f", "hidden/f", "hidden/shared/f", "inbox/f", "bin/f", "blind/f"):
            upload(admin, f"/u/{path}", b"data")
        cls.admin = admin

    @classmethod
    def tearDownClass(cls):
        cls.admin.close()
        cls.server.stop()

    def setUp(self):
        self.ftp = self.login("user")

    def test_inherited_read_only(self):
        self.assertEqual(download(self.ftp, "/pub/deep/f"), b"data")
        self.refused(upload, self.ftp, "/pub/deep/new", b"")
        self.refused(upload, self.ftp, "/pub/deep/f", b"", "APPE")
        self.refused(self.ftp.delete, "/pub/deep/f")
        self.refused(self.ftp.mkd, "/pub/new")
        self.refused(self.ftp.rmd, "/pub/deep")
        self.refused(self.ftp.rename, "/pub/deep/f", "/inbox/drafts/f")

    def test_shared_home_publication(self):
        """A sync client keeps reading while another account publishes a replacement."""
        publisher = self.login("admin", tls=True)
        publisher.cwd("/u/pub")
        self.ftp.cwd("/pub")
        upload(publisher, "report.bin", b"original")
        upload(publisher, "report.tmp", b"first\x00")
        upload(publisher, "report.tmp", b"second\xff", "APPE")
        expected = b"first\x00second\xff"
        self.assertEqual(publisher.size("report.tmp"), len(expected))
        self.assertEqual(download(self.ftp, "report.bin"), b"original")

        publisher.rename("report.tmp", "report.bin")
        self.assertEqual(download(self.ftp, "report.bin"), expected)
        self.assertNotIn("report.tmp", dict(self.ftp.mlsd()))
        for command in ("STOR", "APPE"):
            with self.subTest(command=command):
                self.assertRegex(self.refused(upload, self.ftp, "report.bin", b"unwanted", command), "^550 ")
                self.assertEqual(download(self.ftp, "report.bin"), expected)
        upload(publisher, "report.bin", b"!", "APPE")
        self.assertEqual(download(self.ftp, "report.bin"), expected + b"!")

    def test_upload_only(self):
        upload(self.ftp, "/inbox/new", b"x")
        self.assertIn("new", self.ftp.nlst("/inbox"))
        self.refused(download, self.ftp, "/inbox/new")
        self.refused(self.ftp.delete, "/inbox/new")
        upload(self.ftp, "/inbox/new", b"y", "APPE")
        self.assertEqual(download(self.admin, "/u/inbox/new"), b"xy")

    def test_nested_rule_adds_rights_back(self):
        upload(self.ftp, "/inbox/drafts/a", b"x")
        self.assertEqual(download(self.ftp, "/inbox/drafts/a"), b"x")
        self.ftp.rename("/inbox/drafts/a", "/inbox/a")
        self.refused(download, self.ftp, "/inbox/a")

    def test_blind_drop(self):
        upload(self.ftp, "/blind/new", b"x")
        self.refused(self.ftp.nlst, "/blind")
        upload(self.ftp, "/blind/f", b"+", "APPE")
        self.assertEqual(download(self.admin, "/u/blind/f"), b"data+")

    def test_hidden(self):
        self.assertEqual(self.ftp.nlst("/hidden"), ["shared"])
        self.assertEqual(download(self.ftp, "/hidden/shared/f"), b"data")
        self.ftp.cwd("/hidden")
        for path in ("/hidden/f", "/hidden/secret/x", "/hidden/absent"):
            self.refused(self.ftp.size, path)
            self.refused(download, self.ftp, path)
            self.refused(upload, self.ftp, path, b"")
        self.refused(self.ftp.cwd, "/hidden/secret")
        self.refused(self.ftp.nlst, "/hidden/*")

    def test_rename_cannot_reveal_a_file(self):
        self.refused(download, self.ftp, "/bin/f")
        self.refused(self.ftp.rename, "/bin/f", "/inbox/drafts/f")
        self.admin.mkd("/u/bin/d")
        upload(self.admin, "/u/bin/d/f", b"data")
        self.refused(self.ftp.rename, "/bin/d", "/inbox/drafts/d")
        self.assertEqual(self.ftp.nlst("/bin"), ["d", "f"])
        self.assertEqual(self.ftp.nlst("/inbox/drafts"), [])


class Security(TestCase):
    ACCOUNTS = [{"name": "app", "home": "/", "access": "full"}]

    def start(self, **kwargs):
        server = Server(self.ACCOUNTS, **kwargs)
        self.addCleanup(server.stop)
        return server

    def test_tls_required_by_default_ip_range(self):
        server = self.start(ip_ranges=[])
        self.refused(server.connect, "app")
        ftp = self.login("app", server, tls=True)
        data = random.randbytes(3 * MIB)
        upload(ftp, "f", data)
        self.assertTrue(download(ftp, "f") == data)

    def test_tls_required_by_account(self):
        accounts = [*self.ACCOUNTS, {**self.ACCOUNTS[0], "name": "modern", "require_tls": True}]
        server = Server(accounts)
        self.addCleanup(server.stop)
        upload(self.login("app", server), "f", b"plain")
        self.refused(server.connect, "modern")
        self.assertEqual(download(self.login("modern", server, tls=True), "f"), b"plain")

    def test_tls_required_by_port(self):
        server = self.start(security="starttls_required", tls={"require_session_reuse": True})
        self.refused(server.connect, "app")
        clear_data = self.login("app", server, tls=True)
        clear_data.prot_c()
        with self.assertRaises(ftplib.Error):
            clear_data.nlst()
        # curl resumes the TLS session for data connections; Python's client does not.
        url = f"ftp://localhost:{server.port}/dir/f"
        curl = ["curl", "-sS", "--ssl-reqd", "--cacert", server.cert, "-u", f"app:{PASSWORD}"]
        subprocess.run([*curl, "--ftp-create-dirs", "-T", "-", url], input=b"hi", check=True)
        result = subprocess.run([*curl, url], capture_output=True, check=True)
        self.assertEqual(result.stdout, b"hi")
        with self.assertRaises(ftplib.Error):
            self.login("app", server, tls=True).nlst()

    def test_auto_ban(self):
        ban = {"enabled": True, "max_failed_logins": 3, "minutes": 5}
        server = self.start(auto_ban=ban)
        server.connect("app").close()
        for name in ("app", "stranger", "app"):
            self.refused(server.connect, name, password="wrong")
        # A pause before refusing the right password would give it away.
        start = time.monotonic()
        self.refused(server.connect, "app")
        self.assertLess(time.monotonic() - start, 1)
        # Refusals during a ban cost nothing, so logging each one would let a client flood the log.
        with socket.create_connection((HOST, server.port), 10) as flood:
            flood.sendall(b"USER app\r\nPASS wrong\r\n" * 500)
            flood.shutdown(socket.SHUT_WR)
            while flood.recv(65536):
                pass
        server.stop()
        self.assertIn("address banned", server.output)
        self.assertLess(len(server.output.splitlines()), 50)

    def test_queued_quit_closes_the_connection(self):
        """Without an account, a client must not be able to leave connections open for ever."""
        ban = {"enabled": True, "max_failed_logins": 1, "minutes": 5}
        server = self.start(auto_ban=ban)
        self.refused(server.connect, "app", password="wrong")

        def replies(noops):
            """The codes of the replies, without the end if the server doesn't close the connection."""
            received = b""
            with socket.create_connection((HOST, server.port), 5) as client:
                client.sendall(b"USER app\r\nPASS wrong\r\n" + b"NOOP\r\n" * noops + b"QUIT\r\n")
                try:
                    while data := client.recv(65536):
                        received += data
                except TimeoutError:
                    return None
            return [line[:3] for line in received.decode().splitlines()]

        # The refusal must be ready just when the server gets to QUIT, so see how long it takes first.
        with concurrent.futures.ThreadPoolExecutor(16) as pool:
            refusals = [codes.index("530") for codes in pool.map(replies, [400] * 200) if codes and "530" in codes]
            self.assertTrue(refusals)
            stuck = list(pool.map(replies, [max(0, at - 2) for at in refusals])).count(None)
        self.assertEqual(stuck, 0)

    def test_password_flood(self):
        """One client's queued guesses must not hold up another client's login."""
        other = free_port()
        server = self.start(
            ports=[{"address": HOST, "port": free_port(), "security": "none"},
                   {"address": "::1", "port": other, "security": "none"}],
            ip_ranges=[{"name": "all", "addresses": [HOST, "::1"], "require_tls": False}],
        )
        with socket.create_connection(("::1", other), 10) as flood:
            flood.sendall(b"USER app\r\n" + b"PASS wrong\r\n" * 3000)
            time.sleep(0.3)
            start = time.monotonic()
            server.connect("app").close()
            self.assertLess(time.monotonic() - start, 1)

    def test_stalled_transfers_end(self):
        server = self.start(transfer_timeout_seconds=1)
        upload(self.login("app", server), "big", bytes(32 * MIB))
        silent, deaf = self.login("app", server), self.login("app", server)
        for ftp in (silent, deaf):
            ftp.voidcmd("TYPE I")
        sending = silent.transfercmd("STOR partial")
        sending.sendall(b"data")
        receiving = deaf.transfercmd("RETR big")
        for ftp, data in ((silent, sending), (deaf, receiving)):
            with data, self.assertRaisesRegex(ftplib.Error, "^426"):
                ftp.sock.settimeout(20)
                ftp.voidresp()
        self.assertEqual(self.login("app", server).nlst(), ["big"])

    def test_check_command(self):
        server = self.start()
        result = binary("--config", str(server.config), "check")
        self.assertEqual(result.returncode, 0, result.stderr)
        config = json.loads(server.config.read_text())
        config["tls"]["certificate_file"] = "/absent.pem"
        server.config.write_text(json.dumps(config))
        self.assertNotEqual(binary("--config", str(server.config), "check").returncode, 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--binary", default=OPTIONS.binary)
    parser.add_argument("--storage", choices=["local", "s3"], default="local")
    parser.add_argument("--require-clients", action="store_true", help="fail if a client is missing")
    OPTIONS, rest = parser.parse_known_args()
    unittest.main(argv=[sys.argv[0], *rest])
