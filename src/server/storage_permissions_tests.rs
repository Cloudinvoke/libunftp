//! A permission-unaware delegate proves that rejection happens before backend calls.
use super::*;
use std::sync::Mutex;
#[derive(Debug)]
struct TestUser(StoragePermissions);
impl std::fmt::Display for TestUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "test")
    }
}
impl UserDetail for TestUser {
    fn storage_permissions(&self) -> StoragePermissions {
        self.0
    }
}
#[derive(Debug)]
struct Spy {
    calls: Arc<Mutex<Vec<&'static str>>>,
    fail_enter: bool,
}
#[allow(unused_variables)]
#[async_trait]
impl StorageBackend<TestUser> for Spy {
    type Metadata = unftp_sbe_fs::Meta;

    fn enter(&mut self, _user: &TestUser) -> io::Result<()> {
        self.calls.lock().unwrap().push("enter");
        if self.fail_enter {
            Err(io::Error::other("confinement failed"))
        } else {
            Ok(())
        }
    }
    fn name(&self) -> &str {
        "spy"
    }
    fn supported_features(&self) -> u32 {
        123
    }
    async fn set_modified<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &TestUser,
        path: P,
        modified: std::time::SystemTime,
    ) -> storage::Result<std::time::SystemTime> {
        self.calls.lock().unwrap().push("set_modified");
        Ok(modified)
    }
    async fn metadata<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<Self::Metadata> {
        {
            self.calls.lock().unwrap().push("metadata");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn symlink_metadata<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<Self::Metadata> {
        {
            self.calls.lock().unwrap().push("symlink_metadata");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn md5<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<String> {
        {
            self.calls.lock().unwrap().push("md5");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn list<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<Vec<Fileinfo<PathBuf, Self::Metadata>>> {
        {
            self.calls.lock().unwrap().push("list");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn del<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<()> {
        {
            self.calls.lock().unwrap().push("del");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn mkd<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<()> {
        {
            self.calls.lock().unwrap().push("mkd");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn rmd<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<()> {
        {
            self.calls.lock().unwrap().push("rmd");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn cwd<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<()> {
        {
            self.calls.lock().unwrap().push("cwd");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn list_fmt<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<io::Cursor<Vec<u8>>>
    where
        Self::Metadata: Metadata + 'static,
    {
        {
            self.calls.lock().unwrap().push("list_fmt");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn list_vec<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> storage::Result<Vec<String>>
    where
        Self::Metadata: Metadata + 'static,
    {
        {
            self.calls.lock().unwrap().push("list_vec");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn nlst<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, path: P) -> io::Result<io::Cursor<Vec<u8>>>
    where
        Self::Metadata: Metadata + 'static,
    {
        {
            self.calls.lock().unwrap().push("nlst");
            Err(io::Error::other("delegate"))
        }
    }
    async fn get<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &TestUser,
        path: P,
        start_pos: u64,
    ) -> storage::Result<Box<dyn tokio::io::AsyncRead + Send + Sync + Unpin>> {
        {
            self.calls.lock().unwrap().push("get");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn get_into<'a, P, W: ?Sized>(&self, user: &TestUser, path: P, start_pos: u64, output: &'a mut W) -> storage::Result<u64>
    where
        W: tokio::io::AsyncWrite + Unpin + Sync + Send,
        P: AsRef<Path> + Send + Debug,
    {
        {
            self.calls.lock().unwrap().push("get_into");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn put<P: AsRef<Path> + Send + Debug, R: tokio::io::AsyncRead + Send + Sync + Unpin + 'static>(
        &self,
        user: &TestUser,
        input: R,
        path: P,
        start_pos: u64,
    ) -> storage::Result<u64> {
        {
            self.calls.lock().unwrap().push("put");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
    async fn rename<P: AsRef<Path> + Send + Debug>(&self, user: &TestUser, from: P, to: P) -> storage::Result<()> {
        {
            self.calls.lock().unwrap().push("rename");
            Err(storage::ErrorKind::LocalError.into())
        }
    }
}

#[tokio::test]
async fn rejects_before_delegation_and_preserves_overrides() {
    for permissions in [
        StoragePermissions::empty(),
        StoragePermissions::all(),
        StoragePermissions::GET,
        StoragePermissions::PUT,
        StoragePermissions::STAT,
        StoragePermissions::LIST,
        StoragePermissions::MD5,
        StoragePermissions::RENAME,
        StoragePermissions::MK_DIR,
        StoragePermissions::RM_DIR,
        StoragePermissions::DEL,
    ] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut storage = RestrictingVfs::new(Arc::new(Spy {
            calls: calls.clone(),
            fail_enter: false,
        }));
        let user = TestUser(permissions);
        storage.enter(&user).unwrap();
        assert_eq!(storage.name(), "spy");
        assert_eq!(storage.supported_features(), 123);
        // Mutating user details later must not widen the session's captured policy.
        let user = TestUser(StoragePermissions::all());
        let _ = storage.metadata(&user, "p").await;
        let _ = storage.symlink_metadata(&user, "p").await;
        let _ = storage.md5(&user, "p").await;
        let _ = storage.list(&user, "p").await;
        let _ = storage.list_fmt(&user, "p").await;
        let _ = storage.list_vec(&user, "p").await;
        let _ = storage.nlst(&user, "p").await;
        let _ = storage.get(&user, "p", 0).await;
        let _ = storage.get_into(&user, "p", 0, &mut tokio::io::sink()).await;
        let _ = storage.put(&user, tokio::io::empty(), "p", 0).await;
        let result = storage.set_modified(&user, "p", std::time::SystemTime::UNIX_EPOCH).await;
        if permissions.contains(StoragePermissions::PUT) {
            assert_eq!(result.unwrap(), std::time::SystemTime::UNIX_EPOCH);
        } else {
            assert_eq!(result.unwrap_err().kind(), storage::ErrorKind::PermissionDenied);
        }
        let _ = storage.rename(&user, "p", "q").await;
        let _ = storage.del(&user, "p").await;
        let _ = storage.mkd(&user, "p").await;
        let _ = storage.rmd(&user, "p").await;
        let mut expected = vec!["enter"];
        for (permission, method) in [
            (StoragePermissions::STAT, "metadata"),
            (StoragePermissions::RENAME, "symlink_metadata"),
            (StoragePermissions::MD5, "md5"),
            (StoragePermissions::LIST, "list"),
            (StoragePermissions::LIST, "list_fmt"),
            (StoragePermissions::LIST, "list_vec"),
            (StoragePermissions::LIST, "nlst"),
            (StoragePermissions::GET, "get"),
            (StoragePermissions::GET, "get_into"),
            (StoragePermissions::PUT, "put"),
            (StoragePermissions::PUT, "set_modified"),
            (StoragePermissions::RENAME, "rename"),
            (StoragePermissions::DEL, "del"),
            (StoragePermissions::MK_DIR, "mkd"),
            (StoragePermissions::RM_DIR, "rmd"),
        ] {
            if permissions.contains(permission) {
                expected.push(method);
            }
        }
        assert_eq!(*calls.lock().unwrap(), expected);
    }
}
#[tokio::test]
async fn failed_confinement_does_not_authorize_storage() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut storage = RestrictingVfs::new(Arc::new(Spy {
        calls: calls.clone(),
        fail_enter: true,
    }));
    let user = TestUser(StoragePermissions::all());
    assert!(storage.enter(&user).is_err());
    assert!(storage.get(&user, "p", 0).await.is_err());
    assert_eq!(*calls.lock().unwrap(), ["enter"]);
}
