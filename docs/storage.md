# Storage

Clients see the same behavior with either kind of storage. The differences are in durability,
speed and what happens when something fails halfway.

| | Local directory | S3-compatible |
|---|---|---|
| Files live | On the server's disk | In the bucket; the server keeps no files |
| Upload | Synced to disk, then moved into place | Visible when the upload completes |
| Append | Adds to the file | Rewrites the file, so it slows with size |
| Rename a file | Atomic | Copy, then delete |
| Rename a directory | Atomic | Copies every file, then deletes them |
| Memory per upload | Under 10 MiB | About 16 MiB |
| Backups | Yours to arrange | Whatever the service provides |

Local storage is the simpler choice. S3 is worth it when files must outlive the machine, or when
other software uses the same bucket.

## Rules for both

- Names must not contain control characters. Paths are limited to 1023 bytes and names to 255.
- A directory must not disappear when its last file is deleted or moved away.
- `RMD` removes only empty directories.
- Renaming over an existing file replaces it. Renaming over a directory is refused.
- Nothing is overwritten by a directory rename.

## Local directory

```text
/var/lib/ftpserver/
├── files/             what clients see
└── partial-uploads/   unfinished uploads, cleared at startup
```

- The directory must belong to the server's user, and only one server may use it.
- Both subdirectories must be on the same file system, so that a finished upload can be moved into
  place in one step.
- An append writes straight to the file. If the connection breaks, what had arrived stays.
- Use a case-sensitive file system, the normal kind on Linux. On a case-insensitive one, a
  different spelling of a path would avoid its access rule.
- Symbolic links inside `files/` are followed, including out of it. Clients cannot create them, but
  an administrator can.

## S3-compatible services

Tested automatically with Garage. Cloudflare R2, Amazon S3 and others offer the same operations.
Any service must support `ListObjectsV2`, multipart uploads and `CopyObject`.

- **Layout.** The object key is the path, so `/clients/acme/a.txt` is stored as
  `clients/acme/a.txt`.
- **Directories.** S3 has none. An empty object whose key ends in `/` marks one, and any key below
  a path also makes it a directory. Files put in the bucket by other tools therefore show up.
- **Renames.** Files are deleted from the old place only after everything has been copied. A
  failure can leave copies in both places, but does not lose files. Large directories take time,
  and a client may give up waiting.
- **Unfinished uploads.** They are discarded when a transfer fails. After a crash, parts can
  remain, invisible but billed. Set a lifecycle rule to abort incomplete multipart uploads.
- **Retries.** Requests that fail for a temporary reason are retried up to four times.
- **Unreachable names.** Keys that FTP cannot name, such as those containing `//`, are not listed.

## Changing storage

There is no built-in migration. Stop the server, copy the contents of `files/` to the root of the
bucket or the other way round, change `storage`, and start it again. Empty directories may be lost
on the way to S3; homes and rule directories are created again at startup.
