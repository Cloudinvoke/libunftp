//! The session module implements per-connection session handling and currently also
//! implements the handling for the *data* channel.

use super::{chancomms::ControlChanMsg, tls::FtpsConfig};
use crate::metrics;
use crate::options::FtpsSessionReuse;
use crate::server::chancomms::DataChanRequest;
use crate::server::failed_logins::FailedLoginsCache;
use crate::server::ftpserver::options::SharedBinder;
use crate::server::storage_permissions::RestrictingVfs;
use crate::server::switchboard::SocketAddrPair;
use crate::server::switchboard::SwitchboardKey;
use std::{
    fmt::{Debug, Formatter},
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
};
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::task::JoinHandle;
use unftp_core::auth::UserDetail;
use unftp_core::storage::{Metadata, StorageBackend};

// TraceId is an identifier used to correlate logs statements together.
#[derive(PartialEq, Eq, Copy, Clone)]
pub struct TraceId(u64);

impl TraceId {
    pub fn new() -> Self {
        let mut id = [0; 8];
        // For now keep it simple. Later we may need something more sophisticated
        getrandom::fill(&mut id).expect("Error generating random TraceId");

        TraceId(u64::from_ne_bytes(id))
    }
}

impl std::fmt::Display for TraceId {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

impl std::fmt::Debug for TraceId {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum SessionState {
    New,
    WaitPass,
    // PASS was received and its check is running in the background. This differs from WaitPass so
    // that nothing can change the login until the outcome is known: with a second PASS or a new
    // USER in this phase, the session could end up with one user's access under another's name.
    Authenticating,
    WaitCmd,
}

// Tracks the TLS lifecycle on the control channel across `AUTH TLS` (or implicit FTPS) and `CCC`.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum ControlChannelTls {
    // Control channel has never been upgraded to TLS.
    Plain,
    // Control channel is currently protected with TLS (`AUTH TLS` or the implicit FTPS handshake
    // completed).
    Active,
    // Control channel was protected with TLS and later downgraded to plaintext via `CCC`
    // (RFC 4217 section 5).
    Cleared,
}

impl ControlChannelTls {
    pub fn is_active(self) -> bool {
        self == Self::Active
    }

    pub fn was_established(self) -> bool {
        matches!(self, Self::Active | Self::Cleared)
    }

    pub fn is_cleared(self) -> bool {
        self == Self::Cleared
    }
}

// The session shared via an asynchronous lock
pub type SharedSession<S, U> = Arc<tokio::sync::Mutex<Session<S, U>>>;

// This is where we keep the state for an ftp session.
#[derive(Debug)]
pub struct Session<Storage, User>
where
    Storage: StorageBackend<User>,
    Storage::Metadata: Metadata,
    User: UserDetail,
{
    // I guess this can be called session_id but for now we only use it to have traceability in our
    // logs. Rename it if you use it for more than than but then also make sure the TraceId
    // implementation makes sense.
    pub trace_id: TraceId,
    // This is extra information about a user like account details.
    pub user: Arc<Option<User>>,
    // The username used to log in. None if not logged in.
    pub username: Option<String>,
    // The storage back-end instance.
    pub storage: Arc<RestrictingVfs<Storage>>,
    // The control loop uses this to send commands to the data loop
    pub data_cmd_tx: Option<Sender<DataChanRequest>>,
    // The data loop uses this receive messages from the control loop
    pub data_cmd_rx: Option<Receiver<DataChanRequest>>,
    // The control loop uses this to ask the data loop to exit.
    pub data_abort_tx: Option<Sender<()>>,
    // The data loop listens to this so it can know when to exit.
    pub data_abort_rx: Option<Receiver<()>>,
    // The task that listens on the passive port in legacy listener mode. Kept so that the port can be
    // closed as soon as the client asks for another data connection, sends ABOR or leaves.
    pub passive_listener: Option<JoinHandle<()>>,
    // This may not be needed here...
    pub control_msg_tx: Option<Sender<ControlChanMsg>>,
    // The socket address of the client on the control channel
    pub source: SocketAddr,
    // The control connection over the proxy protocol
    pub(crate) control_connection: Option<SocketAddrPair>,
    // Points to the key of the active data connection
    pub(crate) switchboard_active_datachan: Option<SwitchboardKey>,
    // Current working directory
    pub cwd: std::path::PathBuf,
    // After a RNFR command this will hold the source path used by the RNTO command.
    pub rename_from: Option<PathBuf>,
    // This may need some work...
    pub state: SessionState,
    // Tells if FTPS/TLS security is available to the session or not. The variables cmd_tls and
    // data_tls tells if the channels are actually encrypted or not.
    pub ftps_config: FtpsConfig,
    // Controls whether TLS data connections must resume the control connection's TLS session.
    pub ftps_session_reuse: FtpsSessionReuse,
    // TLS lifecycle state of the command channel. Changed by AUTH and CCC commands.
    pub cmd_tls: ControlChannelTls,
    // True if the data channel is in secure mode at the moment. Changed by the PROT command. Starts
    // as true on an implicit FTPS connection.
    pub data_tls: bool,
    // True if metrics for prometheus are updated.
    pub collect_metrics: bool,
    // The starting byte for a STOR or RETR command. Set by the _Restart of Interrupted Transfer (REST)_
    // command to support resume functionality.
    pub start_pos: u64,
    // Tells if the data loop is running. The control channel need to know if the data channel is
    // busy so that it doesn't time out while the session is still in progress.
    pub data_busy: bool,
    // The client certificate chain if it was received.
    pub cert_chain: Option<Vec<unftp_core::auth::ClientCert>>,
    // The failed logins cache can monitor successive failed logins and apply a policy to deter brute force attacks.
    pub failed_logins: Option<Arc<FailedLoginsCache>>,
    // An optional functor that can bind a socket
    pub binder: Option<SharedBinder>,
}

impl<Storage, User> Session<Storage, User>
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    pub(super) fn new(storage: Arc<Storage>, source: SocketAddr) -> Self {
        Session {
            trace_id: TraceId::new(),
            user: Arc::new(None),
            username: None,
            storage: Arc::new(RestrictingVfs::new(storage)),
            data_cmd_tx: None,
            data_cmd_rx: None,
            data_abort_tx: None,
            data_abort_rx: None,
            passive_listener: None,
            control_msg_tx: None,
            source,
            control_connection: None,
            switchboard_active_datachan: None,
            cwd: "/".into(),
            rename_from: None,
            state: SessionState::New,
            ftps_config: FtpsConfig::Off,
            ftps_session_reuse: FtpsSessionReuse::default(),
            cmd_tls: ControlChannelTls::Plain,
            data_tls: false,
            collect_metrics: false,
            start_pos: 0,
            data_busy: false,
            cert_chain: None,
            failed_logins: None,
            binder: None,
        }
    }

