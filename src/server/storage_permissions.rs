//! Enforces built-in FTP permissions independently of backend support.
//!
//! Keeping this boundary in the server protects applications using older or external
//! backends. Delegate overrides are preserved, including login-time confinement.
//! PermissionDenied uses the existing [RFC 959 section 4.2.2](https://www.rfc-editor.org/rfc/rfc959#section-4.2.2)
//! mapping to 550: "File unavailable (e.g., file not found, no access)."
//! Custom SITE handlers retain their concrete backend API and own their authorization.

use async_trait::async_trait;
use std::{
    fmt::Debug,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use unftp_core::{
    auth::{StoragePermissions, UserDetail},
    storage::{self, Fileinfo, Metadata, StorageBackend},
};

#[derive(Debug)]
pub(crate) struct RestrictingVfs<S> {
    inner: Arc<S>,
    permissions: StoragePermissions,
}

impl<S> RestrictingVfs<S> {
    pub(crate) fn new(inner: Arc<S>) -> Self {
        // No operation is authorized until enter succeeds.
        Self {
            inner,
            permissions: StoragePermissions::empty(),
        }
    }

    // SITE handlers are trusted application code; retain their concrete backend API.
    pub(crate) fn inner(&self) -> Arc<S> {
        self.inner.clone()
    }

    pub(crate) fn require(&self, permission: StoragePermissions) -> storage::Result<()> {
        if self.permissions.contains(permission) {
            Ok(())
        } else {
            Err(storage::ErrorKind::PermissionDenied.into())
        }
    }

    // APPE and MLSD need metadata as part of their own operation, even without STAT.
    pub(crate) async fn operation_metadata<U: UserDetail, P: AsRef<Path> + Send + Debug>(
        &self,
        user: &U,
        path: P,
        permission: StoragePermissions,
    ) -> storage::Result<S::Metadata>
    where
        S: StorageBackend<U>,
    {
        self.require(permission)?;
        self.inner.metadata(user, path).await
    }
}

#[async_trait]
impl<S, U> StorageBackend<U> for RestrictingVfs<S>
where
    U: UserDetail,
    S: StorageBackend<U>,
{
    type Metadata = S::Metadata;

    fn enter(&mut self, user: &U) -> io::Result<()> {
        let permissions = user.storage_permissions();
        // A failed confinement attempt must never leave previously granted access active.
        self.permissions = StoragePermissions::empty();
        Arc::get_mut(&mut self.inner)
            .ok_or_else(|| io::Error::other("Storage shared before login confinement"))?
            .enter(user)?;
        self.permissions = permissions;
        Ok(())
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn supported_features(&self) -> u32 {
        self.inner.supported_features()
    }
    async fn metadata<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<Self::Metadata> {
        self.require(StoragePermissions::STAT)?;
        self.inner.metadata(user, path).await
    }
    // RNFR is an internal rename lookup, not a client metadata query.
    async fn symlink_metadata<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<Self::Metadata> {
        self.require(StoragePermissions::RENAME)?;
        self.inner.symlink_metadata(user, path).await
    }
    async fn md5<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<String> {
        self.require(StoragePermissions::MD5)?;
        self.inner.md5(user, path).await
    }
    async fn list<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<Vec<Fileinfo<PathBuf, Self::Metadata>>> {
        self.require(StoragePermissions::LIST)?;
        self.inner.list(user, path).await
    }
    async fn del<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<()> {
        self.require(StoragePermissions::DEL)?;
        self.inner.del(user, path).await
    }
    async fn mkd<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<()> {
        self.require(StoragePermissions::MK_DIR)?;
        self.inner.mkd(user, path).await
    }
    async fn rmd<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<()> {
        self.require(StoragePermissions::RM_DIR)?;
        self.inner.rmd(user, path).await
    }
    async fn cwd<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<()> {
        self.inner.cwd(user, path).await
    }
    async fn list_fmt<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<io::Cursor<Vec<u8>>>
    where
        Self::Metadata: Metadata + 'static,
    {
        self.require(StoragePermissions::LIST)?;
        self.inner.list_fmt(user, path).await
    }
    async fn list_vec<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> storage::Result<Vec<String>>
    where
        Self::Metadata: Metadata + 'static,
    {
        self.require(StoragePermissions::LIST)?;
        self.inner.list_vec(user, path).await
    }
    async fn nlst<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> io::Result<io::Cursor<Vec<u8>>>
    where
        Self::Metadata: Metadata + 'static,
    {
        self.require(StoragePermissions::LIST)
            .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
        self.inner.nlst(user, path).await
    }
    async fn get<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &U,
        path: P,
        start_pos: u64,
    ) -> storage::Result<Box<dyn tokio::io::AsyncRead + Send + Sync + Unpin>> {
        self.require(StoragePermissions::GET)?;
        self.inner.get(user, path, start_pos).await
    }
    async fn get_into<'a, P, W: ?Sized>(&self, user: &U, path: P, start_pos: u64, output: &'a mut W) -> storage::Result<u64>
    where
        W: tokio::io::AsyncWrite + Unpin + Sync + Send,
        P: AsRef<Path> + Send + Debug,
    {
        self.require(StoragePermissions::GET)?;
        self.inner.get_into(user, path, start_pos, output).await
    }
    async fn put<P: AsRef<Path> + Send + Debug, R: tokio::io::AsyncRead + Send + Sync + Unpin + 'static>(
        &self,
        user: &U,
        input: R,
        path: P,
        start_pos: u64,
    ) -> storage::Result<u64> {
        self.require(StoragePermissions::PUT)?;
        self.inner.put(user, input, path, start_pos).await
    }
    // MFMT mutates file metadata, so it needs write access just like an upload.
    // Forward the backend override rather than inheriting the unsupported default.
    async fn set_modified<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P, modified: std::time::SystemTime) -> storage::Result<std::time::SystemTime> {
        self.require(StoragePermissions::PUT)?;
        self.inner.set_modified(user, path, modified).await
    }
    async fn rename<P: AsRef<Path> + Send + Debug>(&self, user: &U, from: P, to: P) -> storage::Result<()> {
        self.require(StoragePermissions::RENAME)?;
        self.inner.rename(user, from, to).await
    }
}

#[cfg(test)]
#[path = "storage_permissions_tests.rs"]
mod tests;
