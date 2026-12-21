//! Presents a local directory or an S3 bucket as an FTP file system.
//!
//! Object storage has no real directories, append or rename, so on S3:
//! - a directory exists if it has an empty `name/` marker object or anything below it;
//! - append rewrites the object: the existing bytes are copied into a new upload;
//! - rename copies and then deletes, and is therefore not atomic.

use crate::{access::Rights, auth::User, config, paths};
use anyhow::{Context, Result as AnyResult, ensure};
use async_trait::async_trait;
use futures_util::TryStreamExt;
use opendal::{
    EntryMode, Operator, Writer,
    layers::{RetryLayer, TimeoutLayer},
    services::{Fs, S3},
};
use std::{
    fmt::Debug,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};
use tokio_util::compat::FuturesAsyncReadCompatExt;
use tracing::warn;
use unftp_core::storage::{
    Error, ErrorKind, Fileinfo, Metadata, Permissions, Result, StorageBackend,
};

/// Multipart size. S3 allows 10,000 parts, so this caps a file at about 78 GiB.
const PART_BYTES: usize = 8 * 1024 * 1024;
/// S3 refuses to copy more than 5 GiB in one request; larger objects are copied in parts.
const COPY_PART_BYTES: usize = 512 * 1024 * 1024;
const BUFFER_BYTES: usize = 128 * 1024;

/// Subdirectories of a local storage path. Unfinished uploads stay out of the served tree, on
/// the same file system so that they can be moved into place in one step.
const LOCAL_FILES: &str = "files";
const LOCAL_PARTIAL: &str = "partial-uploads";

pub fn connect(storage: &config::Storage) -> AnyResult<Operator> {
    let op = match storage {
        config::Storage::Local { path } => {
            ensure!(
                path.is_absolute() && path.is_dir(),
                "storage path {} must be an existing directory, given as an absolute path",
                path.display()
            );
            let dir = |name| path.join(name).to_string_lossy().into_owned();
            Operator::new(
                Fs::default()
                    .root(&dir(LOCAL_FILES))
                    .atomic_write_dir(&dir(LOCAL_PARTIAL)),
            )
        }
        config::Storage::S3 {
            endpoint,
            region,
            bucket,
            access_key_id,
            secret_access_key,
        } => Operator::new(
            S3::default()
                .bucket(bucket)
                .endpoint(endpoint)
                .region(region)
                .access_key_id(&access_key_id.0)
                .secret_access_key(&secret_access_key.0)
                .disable_config_load()
                .disable_ec2_metadata(),
        ),
    };
    Ok(op
        .context("storage settings")?
        .layer(
            TimeoutLayer::new()
                .with_timeout(Duration::from_secs(300))
                .with_io_timeout(Duration::from_secs(120)),
        )
        .layer(RetryLayer::new().with_max_times(4).with_jitter()))
}

