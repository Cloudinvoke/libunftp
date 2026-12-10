#![allow(missing_docs)]
pub mod common;

use async_trait::async_trait;
use common::TestAuthenticator;
use libunftp::options::{Reply, ReplyCode, SiteCommandContext, SiteCommandHandler};
use std::sync::Arc;
use tokio::net::TcpStream;
use unftp_core::auth::UserDetail;
use unftp_core::storage::{Metadata, StorageBackend};

use common::{read_from_server, send_to_server};

const SITE_CWD_DIR: &str = "libunftp-site-cwd-test";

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
struct WhoAmIHandler;

#[async_trait]
impl<Storage, User> SiteCommandHandler<Storage, User> for WhoAmIHandler
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    async fn handle(&self, ctx: &SiteCommandContext<Storage, User>) -> Reply {
        Reply::new(ReplyCode::CommandOkay, ctx.username.as_deref().unwrap_or("<none>"))
    }
}

#[derive(Debug)]
struct WhereAmIHandler;

#[async_trait]
impl<Storage, User> SiteCommandHandler<Storage, User> for WhereAmIHandler
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    async fn handle(&self, ctx: &SiteCommandContext<Storage, User>) -> Reply {
        Reply::new(ReplyCode::CommandOkay, ctx.cwd.to_string_lossy())
    }
}

#[derive(Debug)]
struct ConnectionHandler;

#[async_trait]
impl<Storage, User> SiteCommandHandler<Storage, User> for ConnectionHandler
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    async fn handle(&self, ctx: &SiteCommandContext<Storage, User>) -> Reply {
        Reply::new(ReplyCode::CommandOkay, format!("{} {}", ctx.source_ip, ctx.trace_id))
    }
}

async fn site_server() -> common::TestServer {
    let server = common::TestServer::start_with(|builder| {
        builder
            .authenticator(Arc::new(TestAuthenticator {}))
            .greeting("Welcome test")
            .site_command("ECHO", EchoHandler)
            .site_command("WHOAMI", WhoAmIHandler)
            .site_command("WHEREAMI", WhereAmIHandler)
            .site_command("CONNECTION", ConnectionHandler)
    })
    .await;
    std::fs::create_dir(server.root.0.join(SITE_CWD_DIR)).unwrap();
    server
}

async fn login(stream: &TcpStream, buffer: &mut [u8]) {
    assert_eq!(read_from_server(buffer, stream).await, "220 Welcome test\r\n");
    send_to_server("USER test\r\n", stream).await;
    assert_eq!(read_from_server(buffer, stream).await, "331 Password Required\r\n");
    send_to_server("PASS test\r\n", stream).await;
    assert_eq!(read_from_server(buffer, stream).await, "230 User logged in, proceed\r\n");
}

async fn feat(stream: &TcpStream, buffer: &mut [u8]) -> String {
    send_to_server("FEAT\r\n", stream).await;
    let mut features = String::new();
    while !features.ends_with("211 END\r\n") {
        features.push_str(read_from_server(buffer, stream).await);
    }
    features
}

#[tokio::test(flavor = "current_thread")]
async fn test_feat_advertises_custom_site_commands() {
    let server = site_server().await;

    let stream = server.connect().await;
    let mut buffer = vec![0_u8; 1024];
    assert_eq!(read_from_server(&mut buffer, &stream).await, "220 Welcome test\r\n");

    assert_eq!(
        feat(&stream, &mut buffer).await,
        "211-Extensions supported:\r\n \
         EPSV\r\n \
         MDTM\r\n \
         MLSD\r\n \
         MLST\r\n \
         REST STREAM\r\n \
         SITE CONNECTION\r\n \
         SITE ECHO\r\n \
         SITE MD5\r\n \
         SITE WHEREAMI\r\n \
         SITE WHOAMI\r\n \
         SIZE\r\n \
         UTF8\r\n\
         211 END\r\n"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_feat_without_custom_site_commands() {
    let server = common::TestServer::start_with(|builder| builder.greeting("Welcome test")).await;

    let stream = server.connect().await;
    let mut buffer = vec![0_u8; 1024];
    assert_eq!(read_from_server(&mut buffer, &stream).await, "220 Welcome test\r\n");

    assert_eq!(
        feat(&stream, &mut buffer).await,
        "211-Extensions supported:\r\n \
         EPSV\r\n \
         MDTM\r\n \
         MLSD\r\n \
         MLST\r\n \
         REST STREAM\r\n \
         SITE MD5\r\n \
         SIZE\r\n \
         UTF8\r\n\
         211 END\r\n"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_custom_site_command_is_dispatched() {
    let server = site_server().await;

    let stream = server.connect().await;
    let mut buffer = vec![0_u8; 1024];
    login(&stream, &mut buffer).await;

    send_to_server("SITE ECHO hello world\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "200 hello world\r\n");
}

#[tokio::test(flavor = "current_thread")]
async fn test_custom_site_command_is_case_insensitive() {
    let server = site_server().await;

    let stream = server.connect().await;
    let mut buffer = vec![0_u8; 1024];
    login(&stream, &mut buffer).await;

    send_to_server("site echo lower case\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "200 lower case\r\n");
}

#[tokio::test(flavor = "current_thread")]
async fn test_custom_site_command_receives_session_context() {
    let server = site_server().await;

    let stream = server.connect().await;
    let mut buffer = vec![0_u8; 1024];
    login(&stream, &mut buffer).await;

    send_to_server("SITE WHOAMI\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "200 test\r\n");
}

#[tokio::test(flavor = "current_thread")]
async fn test_custom_site_command_receives_cwd() {
    let server = site_server().await;

    let stream = server.connect().await;
    let mut buffer = vec![0_u8; 1024];
    login(&stream, &mut buffer).await;

    send_to_server("SITE WHEREAMI\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "200 /\r\n");

    send_to_server(&format!("CWD {SITE_CWD_DIR}\r\n"), &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "250 Successfully changed working directory\r\n");
    send_to_server("SITE WHEREAMI\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, format!("200 /{SITE_CWD_DIR}\r\n"));

    send_to_server("CDUP\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "250 OK\r\n");
    send_to_server("SITE WHEREAMI\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "200 /\r\n");
}

#[tokio::test(flavor = "current_thread")]
async fn test_custom_site_command_receives_connection_details() {
    let server = site_server().await;

    let stream = server.connect().await;
    let mut buffer = vec![0_u8; 1024];
    login(&stream, &mut buffer).await;

    send_to_server("SITE CONNECTION\r\n", &stream).await;
    let reply = read_from_server(&mut buffer, &stream).await;
    let (source_ip, trace_id) = reply
        .strip_prefix("200 ")
        .and_then(|rest| rest.strip_suffix("\r\n"))
        .and_then(|rest| rest.split_once(' '))
        .unwrap_or_else(|| panic!("unexpected reply {reply:?}"));
    assert_eq!(source_ip, "127.0.0.1");
    assert!(trace_id.starts_with("0x"), "unexpected trace ID {trace_id:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn test_unregistered_site_command_returns_502() {
    let server = site_server().await;

    let stream = server.connect().await;
    let mut buffer = vec![0_u8; 1024];
    login(&stream, &mut buffer).await;

    send_to_server("SITE BOGUS\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "502 Unknown SITE command\r\n");
}
