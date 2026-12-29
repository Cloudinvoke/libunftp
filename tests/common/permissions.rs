//! Shared restricted-user fixture keeps real clients and protocol tests on the same policy.
use super::{TempRoot, TestServer};
use async_trait::async_trait;
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};
use unftp_core::auth::{Principal, StoragePermissions, UserDetail, UserDetailError, UserDetailProvider};
use unftp_sbe_fs::Filesystem;

#[derive(Debug)]
pub struct User(StoragePermissions, PathBuf);
impl fmt::Display for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "permission-test")
    }
}
impl UserDetail for User {
    fn storage_permissions(&self) -> StoragePermissions {
        self.0
    }
    fn home(&self) -> Option<&Path> {
        Some(&self.1)
    }
}
#[derive(Debug)]
struct Provider(PathBuf);
#[async_trait]
impl UserDetailProvider for Provider {
    type User = User;
    async fn provide_user_detail(&self, principal: &Principal) -> Result<User, UserDetailError> {
        let permissions = match principal.username.as_str() {
            "read" => StoragePermissions::all() - StoragePermissions::WRITE_OPS,
            "write" => StoragePermissions::WRITE_OPS,
            "list" => StoragePermissions::LIST,
            "download" => StoragePermissions::GET,
            "none" => StoragePermissions::empty(),
            _ => StoragePermissions::all(),
        };
        Ok(User(permissions, self.0.clone()))
    }
}
pub async fn server() -> TestServer {
    let root = TempRoot::new();
    std::fs::create_dir(root.0.join("home")).unwrap();
    std::fs::write(root.0.join("home/payload"), b"original").unwrap();
    std::fs::write(root.0.join("outside"), b"private").unwrap();
    let path = root.0.clone();
    let server = libunftp::ServerBuilder::new(Box::new(move || Filesystem::new(&path).unwrap()))
        .user_detail_provider(Arc::new(Provider(root.0.join("home"))))
        .passive_ports(0..=0)
        .build()
        .unwrap();
    TestServer::serve(root, server).await
}
