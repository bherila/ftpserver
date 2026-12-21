# Specification

| Document | Covers |
|---|---|
| [Overview](overview.md) | Purpose, scope, architecture and limits |
| [Configuration](configuration.md) | Every setting, its default and its validation |
| [Protocol](protocol.md) | FTP commands, connection modes, concurrency and TLS |
| [Access control](access-control.md) | Logins, address ranges, bans, homes and permissions |
| [Storage](storage.md) | Local and S3 storage, and what each guarantees |
| [Operations](operations.md) | Installation, firewall, certificates, logs and backups |
| [Development](development.md) | Building, testing, CI and releases |

"Must" marks behavior that the tests check or the code enforces. The code and these documents
change together: a pull request that changes behavior updates the matching document.