    pub fn ftps(mut self, mode: FtpsConfig) -> Self {
        self.ftps_config = mode;
        self
    }

    pub fn ftps_session_reuse(mut self, policy: FtpsSessionReuse) -> Self {
        self.ftps_session_reuse = policy;
        self
    }

    pub fn metrics(mut self, collect_metrics: bool) -> Self {
        if collect_metrics {
            metrics::inc_session();
        }
        self.collect_metrics = collect_metrics;
        self
    }

    pub fn binder(mut self, binder: SharedBinder) -> Self {
        self.binder = Some(binder);
        self
    }

    pub fn control_msg_tx(mut self, sender: Sender<ControlChanMsg>) -> Self {
        self.control_msg_tx = Some(sender);
        self
    }

    // control_connection provides the switchboard with connection info to allocate a passive port
    pub(crate) fn control_connection(mut self, conn: Option<SocketAddrPair>) -> Self {
        self.control_connection = conn;
        self
    }

    // The address of the client: in proxy protocol mode the source address given in the PROXY
    // header, otherwise the peer address of the control connection.
    pub(crate) fn client_addr(&self) -> SocketAddr {
        self.control_connection.map_or(self.source, |pair| pair.source)
    }

    // Gives up the data connection that the client asked for but has not opened yet, if any: closes
    // the passive port and makes the next transfer command fail with 425. A data connection that is
    // already open is left alone, with or without a transfer on it.
    //
    // Returns true if a transfer command was waiting for the connection. It has had its 150 reply, so
    // the caller must see to it that the client gets a completion reply too.
    pub(crate) async fn cancel_awaited_data_connection(&mut self) -> bool {
        if let Some(listener) = self.passive_listener.take() {
            listener.abort();
            // Wait until the port is really closed, because the next one may have to be the same. This
            // is quick, and safe with the session locked: an aborted task never gets to run again, not
            // even if it was waiting for the lock. So it can't take over the channels of its successor.
            let _ = listener.await;
        }
        // The data loop takes this receiver as soon as the client connects.
        if self.data_cmd_rx.take().is_none() {
            return false;
        }
        self.data_abort_tx = None;
        self.data_abort_rx = None;
        // A transfer command takes the sender when it gets its 150 reply.
        self.data_cmd_tx.take().is_none()
    }

    pub fn failed_logins(mut self, failed_logins: Option<Arc<FailedLoginsCache>>) -> Self {
        self.failed_logins = failed_logins;
        self
    }

    // Ends the data connection without a transfer. The next transfer command then needs a new one, as
    // it does after a transfer.
    pub(crate) async fn close_data_channel(&mut self) {
        // If the client is not connected yet, close the port too, and not only when it asks for the next
        // data connection, so that a late connection is refused. The callers have not sent a 150 reply,
        // so there is no transfer waiting to be completed.
        self.cancel_awaited_data_connection().await;
        // If it is, the data loop has the receivers, and ends on this signal.
        self.data_cmd_tx = None;
        if let Some(tx) = self.data_abort_tx.take() {
            // This only fails if the data loop has ended already, as nothing else was sent before.
            let _ = tx.try_send(());
        }
    }
}

impl<Storage, User> Drop for Session<Storage, User>
where
    Storage: StorageBackend<User>,
    Storage::Metadata: Metadata,
    User: UserDetail,
{
    fn drop(&mut self) {
        // The control connection is gone, so nothing can use the passive port anymore.
        if let Some(listener) = self.passive_listener.take() {
            listener.abort();
        }
        if self.collect_metrics {
            // Decrease the sessions metrics gauge when the session goes out of scope.
            metrics::dec_session();
        }
    }
}
