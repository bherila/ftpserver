# Protocol

The protocol itself is implemented by [libunftp](https://github.com/Cloudinvoke/libunftp). This
document describes what clients can rely on.

## Commands

| Area | Commands |
|---|---|
| Login | `USER`, `PASS`, `QUIT` |
| TLS | `AUTH TLS`, `PBSZ`, `PROT` |
| Navigation | `PWD`, `CWD`, `CDUP` |
| Listing | `LIST`, `NLST`, `MLSD`, `MLST`, `STAT`, `SIZE`, `MDTM` |
| Transfer | `RETR`, `STOR`, `STOU`, `APPE`, `ABOR` |
| Changes | `DELE`, `RNFR`, `RNTO`, `MKD`, `RMD` |
| Data connections | `PASV`, `EPSV`, and `PORT`, `EPRT` when `active_mode` is on |
| Other | `TYPE`, `MODE`, `STRU`, `FEAT`, `OPTS`, `SYST`, `HELP`, `NOOP`, `ALLO` |

Files are transferred byte for byte. `TYPE A` is accepted, but line endings are not converted.

## Listings

- `LIST` uses the Unix `ls -l` format. Permission letters reflect the account's rights.
- Entries are sorted by name.
- `*` and `?` work in the last part of a path, as in `NLST *.csv`. No match gives an empty list.
- Listing a file gives just that file. Listing something that does not exist is an error (`550`).
- On S3, directories have no modification time and show `Jan 01 1970`.

## Concurrent connections

- Any number of clients may be connected, including several on the same account.
- Transfers on different connections run at the same time, in both directions.
- One control connection carries one transfer at a time, as FTP defines. Clients that transfer in
  parallel open several connections.
- A port from `passive.ports` is taken only from the client's request until it connects, so the
  range does not limit how many transfers run. The default of 101 suits most uses.
- If two clients upload the same path, each upload is kept separate and the last to finish wins.
  Parts of the two are never mixed. Appends to the same file at the same time are not isolated.

The end-to-end tests hold 40 clients mid-transfer at the same moment, first uploading and then
downloading, over a mix of FTP and FTPS, and verify every file.

## Uploads

- An upload that fails must leave any existing file of that name unchanged.
- A transfer whose client goes silent must end with `426` after `transfer_timeout_seconds`. A client
  that loses power or its network would otherwise hold the transfer open forever.
- A new file appears only once its upload has finished.
- Over plain FTP, a sender that closes its data connection normally has finished as far as the
  protocol can tell. Clients that need certainty should upload under a temporary name, compare
  `SIZE`, and then rename.
- Over TLS, a sender must close the TLS connection properly. If it does not, the upload fails with
  `451`, because a connection that broke looks the same. The old `ftp-ssl` command never does, so it
  can only download over TLS.
- `APPE` creates the file if it does not exist. If the existing size cannot be determined, the
  append must fail (`451`) rather than replace the file.

## Resuming transfers

`REST` is refused with `502`, so a client starts an interrupted transfer again from the beginning.

The reason is a fault in libunftp 0.27.2: it forgets a restart offset only after a transfer that
succeeds. After a failed one, the next ordinary upload would be written at the old offset. `REST`
can be enabled once that is fixed.

## TLS

- Clients connect normally and upgrade with `AUTH TLS`. Implicit FTPS is not supported.
- TLS 1.2 is used. Clients that accept only TLS 1.3 cannot connect.
- On a `starttls_optional` port, a client that logs in over TLS can still choose unencrypted data
  connections (`PROT C`). Use `starttls_required` to prevent that.

## Active mode

With `active_mode: true`, the server connects back to the client for each transfer. Firewalls and
address translation on the client's side usually block this, so passive mode is preferred.
