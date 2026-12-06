//! Showing how to register custom `SITE` commands and advertise them in `FEAT`.

use async_trait::async_trait;
use libunftp::ServerBuilder;
use libunftp::options::{Reply, ReplyCode, SiteCommandContext, SiteCommandHandler};
use unftp_core::auth::UserDetail;
use unftp_core::storage::{Metadata, StorageBackend};
use unftp_sbe_fs::Filesystem;

/// Example extension handler that declares its own `FEAT` entry via
/// [`SiteCommandHandler::feat_entries`].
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

    fn feat_entries(&self) -> Vec<String> {
        vec!["SITE ECHO".to_string()]
    }
}

/// Example handler whose `FEAT` entry is supplied at registration time via
/// [`ServerBuilder::site_command_with_feat`].
#[derive(Debug)]
struct PingHandler;

#[async_trait]
impl<Storage, User> SiteCommandHandler<Storage, User> for PingHandler
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    async fn handle(&self, _ctx: &SiteCommandContext<Storage, User>) -> Reply {
        Reply::new(ReplyCode::CommandOkay, "PONG")
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    pretty_env_logger::init();

    let addr = "127.0.0.1:2121";
    let root = std::env::temp_dir();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
        .site_command("ECHO", EchoHandler)
        .site_command_with_feat("PING", PingHandler, ["SITE PING"])
        .build()
        .unwrap();

    println!("Starting ftp server with custom SITE commands on {addr}");
    println!("Connect with an FTP client and try FEAT, SITE ECHO hello, or SITE PING");
    server.listen(addr).await.unwrap();
}
