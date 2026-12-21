# ftpserver

A small FTP and FTPS server for applications that still need FTP. One binary, one YAML file, no
database.

- Plain FTP and explicit FTPS, with TLS required unless you allow plain FTP for an address
- Many connections and transfers at once
- Home directories that can be separate, shared or nested
- Permissions per directory, inherited by everything below
- Login rules by address, and automatic bans after failed logins
- Files in a local directory, or in S3-compatible storage such as Garage or Cloudflare R2

It does not do SFTP, which is a different protocol that runs over SSH.

## Quick start

Download a Linux binary from the [releases](https://github.com/bherila/ftpserver/releases), or
build one with `cargo build --release`. Then:

```sh
cp ftpserver.example.yaml ftpserver.yaml       # then edit it
./ftpserver hash-password                      # for each account
./ftpserver check
./ftpserver
```

A minimal configuration, with TLS required for everyone:

```yaml
ports:
  - port: 21
tls:
  certificate_file: /etc/ftpserver/fullchain.pem
  private_key_file: /etc/ftpserver/privkey.pem
passive:
  host: ftp.example.test
storage:
  type: local
  path: /var/lib/ftpserver
accounts:
  - name: app
    password_hash: "$argon2id$..."
    home: /app
    access: full
```

## Documentation

The full specification is in [docs](docs/README.md). To install on a server, see
[Operations](docs/operations.md).

Contributors and coding agents should read [AGENTS.md](AGENTS.md).

## License

[MIT](LICENSE)
