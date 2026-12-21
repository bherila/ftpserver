# Configuration

One YAML file, `ftpserver.yaml` in the working directory unless `--config` names another. Start
from [`ftpserver.example.yaml`](../ftpserver.example.yaml). Changes take effect on restart.

The server must refuse to start if a key is unknown or misspelled, a value is invalid, or the
settings would leave nobody able to log in. `ftpserver check` makes the same checks, and also
loads the certificate and lists the storage.

## Commands

| Command | Does |
|---|---|
| `ftpserver [run]` | Runs the server |
| `ftpserver check` | Validates everything, then exits with status 0 or 1 |
| `ftpserver hash-password` | Reads a password from standard input and prints its hash |

## Top level

| Key | Default | Meaning |
|---|---|---|
| `welcome_message` | `FTP server ready` | Greeting sent on connection. One line |
| `ports` | required | Listeners. At least one |
| `tls` | none | Certificate. Required unless every port has `security: none` |
| `passive` | see below | Passive mode data connections |
| `active_mode` | `false` | Also accept `PORT` and `EPRT` |
| `idle_timeout_seconds` | `600` | Closes a control connection that has been idle this long |
| `transfer_timeout_seconds` | `300` | Ends a transfer when the client neither sends nor accepts data for this long |
| `ip_ranges` | everyone, TLS required | Who may connect, and whether they need TLS |
| `auto_ban` | on | Blocks addresses after failed logins |
| `storage` | required | Where files are kept |
| `accounts` | required | Who can log in. At least one |

## `ports[]`

| Key | Default | Meaning |
|---|---|---|
| `port` | required | TCP port. Must not be inside `passive.ports` |
| `address` | `0.0.0.0` | Local address to listen on. `::` for IPv6 |
| `security` | `starttls_required` | See below |

| `security` | Plain FTP | Explicit FTPS |
|---|---|---|
| `none` | Yes | No |
| `starttls_optional` | Yes | Yes |
| `starttls_required` | No | Yes, for control and data connections |

`ip_ranges` applies as well: a port that offers plain FTP still refuses a plain login from an
address whose range requires TLS, or to an account that does.

## `tls`

| Key | Default | Meaning |
|---|---|---|
| `certificate_file` | required | PEM file with the certificate and any intermediates |
| `private_key_file` | required | PEM file with the private key |
| `require_session_reuse` | `false` | Data connections must resume the control connection's TLS session |

`require_session_reuse: true` stops another machine from taking over a data connection. It is off
because many older FTPS clients cannot do it. Data connections must come from the same address as
the control connection either way.

## `passive`

| Key | Default | Meaning |
|---|---|---|
| `host` | the address the client connected to | Public IPv4 address or DNS name to advertise |
| `ports` | `50000-50100` | Port range, from 1024 up |

Set `host` whenever the machine's own address differs from its public one, as on most cloud
machines. Otherwise logins work but listings and transfers hang.

## `ip_ranges[]`

| Key | Default | Meaning |
|---|---|---|
| `name` | required | Label for the reader |
| `addresses` | required | IP addresses and CIDR blocks |
| `allow` | `true` | Whether these addresses may log in |
| `require_tls` | `true` | Whether they must use FTPS. If `false`, accounts can still require it |

See [Access control](access-control.md#address-ranges) for how a range is chosen.

## `auto_ban`

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | |
| `max_failed_logins` | `5` | Failures from one address, not counting those before a successful login to the same account |
| `minutes` | `15` | How long the address stays blocked after its last failure. Logins refused during a ban do not extend it |

## `storage`

Local directory:

| Key | Meaning |
|---|---|
| `type` | `local` |
| `path` | Absolute path of an existing directory that the server's user owns |

S3-compatible service:

| Key | Meaning |
|---|---|
| `type` | `s3` |
| `endpoint` | URL of the service, without the bucket |
| `region` | `auto` for Cloudflare R2; `s3_region` from the server's settings for Garage |
| `bucket` | One existing bucket |
| `access_key_id`, `secret_access_key` | Credentials that can list, read, write and delete |

A credential written as exactly `${NAME}` is read from that environment variable. A missing
variable is an error.

## `accounts[]`

| Key | Default | Meaning |
|---|---|---|
| `name` | required | Login name. Unique and case-sensitive |
| `password_hash` | required | From `ftpserver hash-password` (Argon2) |
| `active` | `true` | `false` refuses logins but keeps the settings |
| `require_tls` | `true` | `false` permits plain FTP, where `ip_ranges` permits it too |
| `home` | required | Storage directory that the account sees as `/` |
| `access` | required | Rights on the home and everything below it |
| `rules` | none | Rights for directories below the home |
| `allowed_ips` | anywhere `ip_ranges` permits | Addresses this account may log in from |

`home`, `access` and `rules` are described in [Access control](access-control.md#home-directories).
