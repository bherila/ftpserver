# Overview

## Purpose

A small FTP server for applications that still need FTP. It runs as one always-on process on a
small Linux machine, needs no database, and is configured by one YAML file.

## Scope

Version 0.1 includes:

- plain FTP and explicit FTPS (`AUTH TLS`), on any number of ports;
- passive mode, and optionally active mode;
- many connections and transfers at once;
- accounts whose home directories may be separate, shared or nested;
- permissions per directory, inherited by everything below;
- login rules by client address, and automatic bans after failed logins;
- storage in a local directory, or optionally in S3-compatible object storage.

It does not include:

- **SFTP.** That is file transfer over SSH, a different protocol.
- **Implicit FTPS** (port 990, where TLS starts immediately). Clients must support explicit FTPS.
- **TLS 1.0 and 1.1.** FTPS connections use TLS 1.2.
- **Resuming a transfer from an offset** (`REST`). See [Protocol](protocol.md#resuming-transfers).
- Anonymous logins, quotas, a web interface, or changing settings without a restart.

## Architecture

```text
FTP client ── control connection ──> ports[]            one listener per configured port
           ── data connections ────> passive.ports          │
                                                            ▼
                                     libunftp: FTP protocol, TLS, sessions
                                        │                      │
                                        ▼                      ▼
                                     auth.rs                storage.rs
                                     addresses, passwords   permissions, paths, files
                                                               │
                                                               ▼
                                                     OpenDAL: local directory or S3
```

| Source file | Responsibility |
|---|---|
| `src/main.rs` | Command line, startup and shutdown |
| `src/config.rs` | Reading and validating the configuration |
| `src/auth.rs` | Address ranges, passwords and accounts |
| `src/throttle.rs` | Bans and login limits per client address |
| `src/access.rs` | Rights and how they are inherited |
| `src/paths.rs` | Turning client paths into safe storage paths |
| `src/storage.rs` | File operations on either kind of storage |

## Why a long-running process

FTP opens a new connection for every transfer, normally on a range of ports, next to a control
connection that stays open. Platforms that only run code per HTTP request cannot host it.

## Limits

| Limit | Value |
|---|---|
| Path, including the home | 1023 bytes |
| One file or directory name | 255 bytes |
| Connections and transfers at once | Set by memory and the system's open file limit |
| File size, local storage | Set by the file system |
| File size, S3 | About 78 GiB (10,000 parts of 8 MiB) |
