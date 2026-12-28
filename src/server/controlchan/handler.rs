use crate::{
    auth::{AuthenticationPipeline, UserDetail},
    server::{
        ControlChanMsg,
        chancomms::SwitchboardSender,
        controlchan::{
            Reply,
            command::Command,
            error::{ControlChanError, ControlChanErrorKind},
        },
        ftpserver::options::{PassiveHost, SiteCommandHandler, SiteCommandHelp, SiteMd5},
        session::SharedSession,
    },
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::{collections::HashMap, ops::RangeInclusive, sync::Arc};
use tokio::sync::mpsc::Sender;

// Common interface for all handlers of `Commands`
#[async_trait]
pub(crate) trait CommandHandler<Storage, User>: Send + Sync + std::fmt::Debug
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail,
{
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError>;
}

/// A registered `SITE` subcommand, with the help text that was validated when it was registered
pub(crate) struct SiteCommand<Storage, User> {
    pub handler: Box<dyn SiteCommandHandler<Storage, User>>,
    pub help: SiteCommandHelp,
}

impl<Storage, User> std::fmt::Debug for SiteCommand<Storage, User> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SiteCommand").field("help", &self.help).finish_non_exhaustive()
    }
}

/// Represents arguments passed to a `CommandHandler`
#[derive(Debug)]
pub(crate) struct CommandContext<Storage, User>
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata + Sync,
    User: UserDetail + 'static,
{
    pub parsed_command: Command,
    pub session: SharedSession<Storage, User>,
    pub auth_pipeline: Arc<AuthenticationPipeline<User>>,
    pub tls_configured: bool,
    pub passive_ports: RangeInclusive<u16>,
    pub passive_host: PassiveHost,
    pub tx_control_chan: Sender<ControlChanMsg>,
    /// Takes the message that finishes the command, for a handler that has it before it returns. The
    /// control loop handles it right after it sent the reply that the handler returns, and before it
    /// reads the next command. Use [`follow_up`] to send it.
    pub tx_follow_up: Sender<ControlChanMsg>,
    pub local_addr: std::net::SocketAddr,
    pub storage_features: u32,
    pub tx_prebound_loop: Option<SwitchboardSender<Storage, User>>,
    pub logger: slog::Logger,
    pub sitemd5: SiteMd5,
    pub site_handlers: Arc<HashMap<String, SiteCommand<Storage, User>>>,
}

/// Queues the message that finishes the command. There is room for one, and the control loop always
/// takes it before it calls the next handler, so this never has to wait.
///
/// A handler must not wait for room in `tx_control_chan` instead. The control loop is what empties
/// that queue, and it can't while it runs the handler. If another task filled the queue in the
/// meantime, for example with the outcome of a login or a transfer, neither would ever continue. The
/// control loop could also read the client's next command before it reads that queue, and then the
/// replies would be out of order.
pub(crate) fn follow_up(tx: &Sender<ControlChanMsg>, msg: ControlChanMsg) -> Result<(), ControlChanError> {
    tx.try_send(msg).map_err(|_| ControlChanErrorKind::InternalServerError.into())
}