/// Removes what a crash or power cut left behind. S3 services expire these themselves.
pub fn discard_partial_uploads(storage: &config::Storage) -> AnyResult<()> {
    if let config::Storage::Local { path } = storage {
        for entry in std::fs::read_dir(path.join(LOCAL_PARTIAL))? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                std::fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

/// Creates homes and reachable rule directories, so that an account whose home contains them
/// sees them even while they are empty.
pub async fn create_account_dirs<'a>(
    op: &Operator,
    users: impl Iterator<Item = &'a User>,
) -> AnyResult<()> {
    let dirs: std::collections::BTreeSet<String> = users
        .flat_map(|user| {
            std::iter::once(user.home.clone()).chain(
                user.access
                    .granted_dirs()
                    .map(|dir| paths::join(&user.home, dir)),
            )
        })
        .filter(|key| !key.is_empty())
        .collect();
    for key in dirs {
        if !prefix_exists(op, &key).await? {
            op.create_dir(&format!("{key}/")).await?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Meta {
    len: u64,
    is_dir: bool,
    modified: Option<SystemTime>,
    rights: Rights,
}

impl Meta {
    fn new(meta: &opendal::Metadata, rights: Rights) -> Meta {
        let is_dir = meta.mode() == EntryMode::DIR;
        Meta {
            len: if is_dir { 0 } else { meta.content_length() },
            is_dir,
            modified: meta.last_modified().map(Into::into),
            rights,
        }
    }

    fn dir(rights: Rights) -> Meta {
        Meta {
            len: 0,
            is_dir: true,
            modified: None,
            rights,
        }
    }
}

impl Metadata for Meta {
    fn len(&self) -> u64 {
        self.len
    }
    fn is_dir(&self) -> bool {
        self.is_dir
    }
    fn is_file(&self) -> bool {
        !self.is_dir
    }
    fn is_symlink(&self) -> bool {
        false
    }
    fn modified(&self) -> Result<SystemTime> {
        // Directories have no time in S3. Older clients cannot parse a listing without one.
        Ok(self.modified.unwrap_or(SystemTime::UNIX_EPOCH))
    }
    fn uid(&self) -> u32 {
        0
    }
    fn gid(&self) -> u32 {
        0
    }
    fn permissions(&self) -> Permissions {
        let read = if self.is_dir {
            Rights::LIST
        } else {
            Rights::READ
        };
        let mut mode = 0;
        if self.rights.has(read) {
            mode |= if self.is_dir { 0o555 } else { 0o444 };
        }
        if self.rights.has(Rights::WRITE) {
            mode |= 0o200;
        }
        Permissions(mode)
    }
}

fn fail(kind: ErrorKind, message: impl Into<String>) -> Error {
    Error::new(kind, message.into())
}

fn denied() -> Error {
    fail(
        ErrorKind::PermissionDenied,
        "not permitted by the account's access rules",
    )
}

fn missing() -> Error {
    fail(
        ErrorKind::PermanentFileNotAvailable,
        "no such file or directory",
    )
}

fn exists() -> Error {
    fail(ErrorKind::PermanentFileNotAvailable, "already exists")
}

fn stalled() -> Error {
    fail(ErrorKind::ConnectionClosed, "the client stopped responding")
}

fn storage_error(err: opendal::Error) -> Error {
    let kind = match err.kind() {
        opendal::ErrorKind::NotFound => ErrorKind::PermanentFileNotAvailable,
        // The bucket credentials were refused, which is our problem and not the client's.
        _ => ErrorKind::LocalError,
    };
    Error::new(kind, err)
}

/// A client path checked for safety: `rel` is what access rules use, `key` is in the bucket.
struct Target {
    rel: String,
    key: String,
    rights: Rights,
}

fn target(user: &User, path: &Path) -> Result<Target> {
    let bad_name = || fail(ErrorKind::FileNameNotAllowedError, "file name not allowed");
    let rel = path
        .to_str()
        .and_then(paths::normalize)
        .ok_or_else(bad_name)?;
    let key = paths::join(&user.home, &rel);
    // One byte is kept for a directory marker's trailing slash.
    if key.len() >= paths::MAX_KEY_BYTES
        || key
            .split('/')
            .any(|name| name.len() > paths::MAX_NAME_BYTES)
    {
        return Err(bad_name());
    }
    let rights = user.access.at(&rel);
    Ok(Target { rel, key, rights })
}

/// True for a local directory, false for S3, whose directories and renames are imitated.
fn has_real_dirs(op: &Operator) -> bool {
    op.info().capability().rename()
}

fn is_missing(err: &opendal::Error) -> bool {
    use opendal::ErrorKind::{IsADirectory, NotADirectory, NotFound};
    matches!(err.kind(), NotFound | NotADirectory | IsADirectory)
}

/// Whether `key` is a directory: on S3, anything below it, including a directory marker.
async fn prefix_exists(op: &Operator, key: &str) -> opendal::Result<bool> {
    if has_real_dirs(op) {
        return match op.stat(key).await {
            Ok(meta) => Ok(meta.mode() == EntryMode::DIR),
            Err(err) if is_missing(&err) => Ok(false),
            Err(err) => Err(err),
        };
    }
    let mut entries = op
        .lister_with(&format!("{key}/"))
        .recursive(true)
        .limit(1)
        .await?;
    Ok(entries.try_next().await?.is_some())
}

/// One of these is created for each client session.
#[derive(Debug)]
pub struct Bucket {
    op: Operator,
    /// A client can vanish without the connection ever reporting it. This frees such transfers.
    transfer_timeout: Duration,
    /// A path whose last lookup failed for a reason other than not existing. See `put`.
    failed_lookup: Mutex<Option<String>>,
}

impl Bucket {
    pub fn new(op: Operator, transfer_timeout: Duration) -> Bucket {
        Bucket {
            op,
            transfer_timeout,
            failed_lookup: Mutex::new(None),
        }
    }

    async fn is_dir(&self, target: &Target) -> Result<bool> {
        // A home always exists, even before anything has been stored in it.
        Ok(target.rel.is_empty()
            || prefix_exists(&self.op, &target.key)
                .await
                .map_err(storage_error)?)
    }

    /// The object at `key`, or `None` if there is no such file.
    async fn file(&self, key: &str) -> Result<Option<opendal::Metadata>> {
        if key.is_empty() {
            return Ok(None);
        }
        match self.op.stat(key).await {
            Ok(meta) => Ok(meta.is_file().then_some(meta)),
            Err(err) if is_missing(&err) => Ok(None),
            Err(err) => Err(storage_error(err)),
        }
    }

    async fn lookup(&self, user: &User, target: &Target) -> Result<Meta> {
        if !target.rights.is_none()
            && !target.rel.is_empty()
            && let Some(meta) = self.file(&target.key).await?
        {
            return Ok(Meta::new(&meta, target.rights));
        }
        if user.access.visible(&target.rel) && self.is_dir(target).await? {
            return Ok(Meta::dir(target.rights));
        }
        Err(missing())
    }

    /// Writes a marker for the directory containing `key`, so that it does not vanish along
    /// with its last file.
    async fn keep_parent(&self, key: &str) -> Result<()> {
        match paths::parent(key) {
            Some(parent) if !parent.is_empty() => self
                .op
                .create_dir(&format!("{parent}/"))
                .await
                .map_err(storage_error),
            _ => Ok(()),
        }
    }

    /// Copies a file. S3 only.
    async fn copy(&self, from: &str, to: &str) -> Result<()> {
        self.op
            .copy_with(from, to)
            .chunk(COPY_PART_BYTES)
            .await
            .map(|_| ())
            .map_err(storage_error)
    }

    async fn list_dir(&self, user: &User, dir: &Target) -> Result<Vec<Fileinfo<PathBuf, Meta>>> {
        let prefix = if dir.key.is_empty() {
            String::new()
        } else {
            format!("{}/", dir.key)
        };
        let can_list = dir.rights.has(Rights::LIST);
        if has_real_dirs(&self.op) && !self.is_dir(dir).await? {
            return Err(missing());
        }
        let mut entries = self.op.lister(&prefix).await.map_err(storage_error)?;
        let mut found = dir.rel.is_empty() || has_real_dirs(&self.op);
        let mut files = Vec::new();
        while let Some(entry) = entries.try_next().await.map_err(storage_error)? {
            found = true;
            let Some(name) = entry.path().strip_prefix(&prefix) else {
                continue;
            };
            let name = name.trim_end_matches('/');
            // Skip the directory's own marker, and keys written by other tools that FTP cannot
            // name.
            if paths::normalize(name).as_deref() != Some(name) || name.is_empty() {
                continue;
            }
            let rel = paths::join(&dir.rel, name);
            let is_dir = entry.metadata().mode() == EntryMode::DIR;
            let show = if can_list {
                user.access.visible(&rel)
            } else {
                is_dir && user.access.visible(&rel)
            };
            if show {
                files.push(Fileinfo {
                    path: PathBuf::from(name),
                    metadata: Meta::new(entry.metadata(), user.access.at(&rel)),
                });
            }
        }
        if !found {
            return Err(missing());
        }
        // A key can exist both as a file and as a prefix. FTP can only show one of them.
        files.sort_by(|a, b| (&a.path, !a.metadata.is_dir).cmp(&(&b.path, !b.metadata.is_dir)));
        files.dedup_by(|a, b| a.path == b.path);
        Ok(files)
    }

    async fn upload<R: AsyncRead + Unpin>(
        &self,
        writer: &mut Writer,
        key: &str,
        input: &mut R,
        keep: u64,
    ) -> Result<u64> {
        if keep > 0 {
            let mut existing = self
                .op
                .reader(key)
                .await
                .map_err(storage_error)?
                .into_futures_async_read(0..keep)
                .await
                .map_err(storage_error)?
                .compat();
            let copied = self.pump(&mut existing, writer).await?;
            if copied != keep {
                return Err(fail(ErrorKind::LocalError, "existing file was cut short"));
            }
        }
        self.pump(input, writer).await
    }

    async fn pump<R: AsyncRead + Unpin>(&self, input: &mut R, writer: &mut Writer) -> Result<u64> {
        let mut buffer = vec![0; BUFFER_BYTES];
        let mut total = 0;
        loop {
            let n = timeout(self.transfer_timeout, input.read(&mut buffer))
                .await
                .map_err(|_| stalled())??;
            if n == 0 {
                return Ok(total);
            }
            writer
                .write(buffer[..n].to_vec())
                .await
                .map_err(storage_error)?;
            total += n as u64;
        }
    }

    async fn rename_dir(&self, user: &User, from: &Target, to: &Target) -> Result<()> {
        let source = format!("{}/", from.key);
        let entries: Vec<_> = self
            .op
            .lister_with(&source)
            .recursive(true)
            .await
            .map_err(storage_error)?
            .try_collect()
            .await
            .map_err(storage_error)?;

        // Check every object before touching any, so that a denied rename changes nothing.
        let mut moves = Vec::with_capacity(entries.len());
        for entry in &entries {
            let Some(rest) = entry.path().strip_prefix(&source) else {
                continue;
            };
            let below = rest.trim_end_matches('/');
            check_move(
                user.access.at(&paths::join(&from.rel, below)),
                user.access.at(&paths::join(&to.rel, below)),
            )?;
            let new_key = format!("{}/{rest}", to.key);
            if new_key.len() >= paths::MAX_KEY_BYTES {
                return Err(fail(ErrorKind::FileNameNotAllowedError, "path too long"));
            }
            moves.push((entry.path(), new_key));
        }

        if has_real_dirs(&self.op) {
            return self
                .op
                .rename(&from.key, &to.key)
                .await
                .map(|_| ())
                .map_err(storage_error);
        }
        for (old, new) in &moves {
            if old.ends_with('/') {
                self.op.create_dir(new).await.map_err(storage_error)?;
            } else {
                self.copy(old, new).await?;
            }
        }
        self.keep_parent(&from.key).await?;
        // Nothing is deleted until every copy has succeeded.
        for (old, _) in &moves {
            self.op.delete(old).await.map_err(storage_error)?;
        }
        Ok(())
    }
}

/// Moving needs `delete` where it was and `write` where it goes. It must not be a way to read
/// something: a file that cannot be downloaded cannot be moved to where it could be.
fn check_move(from: Rights, to: Rights) -> Result<()> {
    if from.has(Rights::DELETE)
        && to.has(Rights::WRITE)
        && (from.has(Rights::READ) || !to.has(Rights::READ))
    {
        Ok(())
    } else {
        Err(denied())
    }
}

#[async_trait]
impl StorageBackend<User> for Bucket {
    type Metadata = Meta;

    fn name(&self) -> &str {
        "opendal"
    }

    fn supported_features(&self) -> u32 {
        // FEATURE_RESTART stays off. libunftp 0.27.2 forgets a REST offset only after a transfer
        // that succeeds, so after one that failed, the next ordinary upload would be written at
        // the old offset.
        0
    }

    async fn metadata<P: AsRef<Path> + Send + Debug>(&self, user: &User, path: P) -> Result<Meta> {
        let target = target(user, path.as_ref())?;
        let result = self.lookup(user, &target).await;
        let failed = matches!(&result, Err(err) if err.kind() == ErrorKind::LocalError);
        if let Ok(mut slot) = self.failed_lookup.lock() {
            *slot = failed.then_some(target.key);
        }
        result
    }

    async fn list<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &User,
        path: P,
    ) -> Result<Vec<Fileinfo<PathBuf, Meta>>> {
        let path = path.as_ref();
        let whole = target(user, path)?;

        let (dir_rel, name) = whole.rel.rsplit_once('/').unwrap_or(("", &whole.rel));
        if name.contains(['*', '?']) {
            let dir = target(user, Path::new(dir_rel))?;
            if !dir.rights.has(Rights::LIST) {
                return Err(denied());
            }
            let mut files = self.list_dir(user, &dir).await?;
            files.retain(|file| {
                file.path
                    .to_str()
                    .is_some_and(|found| paths::wildcard_match(name, found))
            });
            return Ok(files);
        }

        if !user.access.visible(&whole.rel) {
            return Err(missing());
        }
        if whole.rights.has(Rights::LIST) || user.access.leads_to_grant(&whole.rel) {
            match self.list_dir(user, &whole).await {
                Err(err) if err.kind() == ErrorKind::PermanentFileNotAvailable => {}
                result => return result,
            }
        }
        // Naming a file lists just that file.
        if whole.rights.has(Rights::LIST) {
            let meta = self.file(&whole.key).await?.ok_or_else(missing)?;
            return Ok(vec![Fileinfo {
                path: PathBuf::from(name),
                metadata: Meta::new(&meta, whole.rights),
            }]);
        }
        Err(denied())
    }

    async fn get<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &User,
        path: P,
        start_pos: u64,
    ) -> Result<Box<dyn AsyncRead + Send + Sync + Unpin>> {
        let target = target(user, path.as_ref())?;
        if !target.rights.has(Rights::READ) {
            return Err(denied());
        }
        let meta = self.file(&target.key).await?.ok_or_else(missing)?;
        let len = meta.content_length();
        if start_pos >= len {
            // S3 answers an error, not an empty body, for a range starting at the end.
            return Ok(Box::new(tokio::io::empty()));
        }
        let reader = self
            .op
            .reader(&target.key)
            .await
            .map_err(storage_error)?
            .into_futures_async_read(start_pos..len)
            .await
            .map_err(storage_error)?;
        Ok(Box::new(reader.compat()))
    }

    async fn get_into<'a, P, W>(
        &self,
        user: &User,
        path: P,
        start_pos: u64,
        output: &'a mut W,
    ) -> Result<u64>
    where
        P: AsRef<Path> + Send + Debug,
        W: AsyncWrite + Unpin + Sync + Send + ?Sized,
    {
        let mut reader = self.get(user, path, start_pos).await?;
        let mut buffer = vec![0; BUFFER_BYTES];
        let mut total = 0;
        loop {
            let n = reader.read(&mut buffer).await?;
            if n == 0 {
                return Ok(total);
            }
            timeout(self.transfer_timeout, output.write_all(&buffer[..n]))
                .await
                .map_err(|_| stalled())??;
            total += n as u64;
        }
    }

    async fn put<P, R>(&self, user: &User, mut input: R, path: P, start_pos: u64) -> Result<u64>
    where
        P: AsRef<Path> + Send + Debug,
        R: AsyncRead + Send + Sync + Unpin + 'static,
    {
        let target = target(user, path.as_ref())?;
        if !target.rights.has(Rights::WRITE) {
            return Err(denied());
        }
        // For APPE, libunftp looks up the file's size and treats any failure as an empty file.
        // Without this check a brief storage fault would replace the file instead of adding to it.
        let unknown_size = self
            .failed_lookup
            .lock()
            .is_ok_and(|mut slot| slot.take().as_ref() == Some(&target.key));
        if start_pos == 0 && unknown_size {
            return Err(fail(
                ErrorKind::TransientFileNotAvailable,
                "could not look up the existing file; try again",
            ));
        }
        if self.is_dir(&target).await? {
            return Err(fail(
                ErrorKind::PermanentFileNotAvailable,
                "a directory has that name",
            ));
        }
        // Without restart support, a position means "append": libunftp passes the file's size.
        if start_pos > 0 {
            let len = self
                .file(&target.key)
                .await?
                .map_or(0, |meta| meta.content_length());
            if start_pos != len {
                return Err(fail(
                    ErrorKind::TransientFileNotAvailable,
                    "the file changed while it was being appended to",
                ));
            }
        }

        if start_pos > 0 && has_real_dirs(&self.op) {
            let mut writer = self
                .op
                .writer_with(&target.key)
                .append(true)
                .await
                .map_err(storage_error)?;
            // As with any file server, what arrived before a broken connection is kept.
            let result = self.pump(&mut input, &mut writer).await;
            let closed = writer.close().await.map_err(storage_error);
            return result.and_then(|bytes| closed.map(|_| bytes));
        }

        let writer = self.op.writer_with(&target.key);
        let mut writer = if has_real_dirs(&self.op) {
            writer.await
        } else {
            writer.chunk(PART_BYTES).await
        }
        .map_err(storage_error)?;
        // The file appears only when the upload completes, so a broken transfer leaves any
        // previous version untouched.
        let result = match self
            .upload(&mut writer, &target.key, &mut input, start_pos)
            .await
        {
            Ok(bytes) => writer.close().await.map(|_| bytes).map_err(storage_error),
            Err(err) => Err(err),
        };
        if result.is_err()
            && let Err(err) = writer.abort().await
        {
            warn!(key = target.key, %err, "could not discard an unfinished upload");
        }
        result
    }

    async fn del<P: AsRef<Path> + Send + Debug>(&self, user: &User, path: P) -> Result<()> {
        let target = target(user, path.as_ref())?;
        if !target.rights.has(Rights::DELETE) {
            return Err(denied());
        }
        self.file(&target.key).await?.ok_or_else(missing)?;
        self.keep_parent(&target.key).await?;
        self.op.delete(&target.key).await.map_err(storage_error)
    }

    async fn mkd<P: AsRef<Path> + Send + Debug>(&self, user: &User, path: P) -> Result<()> {
        let target = target(user, path.as_ref())?;
        if !target.rights.has(Rights::WRITE) {
            return Err(denied());
        }
        if self.is_dir(&target).await? || self.file(&target.key).await?.is_some() {
            return Err(exists());
        }
        self.op
            .create_dir(&format!("{}/", target.key))
            .await
            .map_err(storage_error)
    }

    async fn rename<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &User,
        from: P,
        to: P,
    ) -> Result<()> {
        let from = target(user, from.as_ref())?;
        let to = target(user, to.as_ref())?;
        if from.rel.is_empty() || to.rel.is_empty() {
            return Err(denied());
        }
        check_move(from.rights, to.rights)?;

        if self.file(&from.key).await?.is_some() {
            // Copying a file onto itself and then deleting the "original" would lose it.
            if from.key == to.key {
                return Ok(());
            }
            if self.is_dir(&to).await? {
                return Err(exists());
            }
            if has_real_dirs(&self.op) {
                return self
                    .op
                    .rename(&from.key, &to.key)
                    .await
                    .map(|_| ())
                    .map_err(storage_error);
            }
            self.copy(&from.key, &to.key).await?;
            self.keep_parent(&from.key).await?;
            return self.op.delete(&from.key).await.map_err(storage_error);
        }

        if !self.is_dir(&from).await? {
            return Err(missing());
        }
        if from.key == to.key {
            return Ok(());
        }
        if paths::is_within(&to.key, &from.key) {
            return Err(fail(
                ErrorKind::PermanentFileNotAvailable,
                "cannot move a directory into itself",
            ));
        }
        if self.is_dir(&to).await? || self.file(&to.key).await?.is_some() {
            return Err(exists());
        }
        self.rename_dir(user, &from, &to).await
    }

    async fn rmd<P: AsRef<Path> + Send + Debug>(&self, user: &User, path: P) -> Result<()> {
        let target = target(user, path.as_ref())?;
        if target.rel.is_empty() || !target.rights.has(Rights::DELETE) {
            return Err(denied());
        }
        let marker = format!("{}/", target.key);
        let mut entries = self
            .op
            .lister_with(&marker)
            .recursive(true)
            .await
            .map_err(storage_error)?;
        let mut found = false;
        while let Some(entry) = entries.try_next().await.map_err(storage_error)? {
            if entry.path() != marker {
                return Err(ErrorKind::PermanentDirectoryNotEmpty.into());
            }
            found = true;
        }
        if !found {
            return Err(missing());
        }
        self.keep_parent(&target.key).await?;
        self.op.delete(&marker).await.map_err(storage_error)
    }

    async fn cwd<P: AsRef<Path> + Send + Debug>(&self, user: &User, path: P) -> Result<()> {
        let target = target(user, path.as_ref())?;
        if user.access.visible(&target.rel) && self.is_dir(&target).await? {
            Ok(())
        } else {
            Err(fail(
                ErrorKind::PermanentDirectoryNotAvailable,
                "no such directory",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_cannot_grant_read_access() {
        let write_delete = Rights::WRITE.with(Rights::DELETE);
        let full = write_delete.with(Rights::READ).with(Rights::LIST);
        assert!(check_move(full, full).is_ok());
        assert!(check_move(write_delete, write_delete).is_ok());
        assert!(check_move(full, Rights::WRITE).is_ok());
        assert!(check_move(write_delete, full).is_err());
        assert!(check_move(Rights::READ.with(Rights::WRITE), full).is_err());
        assert!(check_move(full, Rights::READ.with(Rights::DELETE)).is_err());
    }
}
