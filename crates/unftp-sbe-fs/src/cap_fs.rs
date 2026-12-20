//! A capabilities-friendly workalike of tokio::fs
// Most of these functions are copied almost verbatim from tokio::fs, but with the std parts
// replaced by cap_std.

use std::{io, path::Path, sync::Arc, time::SystemTime};

use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// Exact copy of tokio::fs::asyncify
async fn asyncify<F, T>(f: F) -> io::Result<T>
where
    F: FnOnce() -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(res) => res,
        Err(_) => Err(io::Error::other("background task failed")),
    }
}

/// Create a new directory somewhere under this one
pub async fn create_dir<P: AsRef<Path>>(root: Arc<cap_std::fs::Dir>, path: P) -> io::Result<()> {
    let path = path.as_ref().to_owned();
    asyncify(move || root.create_dir(path)).await
}

pub async fn open<P: AsRef<Path>>(root: Arc<cap_std::fs::Dir>, path: P) -> io::Result<cap_std::fs::File> {
    let path = path.as_ref().to_owned();
    asyncify(move || root.open(path)).await
}

pub async fn open_with<P: AsRef<Path>>(root: Arc<cap_std::fs::Dir>, path: P, options: cap_std::fs::OpenOptions) -> io::Result<cap_std::fs::File> {
    let path = path.as_ref().to_owned();
    asyncify(move || root.open_with(path, &options)).await
}

/// Sets the modification time of a file and returns the time the filesystem stored. The file is
/// opened for writing, without truncating it, because Windows needs write access to change file
/// times.
pub async fn set_modified<P: AsRef<Path>>(root: Arc<cap_std::fs::Dir>, path: P, modified: SystemTime) -> io::Result<SystemTime> {
    let path = path.as_ref().to_owned();
    asyncify(move || {
        let file = root.open_with(path, cap_std::fs::OpenOptions::new().write(true))?.into_std();
        file.set_modified(modified)?;
        file.metadata()?.modified()
    })
    .await
}

/// Returns a stream over the entries within a directory.
///
/// This is a capabilties-based, async version of [`std::fs::read_dir`](std::fs::read_dir)
///
/// This operation is implemented by running the equivalent blocking
/// operation on a separate thread pool using [`spawn_blocking`].
///
/// [`spawn_blocking`]: tokio::task::spawn_blocking
pub fn read_dir(root: Arc<cap_std::fs::Dir>, path: impl AsRef<Path>) -> ReceiverStream<io::Result<cap_std::fs::DirEntry>> {
    const CHUNKSIZE: usize = 32;

    let path = path.as_ref().to_owned();
    let (tx, rx) = mpsc::channel(CHUNKSIZE);
    tokio::task::spawn_blocking(move || read_dir_blocking(root, path, tx));
    ReceiverStream::new(rx)
}

fn read_dir_blocking(root: Arc<cap_std::fs::Dir>, path: std::path::PathBuf, tx: mpsc::Sender<io::Result<cap_std::fs::DirEntry>>) {
    match root.read_dir(path) {
        Ok(rd) => {
            for entry in rd {
                if tx.blocking_send(entry).is_err() {
                    // The receiver was dropped, so no further entries are needed.
                    break;
                }
            }
        }
        Err(e) => {
            let _ = tx.blocking_send(Err(e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_dir_does_not_panic_when_receiver_is_dropped() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("entry"), b"content").unwrap();
        let root = Arc::new(cap_std::fs::Dir::open_ambient_dir(directory.path(), cap_std::ambient_authority()).unwrap());

        for path in [".", "missing"] {
            let (tx, rx) = mpsc::channel(1);
            drop(rx);

            tokio::task::spawn_blocking({
                let root = root.clone();
                let path = path.into();
                move || read_dir_blocking(root, path, tx)
            })
            .await
            .expect("directory reader panicked after its receiver was dropped");
        }
    }
}

/// Removes an existing, empty directory.
///
/// This is a capability-based, async version of
/// [`std::fs::remove_dir`](std::fs::remove_dir)
pub async fn remove_dir(root: Arc<cap_std::fs::Dir>, path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref().to_owned();
    asyncify(move || root.remove_dir(path)).await
}

/// Removes a file from the filesystem.
///
/// Note that there is no guarantee that the file is immediately deleted (e.g.
/// depending on platform, other open file descriptors may prevent immediate
/// removal).
///
/// This is a capabilities-based, async version of [`std::fs::remove_file`][std]
///
/// [std]: std::fs::remove_file
pub async fn remove_file(root: Arc<cap_std::fs::Dir>, path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref().to_owned();
    asyncify(move || root.remove_file(path)).await
}

/// Renames a file or directory to a new name, replacing the original file if
/// `to` already exists.
///
/// This will not work if the new name is on a different mount point.
///
/// This is a capabilities-based async version of
/// [`std::fs::rename`](std::fs::rename)
pub async fn rename(root: Arc<cap_std::fs::Dir>, from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let from = from.as_ref().to_owned();
    let to = to.as_ref().to_owned();

    asyncify(move || root.rename(from, &root, to)).await
}

/// Queries the file system metadata for a path, following symlinks that stay inside `root`.
pub async fn metadata<P: AsRef<Path>>(root: Arc<cap_std::fs::Dir>, path: P) -> io::Result<cap_std::fs::Metadata> {
    let path = path.as_ref().to_owned();
    asyncify(move || root.metadata(path)).await
}

/// Queries the file system metadata for a path.
pub async fn symlink_metadata<P: AsRef<Path>>(root: Arc<cap_std::fs::Dir>, path: P) -> io::Result<cap_std::fs::Metadata> {
    let path = path.as_ref().to_owned();
    asyncify(move || root.symlink_metadata(path)).await
}
