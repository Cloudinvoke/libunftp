//! Runs the GCS backend against fake-gcs-server in Docker, through a real FTP client.
//!
//! Every test gets its own container and FTP server, so tests cannot see each other's objects and
//! concurrent runs cannot collide. See `README.md` in this directory for the prerequisites.

use async_ftp::FtpStream;
use libunftp::ServerBuilder;
use unftp_sbe_gcs::CloudStorage;

use more_asserts::assert_ge;
use pretty_assertions::assert_eq;
use slog::*;
use std::{
    fs::File,
    future::Future,
    io::{Cursor, Read, Seek},
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    str,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use unftp_sbe_gcs::options::AuthMethod;

/*
FIXME: this is just MVP tests. need to add:
- ...
 */

const GCS_BUCKET: &str = "test-bucket";
const GCS_IMAGE: &str = "fsouza/fake-gcs-server:1.42.2";
/// Fixed, because it only exists inside the container's own network namespace.
const GCS_CONTAINER_PORT: u16 = 9081;
/// Generous, because many containers may be starting at once. Pulling the image is not included.
const GCS_READY_TIMEOUT: Duration = Duration::from_secs(60);

/// A fake-gcs-server container that lives as long as this value.
///
/// Each test owns one instead of sharing a `static`: Rust never drops statics, so a shared container
/// would outlive the run. A local value is dropped when the test returns and when it panics.
///
/// `Drop` does not run when the test process is interrupted or killed. For that case the container
/// watches its stdin, which is a pipe held open by this process. The operating system closes the pipe
/// however the process ends, the container then exits, and `--rm` deletes it.
///
/// Bucket data stays inside the container. A bind-mounted host directory would need its own cleanup,
/// which can fail on files that the container wrote as root.
struct FakeGcs {
    /// Assigned by Docker, so unlike a name chosen here it cannot clash with another run.
    container_id: String,
    /// The attached `docker start` process. Its stdin is the pipe described above.
    attached: Child,
    /// Container output. The file is unlinked from the start, and unlike a pipe it never fills up.
    output: File,
}

impl FakeGcs {
    fn start() -> Self {
        let output = tempfile::tempfile().unwrap();
        // The bucket exists because its directory does. `cat` returns once stdin closes, which ends
        // the shell, and with it the container.
        let script = format!("mkdir -p /data/{GCS_BUCKET} && {{ fake-gcs-server -data /data -scheme http -port {GCS_CONTAINER_PORT} & }} && cat >/dev/null");
        // Creating separately from starting keeps a slow image pull out of the readiness timeout,
        // and gives us the ID to clean up before anything runs.
        let container_id = docker(&[
            "create",
            "--rm",
            "--interactive",
            "--label",
            "unftp-sbe-gcs-test",
            "--publish",
            &format!("127.0.0.1::{GCS_CONTAINER_PORT}"),
            "--entrypoint",
            "sh",
            GCS_IMAGE,
            "-c",
            &script,
        ])
        .unwrap_or_else(|e| panic!("cannot create the fake-gcs-server container; these tests need Docker, see tests/README.md: {e}"));

        let attached = Command::new("docker")
            .args(["start", "--attach", "--interactive", &container_id])
            .stdin(Stdio::piped())
            .stdout(output.try_clone().unwrap())
            .stderr(output.try_clone().unwrap())
            .spawn()
            .unwrap();
        Self {
            container_id,
            attached,
            output,
        }
    }

    /// Waits until the bucket is being served and returns the API base URL.
    ///
    /// An accepted connection is not enough: Docker's port proxy accepts before the server listens.
    async fn ready(&mut self) -> String {
        let mut last_error = String::new();
        let wait = async {
            loop {
                match self.probe().await {
                    Ok(base_url) => return Ok(base_url),
                    Err(e) => last_error = e,
                }
                if let Some(status) = self.attached.try_wait().unwrap() {
                    return Err(format!("container stopped early ({status})"));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let result = tokio::time::timeout(GCS_READY_TIMEOUT, wait)
            .await
            .unwrap_or_else(|_| Err(format!("not ready within {GCS_READY_TIMEOUT:?}")));
        // Dropping `self` while this panic unwinds prints the container output.
        result.unwrap_or_else(|e| panic!("fake-gcs-server: {e}; last probe: {last_error}"))
    }

    async fn probe(&self) -> std::result::Result<String, String> {
        // Docker picks the host port when the container starts, so there is none to read before that.
        let address = docker(&["port", &self.container_id, &GCS_CONTAINER_PORT.to_string()])?;
        let request = format!("GET /storage/v1/b/{GCS_BUCKET} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
        let exchange = async {
            let mut stream = TcpStream::connect(&address).await?;
            stream.write_all(request.as_bytes()).await?;
            let mut response = String::new();
            stream.read_to_string(&mut response).await?;
            std::io::Result::Ok(response)
        };
        let response = exchange.await.map_err(|e| format!("{address}: {e}"))?;
        if response.starts_with("HTTP/1.1 200 ") {
            Ok(format!("http://{address}"))
        } else {
            Err(format!("{address}: {response:?}"))
        }
    }
}

impl Drop for FakeGcs {
    /// Must not panic: this also runs while a failed test unwinds, where a second panic aborts the
    /// process and skips the cleanup of the tests that are still running.
    fn drop(&mut self) {
        if let Err(e) = docker(&["rm", "--force", &self.container_id]) {
            eprintln!("could not remove container {}: {e}", self.container_id);
        }
        // With `--rm`, the attached client returns only after the container is gone.
        let _ = self.attached.wait();

        if std::thread::panicking() {
            let mut output = Vec::new();
            let _ = self.output.rewind();
            let _ = self.output.read_to_end(&mut output);
            eprintln!("fake-gcs-server output:\n{}", String::from_utf8_lossy(&output));
        }
    }
}

/// Runs a Docker command and returns its trimmed stdout, or its stderr when it fails.
fn docker(args: &[&str]) -> std::result::Result<String, String> {
    let output = Command::new("docker").args(args).output().map_err(|e| format!("cannot run docker: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(format!("docker {}: {}", args[0], String::from_utf8_lossy(&output.stderr).trim()))
    }
}

#[tokio::test(flavor = "current_thread")]
async fn root_dir_regression() {
    run_test("/", |addr| async move {
        let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
        ftp_stream.login("anonymous", "").await.unwrap();
        ftp_stream.mkdir("some_directory").await.unwrap();

        ftp_stream.cwd("/").await.unwrap();

        let content = b"Hello from this test!\n";
        let mut reader = Cursor::new(content);

        ftp_stream.put("greeting.txt", &mut reader).await.unwrap();

        let list = ftp_stream.list(None).await.unwrap();
        assert_ne!(list.len(), 0);

        ftp_stream.rm("greeting.txt").await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn newly_created_dir_is_empty() {
    run_test("/unftp", |addr| async move {
        let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
        ftp_stream.login("anonymous", "").await.unwrap();
        ftp_stream.mkdir("newly_created_dir_is_empty").await.unwrap();
        ftp_stream.cwd("newly_created_dir_is_empty").await.unwrap();
        let list = ftp_stream.list(None).await.unwrap();
        assert_eq!(list.len(), 0);
        ftp_stream.cdup().await.unwrap();
        ftp_stream.rmdir("newly_created_dir_is_empty").await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn creating_directory_with_file_in_it() {
    run_test("/unftp", |addr| async move {
        let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
        ftp_stream.login("anonymous", "").await.unwrap();
        ftp_stream.mkdir("creating_directory_with_file_in_it").await.unwrap();
        ftp_stream.cwd("creating_directory_with_file_in_it").await.unwrap();

        let content = b"Hello from this test!\n";
        let mut reader = Cursor::new(content);

        ftp_stream.put("greeting.txt", &mut reader).await.unwrap();
        let list_in = ftp_stream.list(None).await.unwrap();
        assert_eq!(list_in.len(), 1);
        assert!(list_in[0].ends_with(" greeting.txt"));

        let remote_file = ftp_stream.simple_retr("greeting.txt").await.unwrap();
        assert_eq!(str::from_utf8(&remote_file.into_inner()).unwrap().as_bytes(), content);

        ftp_stream.cdup().await.unwrap();
        let list_out = ftp_stream.list(None).await.unwrap();
        assert_ge!(list_out.len(), 1);
        assert!(list_out.iter().any(|t| t.ends_with("creating_directory_with_file_in_it")));

        let result = ftp_stream.rm("creating_directory_with_file_in_it/greeting.txt").await;
        assert!(result.is_ok());

        ftp_stream.rmdir("creating_directory_with_file_in_it").await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn deleting_empty_directory_succeeds() {
    run_test("/unftp", |addr| async move {
        let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
        ftp_stream.login("anonymous", "").await.unwrap();
        ftp_stream.mkdir("deleting_empty_directory_succeeds").await.unwrap();
        ftp_stream.cwd("deleting_empty_directory_succeeds").await.unwrap();

        ftp_stream.cdup().await.unwrap();
        let list_out = ftp_stream.list(None).await.unwrap();
        assert_ge!(list_out.len(), 1);

        let result = ftp_stream.rmdir("deleting_empty_directory_succeeds").await;
        assert!(result.is_ok());

        let list_out = ftp_stream.list(None).await.unwrap();
        // directory no longer exists
        assert_ge!(list_out.len(), 0);
    })
    .await;
}

// In GCS a "directory" gets virtually created by placing a file at a certain path
// This code tests if the behavior works as expected (including its GCS quirks)
#[tokio::test(flavor = "current_thread")]
async fn can_change_into_virtual_directory() {
    run_test("/unftp", |addr| async move {
        let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
        ftp_stream.login("anonymous", "").await.unwrap();

        let content = b"Hello from this test!\n";
        ftp_stream.put("subdir/subsubdir/greeting.txt", &mut Cursor::new(content)).await.unwrap();
        let list_in = ftp_stream.list(None).await.unwrap();
        assert_eq!(list_in.len(), 1);
        assert!(list_in[0].ends_with(" subdir"));

        ftp_stream.cwd("subdir").await.unwrap();

        let result = ftp_stream.cdup().await;
        assert!(result.is_ok());

        let result = ftp_stream.rm("subdir/subsubdir/greeting.txt").await;
        assert!(result.is_ok());

        // it is expected that the subdir/subsubdir/ is removed
        let list_out = ftp_stream.list(None).await.unwrap();
        assert_eq!(list_out.len(), 0);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn deleting_directory_fails_if_contains_file() {
    run_test("/unftp", |addr| async move {
        let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
        ftp_stream.login("anonymous", "").await.unwrap();
        ftp_stream.mkdir("deleting_directory_fails_if_contains_file").await.unwrap();
        ftp_stream.cwd("deleting_directory_fails_if_contains_file").await.unwrap();

        let content = b"Hello from this test!\n";
        ftp_stream.put("greeting.txt", &mut Cursor::new(content)).await.unwrap();
        let list_in = ftp_stream.list(None).await.unwrap();
        assert_eq!(list_in.len(), 1);
        assert!(list_in[0].ends_with(" greeting.txt"));

        ftp_stream.cdup().await.unwrap();
        let result = ftp_stream.rmdir("deleting_directory_fails_if_contains_file").await;
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "FTP InvalidResponse: Expected code [250], got response: 550 Directory not empty\r\n"
        );

        let list_out = ftp_stream.list(None).await.unwrap();
        assert_ge!(list_out.len(), 1);
        assert!(list_out.iter().any(|t| t.ends_with("deleting_directory_fails_if_contains_file")));

        ftp_stream.rm("deleting_directory_fails_if_contains_file/greeting.txt").await.unwrap();
        ftp_stream.rmdir("deleting_directory_fails_if_contains_file").await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn file_sizes() {
    run_test("/unftp", |addr| async move {
        let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
        ftp_stream.login("anonymous", "").await.unwrap();
        ftp_stream.mkdir("file_sizes").await.unwrap();
        ftp_stream.cwd("file_sizes").await.unwrap();

        ftp_stream.put("10 bytes", &mut Cursor::new(b"1234567890")).await.unwrap();
        ftp_stream.put("12 bytes", &mut Cursor::new(b"123456789012")).await.unwrap();
        ftp_stream.put("17 bytes", &mut Cursor::new(b"12345678901234567")).await.unwrap();

        let list = ftp_stream.list(None).await.unwrap();
        assert_eq!(list.len(), 3);
        list.iter().for_each(|f| {
            println!("{}", f);
            let vec: Vec<&str> = f.split_whitespace().collect();
            // "coincidentally", file name matches file size
            assert_eq!(vec[4], vec[8]);
        });

        // clean up
        ftp_stream.rm("10 bytes").await.unwrap();
        ftp_stream.rm("12 bytes").await.unwrap();
        ftp_stream.rm("17 bytes").await.unwrap();

        ftp_stream.cdup().await.unwrap();
        ftp_stream.rmdir("file_sizes").await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn creating_file_in_subdir_creates_that_subdir() {
    run_test("/unftp", |addr| async move {
        let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
        ftp_stream.login("anonymous", "").await.unwrap();

        let content = b"Hello from this test!\n";
        let mut reader = Cursor::new(content);

        ftp_stream.put("this_subdir_must_be_visible/greeting.txt", &mut reader).await.unwrap();
        let list_in = ftp_stream.list(None).await.unwrap();
        assert!(list_in.iter().any(|list| list.contains("this_subdir_must_be_visible")));

        ftp_stream.rm("this_subdir_must_be_visible/greeting.txt").await.unwrap();
    })
    .await;
}

/// Runs `test` against an FTP server that serves `bucket_root` of a fresh bucket.
async fn run_test<F: Future<Output = ()>>(bucket_root: &str, test: impl FnOnce(SocketAddr) -> F) {
    let mut gcs = FakeGcs::start();
    let base_url = gcs.ready().await;
    let bucket_root = PathBuf::from(bucket_root);

    let decorator = slog_term::TermDecorator::new().stderr().build();
    let drain = slog_term::FullFormat::new(decorator).build().fuse();
    let drain = slog_async::Async::new(drain).build().fuse();

    let server = ServerBuilder::new(Box::new(move || {
        CloudStorage::with_api_base(base_url.as_str(), GCS_BUCKET, bucket_root.clone(), AuthMethod::None)
    }))
    .logger(Some(Logger::root(drain, o!())))
    .build()
    .unwrap();

    // Clients can connect as soon as the listener is bound, so there is no startup to wait for.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(server.listen_with_listener(listener));

    test(addr).await;
}
