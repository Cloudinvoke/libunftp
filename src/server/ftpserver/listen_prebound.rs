//! Contains the shared code for listener modes that prebind control and data connections, including for proxy protocol mode.

use crate::server::failed_logins::FailedLoginsCache;
use crate::server::shutdown;
use crate::server::switchboard::{SocketAddrPair, Switchboard};
use crate::{
    auth::UserDetail,
    server::{
        chancomms::{PortAllocationError, SwitchboardMessage},
        datachan::spawn_processing,
        ftpserver::chosen::OptionsHolder,
    },
    storage::StorageBackend,
};
use std::{future::poll_fn, io::ErrorKind, sync::Arc, task::Poll, time::Duration};
use tokio::io::AsyncWriteExt;

pub(super) const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(200);

// PreboundListener binds to port(s) in advance including passive ports
pub(super) struct PreboundListener<Storage, User>
where
    Storage: StorageBackend<User>,
    User: UserDetail,
{
    pub listener: tokio::net::TcpListener,
    pub logger: slog::Logger,
    #[cfg_attr(not(feature = "proxy_protocol"), allow(dead_code))]
    pub external_control_port: Option<u16>,
    // See `ServerBuilder::proxy_protocol_peer_filter`.
    #[cfg_attr(not(feature = "proxy_protocol"), allow(dead_code))]
    pub peer_filter: Option<crate::server::ftpserver::ProxyPeerFilter>,
    pub options: OptionsHolder<Storage, User>,
    pub switchboard: Switchboard<Storage, User>,
    pub shutdown_topic: Arc<shutdown::Notifier>,
    pub failed_logins: Option<Arc<FailedLoginsCache>>,
}

impl<Storage, User> PreboundListener<Storage, User>
where
    Storage: StorageBackend<User> + 'static,
    User: UserDetail + 'static,
{
    pub(crate) async fn handle_switchboard_message(&mut self, msg: SwitchboardMessage<Storage, User>) {
        match msg {
            SwitchboardMessage::AssignDataPortCommand {
                session,
                client,
                previous,
                reply_tx,
            } => {
                slog::info!(self.logger, "Received internal message to allocate data port");
                let result = self.switchboard.reserve(session, client, previous).await.map_err(|_| PortAllocationError);
                if reply_tx.send(result).is_err() {
                    slog::error!(self.logger, "Could not send port allocation reply to PASV handler");
                }
            }
            // This is sent from the control loop when it exits, so that the port is freed
            SwitchboardMessage::CloseDataPortCommand(session, data_port) => self.switchboard.unregister(&data_port, &session),
        }
    }

    // this function finds (by hashing <srcip>.<dstport>) the session
    // that requested this data channel connection in the switchboard
    // hashmap, and then calls the spawn_data_processing function with
    // the tcp_stream
    pub(crate) async fn dispatch_data_connection(&mut self, mut tcp_stream: tokio::net::TcpStream, connection: SocketAddrPair) {
        match self.switchboard.take_session_by_connection_pair(&connection).await {
            Some(session) => {
                let source = connection.source.ip();
                let mut processing = Box::pin(spawn_processing(self.logger.clone(), session, tcp_stream, Some(source)));
                // Usually this finishes at once. If a transfer is running in the session it has to wait
                // for that, and the other clients must not wait with it. The first poll is still done
                // here, as it queues for the session. Otherwise a PASV command could go first, and get
                // this connection for its own.
                if poll_fn(|cx| Poll::Ready(processing.as_mut().poll(cx))).await.is_pending() {
                    tokio::spawn(processing);
                }
            }
            None => {
                slog::warn!(self.logger, "Unexpected connection ({:?})", connection);
                if let Err(e) = tcp_stream.shutdown().await {
                    slog::error!(self.logger, "Error during tcp_stream shutdown: {:?}", e);
                }
            }
        }
    }
}

/// Logs that a connection could not be accepted, and waits a moment. The usual cause is that the process
/// has no file descriptors left. The connection then stays in the queue, so the next attempt fails at
/// once in the same way, and without a pause the loop would take a whole CPU and flood the log.
pub(super) async fn pause_after_accept_error(logger: &slog::Logger, err: std::io::Error) {
    slog::error!(logger, "Error accepting incoming connection: {:?}", err);
    // These are about the one connection that is now gone from the queue.
    if matches!(
        err.kind(),
        ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused
    ) {
        return;
    }
    tokio::time::sleep(ACCEPT_ERROR_PAUSE).await;
}

#[cfg(test)]
mod tests {
    use super::{ACCEPT_ERROR_PAUSE, pause_after_accept_error};
    use std::{
        io::{Error, ErrorKind},
        time::Instant,
    };

    #[tokio::test]
    async fn only_an_accept_error_that_will_come_back_makes_the_listener_pause() {
        let logger = slog::Logger::root(slog::Discard, slog::o!());
        let start = Instant::now();
        pause_after_accept_error(&logger, ErrorKind::ConnectionAborted.into()).await;
        assert!(start.elapsed() < ACCEPT_ERROR_PAUSE);

        let start = Instant::now();
        pause_after_accept_error(&logger, Error::other("Too many open files")).await;
        assert!(start.elapsed() >= ACCEPT_ERROR_PAUSE);
    }
}
