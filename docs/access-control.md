# Access control

A login must pass each of these in turn. A client is told only that the login failed; the log
gives the reason, except as noted under [Passwords and bans](#passwords-and-bans).

1. The address is not banned.
2. The address range allows it, over this kind of connection.
3. The account exists, is active, and the password is right.
4. The address is in the account's `allowed_ips`, if it has any.
5. The connection uses TLS, unless the account has `require_tls: false`.

## Address ranges

The most specific matching range decides, whatever the order in the file: `10.0.0.5` beats
`10.0.0.0/8`, which beats `0.0.0.0/0`.

- With no `ip_ranges`, every address may log in and TLS is required.
- With any `ip_ranges`, an address in none of them is refused.
- An IPv4 client on an IPv6 listener is treated as its IPv4 address.

## Plain FTP

Plain FTP sends the password and files unencrypted. It works only if the address range **and** the
account both have `require_tls: false`, so allowing it for one old device does not allow it for
other accounts at the same address. Give such an account an `allowed_ips` list as well, so that a
password seen on the network is not usable from elsewhere, and only the rights it needs:

```yaml
ip_ranges:
  - name: Internet
    addresses: [0.0.0.0/0, "::/0"]
  - name: Phone system
    addresses: [198.51.100.10]
    require_tls: false
accounts:
  - name: phone-system
    password_hash: "$argon2id$..."
    home: /voicemail
    access: [list, write]
    require_tls: false
    allowed_ips: [198.51.100.10]
```

Other clients can use FTPS on the same port, with `security: starttls_optional`.

A range or account that requires TLS refuses the login, but a client that tries anyway has already sent its
password in the clear. Only `starttls_required` refuses before the password is sent.

## Passwords and bans

- Passwords are stored as Argon2 hashes and are never logged.
- Unknown accounts take as long to refuse as wrong passwords.
- At most two passwords are checked at a time, which bounds the memory an attack can use, and only
  one per client address, so a single client cannot hold up everyone else's logins. An attacker with
  thousands of addresses still can: every address with a guess waiting adds one check to the queue.
  Where the clients' addresses are known, allow only those in the firewall.
- An address can have 100 logins at once, counting the one being checked. More are refused without
  a log entry.
- After `max_failed_logins` failures, the address is refused, even with the right password, until
  `minutes` have passed without another failure. The password is not checked, so the refusal does
  not reveal whether it was right.
- A successful login clears the address's failures for that account, but not for other accounts.
- An IPv6 `/64` network counts as one address, so clients in the same network share its limits and
  bans.
- Bans apply to all ports, are kept in memory, and end on restart. They also end early if failures
  from 100,000 other addresses fill the table.
- The log records the start of a ban and the addresses it covers, but not the logins refused during
  it.

## Home directories

`home` is the storage directory that an account sees as `/`. An account must not be able to reach
anything outside it: `..` stops at the home.

Homes can be separate, shared or nested in any combination:

| Account | Home | Sees `/clients/acme/inbox/a.txt` as |
|---|---|---|
| `admin` | `/` | `/clients/acme/inbox/a.txt` |
| `acme` | `/clients/acme` | `/inbox/a.txt` |
| `phone-system` | `/clients/acme/inbox` | `/a.txt` |

- All accounts see the same files. A change by one is visible to the others at once.
- Rights belong to an account, not to a directory. A rule on `acme` does not limit `admin`.
- Homes are created at startup, so they appear to accounts above them even while empty.
- An account can always log in to its home, even if another account deleted the directory.

## Rights

| Right | Allows |
|---|---|
| `list` | Seeing what a directory contains |
| `read` | Downloading |
| `write` | Uploading, replacing and appending to files, and creating directories |
| `delete` | Deleting files and empty directories, and moving things away |

`access` and each rule take a list of rights, or a name for a common set:

| Name | Rights |
|---|---|
| `none` | none |
| `read_only` | `list`, `read` |
| `full` | `list`, `read`, `write`, `delete` |

An account with any right on a directory can ask for the size and date of a file in it by name
(`SIZE`, `MDTM`, `MLST`), even without `list`. Appending and renaming need this. An account that
must not learn whether a file exists needs `none`.

`write` includes replacing an existing file. There is no right for creating only.

## Inheritance

`access` applies to the home and everything below it. A rule applies to its directory and
everything below that. The nearest rule at or above a path decides, and **replaces** what would
have been inherited; rights are not added together.

```yaml
home: /clients/acme
access: read_only
rules:
  /inbox: [list, write]
  /inbox/drafts: full
  /internal: none
  /internal/shared: read_only
```

| Path | Rights | From |
|---|---|---|
| `/reports/2026/q1.pdf` | `list`, `read` | `access` |
| `/inbox/new/file` | `list`, `write` | `/inbox` |
| `/inbox/drafts/file` | all | `/inbox/drafts` |
| `/internal/file` | none | `/internal` |
| `/internal/shared/file` | `list`, `read` | `/internal/shared` |

- Rule paths are relative to the home, name directories, and are case-sensitive.
- Something an account has no rights to does not appear in listings, and is reported as not found.
- A directory without rights stays passable if a rule below it grants some. Here `/internal` lists
  only `shared`.
- Directories named in rules that grant something are created at startup.

## Moving files

Renaming needs `delete` at the old path and `write` at the new one. It must not reveal anything: a
file the account cannot `read` cannot be moved to where it could.

For a directory, this is checked for everything inside it before anything is moved. If one item is
refused, nothing changes.
