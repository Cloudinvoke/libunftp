#![allow(missing_docs)]

use async_trait::async_trait;
use libunftp::ServerBuilder;
use libunftp::options::{ActivePassiveMode, Reply, ReplyCode, SiteCommandContext, SiteCommandHandler, SiteMd5};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use unftp_core::auth::UserDetail;
use unftp_core::storage::{Fileinfo, Metadata, Result as StorageResult, StorageBackend};
use unftp_sbe_fs::Filesystem;

#[derive(Debug)]
struct EchoHandler;

#[async_trait]
impl<Storage, User> SiteCommandHandler<Storage, User> for EchoHandler
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    async fn handle(&self, ctx: &SiteCommandContext<Storage, User>) -> Reply {
        Reply::new(ReplyCode::CommandOkay, &ctx.arguments)
    }
}

#[derive(Debug)]
struct HashHandler;

#[async_trait]
impl<Storage, User> SiteCommandHandler<Storage, User> for HashHandler
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    async fn handle(&self, ctx: &SiteCommandContext<Storage, User>) -> Reply {
        Reply::new(ReplyCode::CommandOkay, &format!("HASH {}", ctx.arguments))
    }

    fn feat_entries(&self) -> Vec<String> {
        vec!["SITE HASH".to_string()]
    }
}

/// Wraps `Filesystem` while advertising no optional storage features.
#[derive(Debug)]
struct MinimalFeaturesFs(Filesystem);

#[async_trait]
impl<User: UserDetail> StorageBackend<User> for MinimalFeaturesFs {
    type Metadata = <Filesystem as StorageBackend<User>>::Metadata;

    fn supported_features(&self) -> u32 {
        0
    }

    async fn metadata<P: AsRef<Path> + Send + std::fmt::Debug>(&self, user: &User, path: P) -> StorageResult<Self::Metadata> {
        self.0.metadata(user, path).await
    }

    async fn list<P: AsRef<Path> + Send + std::fmt::Debug>(&self, user: &User, path: P) -> StorageResult<Vec<Fileinfo<PathBuf, Self::Metadata>>> {
        self.0.list(user, path).await
    }

    async fn get<P: AsRef<Path> + Send + std::fmt::Debug>(
        &self,
        user: &User,
        path: P,
        start_pos: u64,
    ) -> StorageResult<Box<dyn AsyncRead + Send + Sync + Unpin>> {
        self.0.get(user, path, start_pos).await
    }

    async fn put<P: AsRef<Path> + Send + std::fmt::Debug, R: AsyncRead + Send + Sync + 'static + Unpin>(
        &self,
        user: &User,
        input: R,
        path: P,
        start_pos: u64,
    ) -> StorageResult<u64> {
        self.0.put(user, input, path, start_pos).await
    }

    async fn del<P: AsRef<Path> + Send + std::fmt::Debug>(&self, user: &User, path: P) -> StorageResult<()> {
        self.0.del(user, path).await
    }

    async fn mkd<P: AsRef<Path> + Send + std::fmt::Debug>(&self, user: &User, path: P) -> StorageResult<()> {
        self.0.mkd(user, path).await
    }

    async fn rename<P: AsRef<Path> + Send + std::fmt::Debug>(&self, user: &User, from: P, to: P) -> StorageResult<()> {
        self.0.rename(user, from, to).await
    }

    async fn rmd<P: AsRef<Path> + Send + std::fmt::Debug>(&self, user: &User, path: P) -> StorageResult<()> {
        self.0.rmd(user, path).await
    }

    async fn cwd<P: AsRef<Path> + Send + std::fmt::Debug>(&self, user: &User, path: P) -> StorageResult<()> {
        self.0.cwd(user, path).await
    }
}

async fn read_line(stream: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    let n = stream.read_line(&mut line).await.unwrap();
    assert!(n > 0, "connection closed unexpectedly");
    line
}

async fn read_feat_reply(stream: &mut BufReader<TcpStream>) -> Vec<String> {
    stream.get_mut().write_all(b"FEAT\r\n").await.unwrap();
    let mut lines = Vec::new();
    loop {
        let line = read_line(stream).await;
        let done = line.starts_with("211 ");
        lines.push(line);
        if done {
            return lines;
        }
        assert!(lines.len() < 64, "unterminated FEAT reply: {lines:?}");
    }
}

async fn send_command(stream: &mut BufReader<TcpStream>, command: &str) -> String {
    stream.get_mut().write_all(command.as_bytes()).await.unwrap();
    read_line(stream).await
}

async fn login_anonymous(stream: &mut BufReader<TcpStream>) {
    assert!(send_command(stream, "USER anonymous\r\n").await.starts_with("331 "));
    assert!(send_command(stream, "PASS anonymous\r\n").await.starts_with("230 "));
}

