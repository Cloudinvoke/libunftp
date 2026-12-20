//! Backend fixture with timestamps independent of filesystem date limits.

use async_trait::async_trait;
use std::{
    fmt::Debug,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tokio::io::AsyncRead;
use unftp_core::{
    auth::DefaultUser,
    storage::{Error, ErrorKind, FEATURE_MFMT, Fileinfo, Metadata, Result, StorageBackend},
};

/// When `supports_mfmt` is set, `set_modified` stores times at FAT's two-second precision so tests
/// can tell the stored time from the requested one.
#[derive(Debug)]
pub struct TimestampStorage {
    supports_mfmt: bool,
}

#[derive(Clone, Debug)]
pub struct TimestampMetadata(SystemTime);

impl Metadata for TimestampMetadata {
    fn len(&self) -> u64 {
        0
    }
    fn is_dir(&self) -> bool {
        false
    }
    fn is_file(&self) -> bool {
        true
    }
    fn is_symlink(&self) -> bool {
        false
    }
    fn modified(&self) -> Result<SystemTime> {
        Ok(self.0)
    }
    fn gid(&self) -> u32 {
        0
    }
    fn uid(&self) -> u32 {
        0
    }
}

fn unsupported<T>() -> Result<T> {
    Err(Error::from(ErrorKind::CommandNotImplemented))
}

#[async_trait]
impl StorageBackend<DefaultUser> for TimestampStorage {
    type Metadata = TimestampMetadata;

    fn supported_features(&self) -> u32 {
        if self.supports_mfmt { FEATURE_MFMT } else { 0 }
    }

    async fn set_modified<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, path: P, modified: SystemTime) -> Result<SystemTime> {
        self.metadata(user, path).await?;
        let seconds = modified.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        Ok(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds - seconds % 2))
    }

    async fn metadata<P: AsRef<Path> + Send + Debug>(&self, _user: &DefaultUser, path: P) -> Result<Self::Metadata> {
        let time = match path.as_ref().file_name().and_then(|name| name.to_str()) {
            Some("epoch") => SystemTime::UNIX_EPOCH,
            Some("before-epoch") => SystemTime::UNIX_EPOCH - Duration::from_secs(1),
            Some("out-of-range") => SystemTime::UNIX_EPOCH + Duration::from_secs(253_402_300_800),
            _ => return Err(Error::from(ErrorKind::PermanentFileNotAvailable)),
        };
        Ok(TimestampMetadata(time))
    }

    async fn list<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, _path: P) -> Result<Vec<Fileinfo<PathBuf, Self::Metadata>>> {
        let mut entries = Vec::new();
        for name in ["epoch", "before-epoch", "out-of-range"] {
            entries.push(Fileinfo {
                path: name.into(),
                metadata: self.metadata(user, name).await?,
            });
        }
        Ok(entries)
    }

    async fn get<P: AsRef<Path> + Send + Debug>(&self, _user: &DefaultUser, _path: P, _start_pos: u64) -> Result<Box<dyn AsyncRead + Send + Sync + Unpin>> {
        unsupported()
    }

    async fn put<P: AsRef<Path> + Send + Debug, R: AsyncRead + Send + Sync + Unpin + 'static>(
        &self,
        _user: &DefaultUser,
        _input: R,
        _path: P,
        _start_pos: u64,
    ) -> Result<u64> {
        unsupported()
    }

    async fn del<P: AsRef<Path> + Send + Debug>(&self, _user: &DefaultUser, _path: P) -> Result<()> {
        unsupported()
    }
    async fn mkd<P: AsRef<Path> + Send + Debug>(&self, _user: &DefaultUser, _path: P) -> Result<()> {
        unsupported()
    }
    async fn rename<P: AsRef<Path> + Send + Debug>(&self, _user: &DefaultUser, _from: P, _to: P) -> Result<()> {
        unsupported()
    }
    async fn rmd<P: AsRef<Path> + Send + Debug>(&self, _user: &DefaultUser, _path: P) -> Result<()> {
        unsupported()
    }
    async fn cwd<P: AsRef<Path> + Send + Debug>(&self, _user: &DefaultUser, _path: P) -> Result<()> {
        Ok(())
    }
}

pub async fn server() -> super::TestServer {
    server_with(false).await
}

pub async fn server_with_rounding_mfmt() -> super::TestServer {
    server_with(true).await
}

async fn server_with(supports_mfmt: bool) -> super::TestServer {
    let server = libunftp::ServerBuilder::new(Box::new(move || TimestampStorage { supports_mfmt }))
        .passive_ports(0..=0)
        .build()
        .unwrap();
    super::TestServer::serve(super::TempRoot::new(), server).await
}
