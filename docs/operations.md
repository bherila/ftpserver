# Operations

## Requirements

- Linux on x86-64 or ARM64. Release binaries are static and have no dependencies.
- 512 MB of memory is enough for local storage, or for about 20 simultaneous uploads to S3. The
  server uses about 30 MB when idle.
- A public IPv4 address, for most older clients.

## Installation

```sh
sudo install -m 755 ftpserver /usr/local/bin/
sudo useradd --system --shell /usr/sbin/nologin ftpserver
sudo install -d -m 750 -o root -g ftpserver /etc/ftpserver
sudo install -m 640 -o root -g ftpserver ftpserver.yaml /etc/ftpserver/
sudo install -m 644 deploy/ftpserver.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now ftpserver
```

The service creates `/var/lib/ftpserver` for local storage, runs without root, and checks the
configuration before each start. It allows writing only there, so using another `storage.path`
also needs a `ReadWritePaths=` line in the service file.

For S3 credentials, put `NAME=value` lines in `/etc/ftpserver/ftpserver.env`, with mode 600.

## Firewall

Open these to the clients, in the cloud provider's firewall as well as on the machine:

- each port in `ports`, normally TCP 21;
- the whole `passive.ports` range, TCP 50000-50100 by default.

Set `passive.host` to the public address.

## Certificates

Any PEM certificate works. The server reads it at startup, so it must be restarted after each
renewal. With Certbot, save this as an executable file in `/etc/letsencrypt/renewal-hooks/deploy/`:

```sh
#!/bin/sh
set -e
install -m 640 -g ftpserver "$RENEWED_LINEAGE/fullchain.pem" /etc/ftpserver/fullchain.pem
install -m 640 -g ftpserver "$RENEWED_LINEAGE/privkey.pem" /etc/ftpserver/privkey.pem
systemctl restart ftpserver
```

## Changing the configuration

```sh
ftpserver hash-password            # type the password, then Enter
sudo systemctl restart ftpserver   # refuses to start if the configuration is invalid
```

On shutdown, running transfers get 20 seconds to finish. Typing a password at a terminal shows it
on screen; pipe it from a password manager to avoid that.

## Logs

Logs go to standard error, and so to `journalctl -u ftpserver`. They record logins, refusals with
the reason and address, transfers and errors, but not passwords or file contents. Set the
`RUST_LOG` environment variable to `debug` for more.

## Backups

Back up `/etc/ftpserver` and, with local storage, `/var/lib/ftpserver/files`. There is no other
state.

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| Login works, but listing hangs | `passive.host` is not the public address, or the passive ports are closed |
| `530` with the right password | The address needs TLS, is not allowed, or is banned. The log says which; for a ban, look for the earlier `address banned` line |
| FTPS login works, but transfers fail | The client cannot resume TLS sessions. Set `require_session_reuse: false` |
| FTPS never connects | The client uses implicit FTPS, or only TLS 1.0 or 1.1 |