#[tokio::test(flavor = "current_thread")]
async fn feat_without_advertised_site_command_preserves_default_reply() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = ServerBuilder::new(Box::new(|| Filesystem::new(std::env::temp_dir()).unwrap()))
        .site_command("ECHO", EchoHandler)
        .build()
        .unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        server.service(stream).await.unwrap();
    });

    let mut stream = BufReader::new(TcpStream::connect(addr).await.unwrap());
    assert!(read_line(&mut stream).await.starts_with("220 "));

    let feat = read_feat_reply(&mut stream).await;
    assert_eq!(
        feat,
        vec![
            "211-Extensions supported:\r\n",
            " EPSV\r\n",
            " MDTM\r\n",
            " MLSD\r\n",
            " MLST\r\n",
            " REST STREAM\r\n",
            " SITE MD5\r\n",
            " SIZE\r\n",
            " UTF8\r\n",
            "211 END\r\n",
        ]
    );

    login_anonymous(&mut stream).await;
    assert_eq!(send_command(&mut stream, "SITE ECHO hello\r\n").await, "200 hello\r\n");

    task.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn feat_advertises_custom_site_commands_from_handler_and_builder() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = ServerBuilder::new(Box::new(|| Filesystem::new(std::env::temp_dir()).unwrap()))
        .site_command("HASH", HashHandler)
        .site_command_with_feat("PING", EchoHandler, ["SITE PING"])
        .site_command_with_feat("SILENT", HashHandler, std::iter::empty::<&str>())
        .site_command_with_feat("DUP", EchoHandler, ["SITE HASH", "SITE MD5"])
        .build()
        .unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        server.service(stream).await.unwrap();
    });

    let mut stream = BufReader::new(TcpStream::connect(addr).await.unwrap());
    assert!(read_line(&mut stream).await.starts_with("220 "));

    let expected = vec![
        "211-Extensions supported:\r\n",
        " EPSV\r\n",
        " MDTM\r\n",
        " MLSD\r\n",
        " MLST\r\n",
        " REST STREAM\r\n",
        " SITE HASH\r\n",
        " SITE MD5\r\n",
        " SITE PING\r\n",
        " SIZE\r\n",
        " UTF8\r\n",
        "211 END\r\n",
    ];

    // FEAT before login
    assert_eq!(read_feat_reply(&mut stream).await, expected);

    // FEAT after login and custom command execution
    login_anonymous(&mut stream).await;
    assert_eq!(read_feat_reply(&mut stream).await, expected);
    assert_eq!(send_command(&mut stream, "SITE HASH file.txt\r\n").await, "200 HASH file.txt\r\n");
    assert_eq!(send_command(&mut stream, "SITE PING pong\r\n").await, "200 pong\r\n");
    assert_eq!(send_command(&mut stream, "SITE SILENT quiet\r\n").await, "200 HASH quiet\r\n");

    task.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn feat_preserves_tls_active_mode_and_sitemd5_conditions() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = ServerBuilder::new(Box::new(|| Filesystem::new(std::env::temp_dir()).unwrap()))
        .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
        .ftps("tests/resources/ftps/server.pem", "tests/resources/ftps/server.key")
        .sitemd5(SiteMd5::None)
        .site_command("HASH", HashHandler)
        .build()
        .unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        server.service(stream).await.unwrap();
    });

    let mut stream = BufReader::new(TcpStream::connect(addr).await.unwrap());
    assert!(read_line(&mut stream).await.starts_with("220 "));

    assert_eq!(
        read_feat_reply(&mut stream).await,
        vec![
            "211-Extensions supported:\r\n",
            " AUTH TLS\r\n",
            " EPRT\r\n",
            " EPSV\r\n",
            " MDTM\r\n",
            " MLSD\r\n",
            " MLST\r\n",
            " PBSZ\r\n",
            " PROT\r\n",
            " REST STREAM\r\n",
            " SITE HASH\r\n",
            " SIZE\r\n",
            " UTF8\r\n",
            "211 END\r\n",
        ]
    );

    task.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn feat_preserves_storage_feature_conditions_with_custom_site_command() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = ServerBuilder::new(Box::new(|| MinimalFeaturesFs(Filesystem::new(std::env::temp_dir()).unwrap())))
        .site_command("HASH", HashHandler)
        .build()
        .unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        server.service(stream).await.unwrap();
    });

    let mut stream = BufReader::new(TcpStream::connect(addr).await.unwrap());
    assert!(read_line(&mut stream).await.starts_with("220 "));

    assert_eq!(
        read_feat_reply(&mut stream).await,
        vec![
            "211-Extensions supported:\r\n",
            " EPSV\r\n",
            " MDTM\r\n",
            " MLSD\r\n",
            " MLST\r\n",
            " SITE HASH\r\n",
            " SIZE\r\n",
            " UTF8\r\n",
            "211 END\r\n",
        ]
    );

    task.abort();
}
