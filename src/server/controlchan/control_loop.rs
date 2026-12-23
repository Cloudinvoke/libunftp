use crate::server::switchboard::SocketAddrPair;
use crate::{
    auth::{AuthenticationPipeline, UserDetail},
    metrics::MetricsMiddleware,
    notification::{DataListener, PresenceListener},
    options::ActivePassiveMode,
    server::{
        Event, Session, SessionState,
        chancomms::{ControlChanMsg, SwitchboardMessage, SwitchboardSender},
        controlchan::{
            Reply, ReplyCode,
            active_passive::ActivePassiveEnforcerMiddleware,
            auth::AuthMiddleware,
            codecs::FtpCodec,
            command::Command,
            commands::{self, AuthParam},
            error::ControlChanError,
            error::ControlChanErrorKind,
            ftps::{FtpsControlChanEnforcerMiddleware, FtpsDataChanEnforcerMiddleware},
            handler::{CommandContext, CommandHandler, SiteCommand},
            log::LoggingMiddleware,
            middleware::ControlChanMiddleware,
            notify::EventDispatcherMiddleware,
            transport::{ControlChannel, ControlStream, accept_tls, downgrade_tls},
        },
        failed_logins::FailedLoginsCache,
        ftpserver::options::{FtpsNegotiation, FtpsRequired, FtpsSessionReuse, PassiveHost, SharedBinder, SiteMd5},
        session::{ControlChannelTls, SharedSession},
        shutdown,
        tls::FtpsConfig,
    },
    storage::{ErrorKind, Metadata, StorageBackend},
};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use std::{collections::HashMap, net::SocketAddr, ops::RangeInclusive, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{
        Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    task::JoinHandle,
};
use tokio_util::codec::Decoder;

/// Maximum time allowed for the implicit FTPS handshake. A client that waits for a plaintext
/// greeting stays silent, so without a limit it would hold the connection forever. This is longer
/// than the limit for data connections: those normally resume a TLS session, while this is a full
/// handshake, possibly with an embedded device on a slow link.
const IMPLICIT_TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

enum ControlChannelTransition {
    None,
    UpgradeToTls,
    DowngradeToPlaintext,
}

/// Maximum time allowed for the TLS handshake after `AUTH TLS`. A client that goes silent there must
/// not hold its connection for as long as an idle session may last. This is longer than the limit for
/// data connections, because those normally resume a session and this is a full handshake.
const AUTH_TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Config<Storage, User>
where
    Storage: StorageBackend<User>,
    User: UserDetail,
{
    pub storage: Storage,
    pub greeting: &'static str,
    pub help_text: Option<Arc<[String]>>,
    pub auth_pipeline: Arc<AuthenticationPipeline<User>>,
    pub passive_ports: RangeInclusive<u16>,
    pub passive_host: PassiveHost,
    pub ftps_config: FtpsConfig,
    pub collect_metrics: bool,
    pub idle_session_timeout: Duration,
    pub logger: slog::Logger,
    pub ftps_required_control_chan: FtpsRequired,
    pub ftps_required_data_chan: FtpsRequired,
    pub ftps_session_reuse: FtpsSessionReuse,
    pub ftps_negotiation: FtpsNegotiation,
    pub site_md5: SiteMd5,
    pub site_handlers: Arc<HashMap<String, SiteCommand<Storage, User>>>,
    pub data_listener: Arc<dyn DataListener>,
    pub presence_listener: Arc<dyn PresenceListener>,
    pub active_passive_mode: ActivePassiveMode,
    pub binder: Option<SharedBinder>,
}

/// Does TCP processing when an FTP client connects
#[tracing_attributes::instrument]
pub(crate) async fn spawn<Storage, User>(
    config: Config<Storage, User>,
    tcp_stream: TcpStream,
    control_connection: Option<SocketAddrPair>,
    switchboard_msg_tx: Option<SwitchboardSender<Storage, User>>,
    mut shutdown: shutdown::Listener,
    failed_logins: Option<Arc<FailedLoginsCache>>,
) -> Result<JoinHandle<()>, ControlChanError>
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    let Config {
        storage,
        auth_pipeline,
        passive_ports,
        passive_host,
        ftps_config,
        ftps_required_control_chan,
        ftps_required_data_chan,
        ftps_session_reuse,
        ftps_negotiation,
        collect_metrics,
        idle_session_timeout,
        logger,
        site_md5: sitemd5,
        site_handlers,
        help_text,
        data_listener,
        presence_listener,
        active_passive_mode,
        binder,
        ..
    } = config;

    // Give this control connection its own isolated TLS resumption state so that its data
    // connections can only ever resume a TLS session established on this control connection.
    let ftps_config = ftps_config.for_control_connection();
    let tls_configured = matches!(ftps_config, FtpsConfig::On { .. });
    let storage_features = storage.supported_features();
    let (control_msg_tx, mut control_msg_rx): (Sender<ControlChanMsg>, Receiver<ControlChanMsg>) = channel(1);
    let (follow_up_reply_tx, mut follow_up_reply_rx): (Sender<Reply>, Receiver<Reply>) = channel(1);
    let local_addr = tcp_stream.local_addr()?;
    let mut session: Session<Storage, User> = Session::new(Arc::new(storage), tcp_stream.peer_addr()?)
        .ftps(ftps_config.clone())
        .ftps_session_reuse(ftps_session_reuse)
        .metrics(collect_metrics)
        .control_msg_tx(control_msg_tx.clone())
        .control_connection(control_connection)
        .failed_logins(failed_logins);
    if let Some(b) = binder {
        session = session.binder(b);
    }

    let mut logger = logger.new(slog::o!("trace-id" => format!("{}", session.trace_id), "source" => format!("{}", session.client_addr())));

    let shared_session: SharedSession<Storage, User> = Arc::new(Mutex::new(session));

    let event_chain = PrimaryEventHandler {
        logger: logger.clone(),
        session: shared_session.clone(),
        auth_pipeline: auth_pipeline.clone(),
        tls_configured,
        passive_ports,
        passive_host,
        tx_control_chan: control_msg_tx,
        tx_follow_up_reply: follow_up_reply_tx,
        local_addr,
        storage_features,
        tx_proxy_loop: switchboard_msg_tx.clone(),
        sitemd5,
        site_handlers,
        help_text,
        active_passive_mode,
    };

    let event_chain = EventDispatcherMiddleware::new(data_listener, presence_listener, event_chain);

    let event_chain = ActivePassiveEnforcerMiddleware {
        mode: active_passive_mode,
        next: event_chain,
    };

    // The data-channel TLS check must run after authentication so that unauthenticated
    // data commands get 530 rather than 534.
    let event_chain = FtpsDataChanEnforcerMiddleware {
        session: shared_session.clone(),
        ftps_requirement: ftps_required_data_chan,
        next: event_chain,
    };

    let event_chain = AuthMiddleware {
        session: shared_session.clone(),
        next: event_chain,
    };

    let event_chain = FtpsControlChanEnforcerMiddleware {
        session: shared_session.clone(),
        ftps_requirement: ftps_required_control_chan,
        next: event_chain,
    };

    let event_chain = LoggingMiddleware {
        logger: logger.clone(),
        sequence_nr: 0,
        next: event_chain,
    };

    let mut event_chain = MetricsMiddleware {
        collect_metrics,
        next: event_chain,
    };

    let greeting = Reply::new(ReplyCode::ServiceReady, config.greeting);
    let codec = FtpCodec::new();
    let mut control_channel: ControlChannel = codec.framed(ControlStream::plain(tcp_stream));

    if ftps_negotiation == FtpsNegotiation::Explicit {
        control_channel.send(greeting.clone()).await?;
    }

    let session_to_release = shared_session.clone();
    let control_loop = async move {
        if ftps_negotiation == FtpsNegotiation::Implicit {
            // The listeners await `spawn` in their accept loops, so the handshake must run in this
            // task: there, one slow or silent client would keep all others from connecting.
            let limit = idle_session_timeout.min(IMPLICIT_TLS_HANDSHAKE_TIMEOUT);
            let accepted = tokio::select! {
                accepted = tokio::time::timeout(limit, accept_tls(control_channel, &ftps_config)) => {
                    accepted.unwrap_or_else(|_| Err(std::io::Error::other(format!("not completed within {limit:?}"))))
                }
                _ = shutdown.listen() => {
                    slog::info!(logger, "Closing control connection during the implicit TLS handshake because of shutdown signal");
                    return;
                }
            };
            // On failure, close without a reply. The client did not negotiate TLS, so a reply would
            // go out in plaintext on a port that promises TLS.
            let (io, cert_chain) = match accepted {
                Ok(accepted) => accepted,
                Err(err) => {
                    slog::warn!(logger, "Closing control channel. Implicit TLS handshake failed: {}", err);
                    return;
                }
            };
            {
                // RFC 4217 does not define implicit FTPS. MS-FTPS does: act as if the client had
                // sent AUTH TLS, PBSZ 0 and PROT P. Not every server protects data connections from
                // the start (vsftpd does not), but a client may count on it and not send PROT P,
                // and the other choice would send its data in the clear. Clients that send PROT
                // are not affected by the initial value.
                // https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-ftps/ae1c1884-832f-4613-8816-d0cc0032ac43
                let mut session = shared_session.lock().await;
                session.cmd_tls = ControlChannelTls::Active;
                session.data_tls = true;
                session.cert_chain = cert_chain;
            }
            control_channel = FtpCodec::new().framed(io);
            if let Err(err) = control_channel.send(greeting).await {
                slog::warn!(logger, "Closing control channel. Could not send the greeting: {}", err);
                return;
            }
        }
        let (mut reply_sink, mut command_source) = control_channel.split();

        // The control channel event loop
        slog::info!(logger, "Starting control loop");
        loop {
            let incoming = {
                #[allow(unused_assignments)]
                let mut incoming = None;
                let mut timeout_delay = Box::pin(tokio::time::sleep(idle_session_timeout));
                tokio::select! {
                    cmd = command_source.next() => {
                        match cmd {
                            Some(cmd_result) => incoming = Some(cmd_result.flatten().map(Event::Command)),
                            None => {
                                slog::info!(logger, "Control connection was closed.");
                                incoming = Some(Ok(Event::InternalMsg(ControlChanMsg::ExitControlLoop)))
                            }
                        }
                    },
                    Some(msg) = control_msg_rx.recv() => {
                        incoming = Some(Ok(Event::InternalMsg(msg)));
                    },
                    _ = &mut timeout_delay => {
                        let session = shared_session.lock().await;
                        match session.has_open_data_channel() {
                            true => incoming = None,
                            false => incoming = Some(Err(ControlChanError::new(ControlChanErrorKind::ControlChannelTimeout)))
                        };
                    },
                    _ = shutdown.listen() => {
                        slog::info!(logger, "Closing open control connection because of shutdown signal");
                        incoming = Some(Ok(Event::InternalMsg(ControlChanMsg::ExitControlLoop)))
                        // TODO: Do we want to wait a bit for a data transfer to complete i.e. session.has_open_data_channel() is true?
                    }
                }
                incoming
            };
            match incoming {
                None => {} // Loop again
                Some(Ok(Event::InternalMsg(ControlChanMsg::ExitControlLoop))) => {
                    let _ = event_chain.handle(Event::InternalMsg(ControlChanMsg::ExitControlLoop)).await;
                    if let Some(tx) = switchboard_msg_tx
                        && let Err(err) = tx.send(SwitchboardMessage::CloseDataPortCommand(shared_session.clone())).await
                    {
                        slog::warn!(logger, "Could not send CloseDataPortCommand to channel: {}", err);
                        return;
                    };
                    slog::debug!(logger, "Exiting control loop");
                    return;
                }
                Some(Ok(event)) => {
                    if let Event::Command(Command::User { username }) = &event {
                        let s: String = String::from_utf8_lossy(username).into();
                        logger = logger.new(slog::o!("username" => s));
                    }

                    let auth_tls = matches!(event, Event::Command(Command::Auth { protocol: AuthParam::Tls }));
                    let clear_cmd_chan = matches!(event, Event::Command(Command::Ccc));

                    let handle_result = match event_chain.handle(event).await {
                        Err(e) => Err(e),
                        Ok(reply) => {
                            let transition = if auth_tls
                                && matches!(
                                    reply,
                                    Reply::CodeAndMsg {
                                        code: ReplyCode::AuthOkayNoDataNeeded,
                                        ..
                                    }
                                ) {
                                ControlChannelTransition::UpgradeToTls
                            } else if clear_cmd_chan
                                && matches!(
                                    reply,
                                    Reply::CodeAndMsg {
                                        code: ReplyCode::CommandOkay,
                                        ..
                                    }
                                )
                            {
                                ControlChannelTransition::DowngradeToPlaintext
                            } else {
                                ControlChannelTransition::None
                            };
                            let mut sent = reply_sink.send(reply).await;
                            // Some commands have a second reply. It must go out here: a client may have
                            // sent its next command already, and the select above could take that one
                            // first. It passes through the event chain to be logged and counted too.
                            while sent.is_ok()
                                && let Ok(reply) = follow_up_reply_rx.try_recv()
                            {
                                sent = match event_chain.handle(Event::InternalMsg(ControlChanMsg::CommandChannelReply(reply))).await {
                                    Ok(reply) => reply_sink.send(reply).await,
                                    Err(e) => Err(e),
                                };
                            }
                            sent.map(|()| transition)
                        }
                    };

                    match handle_result {
                        Err(chan_err) => {
                            slog::warn!(logger, "Event handler chain error: {:?}. Closing control connection", chan_err);
                            return;
                        }
                        Ok(ControlChannelTransition::None) => {}
                        Ok(ControlChannelTransition::UpgradeToTls) => {
                            // The 234 reply to AUTH TLS is out and the client starts the TLS
                            // handshake right after reading it, so TLS starts here, before
                            // anything else is read from the plain connection.
                            slog::info!(logger, "Upgrading control channel to TLS");
                            let channel = reply_sink.reunite(command_source).expect("halves of the same control channel");
                            // Nothing else limits the handshake: this loop is where the idle timeout and
                            // the shutdown signal are checked, and it stands still meanwhile.
                            let limit = idle_session_timeout.min(AUTH_TLS_HANDSHAKE_TIMEOUT);
                            let accepted = tokio::select! {
                                accepted = tokio::time::timeout(limit, accept_tls(channel, &ftps_config)) => {
                                    accepted.unwrap_or_else(|_| Err(std::io::Error::other(format!("handshake not completed within {limit:?}"))))
                                }
                                _ = shutdown.listen() => {
                                    slog::info!(logger, "Closing control connection during the TLS handshake because of shutdown signal");
                                    return;
                                }
                            };
                            let (io, cert_chain) = match accepted {
                                Ok(accepted) => accepted,
                                Err(err) => {
                                    slog::warn!(logger, "Closing control channel. Could not upgrade to TLS: {}", err);
                                    return;
                                }
                            };
                            if cert_chain.is_some() {
                                shared_session.lock().await.cert_chain = cert_chain;
                            }
                            let (sink, src) = FtpCodec::new().framed(io).split();
                            reply_sink = sink;
                            command_source = src;

                            if let Err(chan_err) = event_chain.handle(Event::InternalMsg(ControlChanMsg::SecureControlChannel)).await {
                                slog::warn!(logger, "Event handler chain error: {:?}. Closing control connection", chan_err);
                                return;
                            }
                        }
                        Ok(ControlChannelTransition::DowngradeToPlaintext) => {
                            // The 200 reply to CCC is out over TLS; shut down the TLS layer on
                            // the socket while leaving the underlying TCP stream open in plaintext
                            // (RFC 4217 §5).
                            slog::info!(logger, "Downgrading control channel to plaintext after CCC");
                            let channel = reply_sink.reunite(command_source).expect("halves of the same control channel");
                            let io = match downgrade_tls(channel).await {
                                Ok(downgraded) => downgraded,
                                Err(err) => {
                                    slog::warn!(logger, "Closing control channel. Could not downgrade from TLS: {}", err);
                                    return;
                                }
                            };
                            let (sink, src) = FtpCodec::new().framed(io).split();
                            reply_sink = sink;
                            command_source = src;

                            if let Err(chan_err) = event_chain.handle(Event::InternalMsg(ControlChanMsg::PlaintextControlChannel)).await {
                                slog::warn!(logger, "Event handler chain error: {:?}. Closing control connection", chan_err);
                                return;
                            }
                        }
                    }
                }
                Some(Err(e)) => {
                    let (reply, close_connection) = handle_control_channel_error(logger.clone(), e);
                    let result = reply_sink.send(reply).await;
                    if result.is_err() {
                        slog::warn!(logger, "Could not send error reply to client");
                        return;
                    }
                    if close_connection {
                        return;
                    }
                }
            }
        }
    };

    let jh = tokio::spawn(async move {
        control_loop.await;
        // Let go of a data connection that no transfer command has used, so that its data loop ends. The
        // data loop keeps the session alive and the session owns the senders that it waits for, so
        // otherwise all of them would stay until the data loop times out. The control loop has many
        // exits, so this is done here, once for all of them.
        //
        // A running transfer has taken its sender already and is not affected, but it keeps the session
        // locked. Don't wait for that here, because `Server::service` returns when this task ends.
        tokio::spawn(async move {
            let mut session = session_to_release.lock().await;
            session.data_cmd_tx = None;
            session.data_abort_tx = None;
        });
    });

    Ok(jh)
}

// gets the reply to be sent to the client and tells if the connection should be closed.
fn handle_control_channel_error(logger: slog::Logger, error: ControlChanError) -> (Reply, bool) {
    slog::warn!(logger, "Control channel error: {:?}", error);
    match error.kind() {
        ControlChanErrorKind::UnknownCommand { .. } => (Reply::new(ReplyCode::CommandSyntaxError, "Command not implemented"), false),
        ControlChanErrorKind::Utf8Error => (Reply::new(ReplyCode::CommandSyntaxError, "Invalid UTF8 in command"), true),
        ControlChanErrorKind::InvalidCommand => (Reply::new(ReplyCode::ParameterSyntaxError, "Invalid Parameter"), false),
        ControlChanErrorKind::CommandLineTooLong => (Reply::new(ReplyCode::CommandSyntaxError, "Command line too long"), true),
        ControlChanErrorKind::ControlChannelTimeout => (
            Reply::new(ReplyCode::ClosingControlConnection, "Session timed out. Closing control connection"),
            true,
        ),
        _ => (Reply::new(ReplyCode::LocalError, "Unknown internal server error, please try again later"), true),
    }
}

#[derive(Debug)]
struct PrimaryEventHandler<Storage, User>
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    logger: slog::Logger,
    session: SharedSession<Storage, User>,
    auth_pipeline: Arc<AuthenticationPipeline<User>>,
    tls_configured: bool,
    passive_ports: RangeInclusive<u16>,
    passive_host: PassiveHost,
    tx_control_chan: Sender<ControlChanMsg>,
    tx_follow_up_reply: Sender<Reply>,
    local_addr: SocketAddr,
    storage_features: u32,
    tx_proxy_loop: Option<SwitchboardSender<Storage, User>>,
    sitemd5: SiteMd5,
    site_handlers: Arc<HashMap<String, SiteCommand<Storage, User>>>,
    help_text: Option<Arc<[String]>>,
    active_passive_mode: ActivePassiveMode,
}

impl<Storage, User> PrimaryEventHandler<Storage, User>
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle_internal_msg(&self, msg: ControlChanMsg) -> Result<Reply, ControlChanError> {
        use self::ControlChanMsg::*;
        use SessionState::*;

        match msg {
            NotFound => Ok(Reply::new(ReplyCode::FileError, "File not found")),
            PermissionDenied => Ok(Reply::new(ReplyCode::FileError, "Permision denied")),
            SentData { .. } => Ok(Reply::new(ReplyCode::ClosingDataConnection, "Successfully sent")),
            WriteFailed => Ok(Reply::new(ReplyCode::TransientFileError, "Failed to write file")),
            ConnectionReset => Ok(Reply::new(ReplyCode::ConnectionClosed, "Datachannel unexpectedly closed")),
            WrittenData { .. } => Ok(Reply::new(ReplyCode::ClosingDataConnection, "File successfully written")),
            DataConnectionClosedAfterStor => Ok(Reply::new(ReplyCode::FileActionOkay, "unFTP holds your data for you")),
            DirectorySuccessfullyListed => Ok(Reply::new(ReplyCode::ClosingDataConnection, "Listed the directory")),
            DirectoryListFailure => Ok(Reply::new(ReplyCode::ClosingDataConnection, "Failed to list the directory")),
            CwdSuccess => Ok(Reply::new(ReplyCode::FileActionOkay, "Successfully changed working directory")),
            DelFileSuccess { .. } | RmDirSuccess { .. } => Ok(Reply::new(ReplyCode::FileActionOkay, "Successfully removed")),
            DelFail => Ok(Reply::new(ReplyCode::TransientFileError, "Failed to delete the file")),
            ExitControlLoop => Ok(Reply::none()),
            SecureControlChannel => {
                let mut session = self.session.lock().await;
                session.cmd_tls = ControlChannelTls::Active;
                Ok(Reply::none())
            }
            PlaintextControlChannel => {
                let mut session = self.session.lock().await;
                session.cmd_tls = ControlChannelTls::Cleared;
                Ok(Reply::none())
            }
            MkDirSuccess { path } => Ok(Reply::new(ReplyCode::DirCreated, commands::quoted_pathname(&path))),
            MkdirFail => Ok(Reply::new(ReplyCode::FileError, "Failed to create directory")),
            RenameSuccess { .. } => Ok(Reply::new(ReplyCode::FileActionOkay, "Renamed")),
            AuthSuccess { .. } => {
                let mut session = self.session.lock().await;
                session.state = WaitCmd;
                Ok(Reply::new(ReplyCode::UserLoggedIn, "User logged in, proceed"))
            }
            AuthFailed => {
                let mut session = self.session.lock().await;
                session.state = New; // According to RFC 959, a PASS command MUST precede a USER command
                Ok(Reply::new(ReplyCode::NotLoggedIn, "Authentication failed"))
            }
            StorageError(error_type) => match error_type.kind() {
                ErrorKind::ExceededStorageAllocationError => Ok(Reply::new(ReplyCode::ExceededStorageAllocation, "Exceeded storage allocation")),
                ErrorKind::FileNameNotAllowedError => Ok(Reply::new(ReplyCode::BadFileName, "File name not allowed")),
                ErrorKind::InsufficientStorageSpaceError => Ok(Reply::new(ReplyCode::OutOfSpace, "Insufficient storage space")),
                ErrorKind::LocalError => Ok(Reply::new(ReplyCode::LocalError, "Local error")),
                ErrorKind::PageTypeUnknown => Ok(Reply::new(ReplyCode::PageTypeUnknown, "Page type unknown")),
                ErrorKind::TransientFileNotAvailable => Ok(Reply::new(ReplyCode::TransientFileError, "File not found")),
                ErrorKind::PermanentFileNotAvailable => Ok(Reply::new(ReplyCode::FileError, "File not found")),
                ErrorKind::PermanentDirectoryNotAvailable => Ok(Reply::new(ReplyCode::FileError, "Directory not found")),
                ErrorKind::PermanentDirectoryNotEmpty => Ok(Reply::new(ReplyCode::FileError, "Directory not empty")),
                ErrorKind::PermissionDenied => Ok(Reply::new(ReplyCode::FileError, "Permission denied")),
                ErrorKind::CommandNotImplemented => Ok(Reply::new(ReplyCode::CommandNotImplemented, "Command not implemented")),
                ErrorKind::ConnectionClosed => Ok(Reply::new(ReplyCode::ConnectionClosed, "Connection closed")),
            },
            CommandChannelReply(reply) => Ok(reply),
        }
    }

    #[tracing_attributes::instrument]
    async fn handle_command(&self, cmd: Command) -> Result<Reply, ControlChanError> {
        let args = CommandContext {
            parsed_command: cmd.clone(),
            session: self.session.clone(),
            auth_pipeline: self.auth_pipeline.clone(),
            tls_configured: self.tls_configured,
            passive_ports: self.passive_ports.clone(),
            passive_host: self.passive_host.clone(),
            tx_control_chan: self.tx_control_chan.clone(),
            tx_follow_up_reply: self.tx_follow_up_reply.clone(),
            local_addr: self.local_addr,
            storage_features: self.storage_features,
            tx_prebound_loop: self.tx_proxy_loop.clone(),
            logger: self.logger.clone(),
            sitemd5: self.sitemd5,
            site_handlers: self.site_handlers.clone(),
        };

        let handler: Box<dyn CommandHandler<Storage, User>> = match cmd {
            Command::User { username } => Box::new(commands::User::new(username)),
            Command::Pass { password } => Box::new(commands::Pass::new(password)),
            Command::Syst => Box::new(commands::Syst),
            Command::Stat { path } => Box::new(commands::Stat::new(path)),
            Command::Acct { .. } => Box::new(commands::Acct),
            Command::Type => Box::new(commands::Type),
            Command::Stru { structure } => Box::new(commands::Stru::new(structure)),
            Command::Mode { mode } => Box::new(commands::Mode::new(mode)),
            Command::Help => Box::new(commands::Help::new(self.help_text.clone())),
            Command::HelpSite { command } => Box::new(commands::HelpSite::new(command)),
            Command::Noop => Box::new(commands::Noop),
            Command::Pasv => Box::new(commands::Pasv::new()),
            Command::Epsv => Box::new(commands::Epsv::new()),
            Command::Port { addr } => Box::new(commands::Port::new(addr)),
            Command::Eprt { addr } => Box::new(commands::Eprt::new(addr)),
            Command::Retr { .. } => Box::new(commands::Retr),
            Command::Stor { .. } => Box::new(commands::Stor),
            Command::List { .. } => Box::new(commands::List),
            Command::Nlst { .. } => Box::new(commands::Nlst),
            Command::Feat => Box::new(commands::Feat::new(self.active_passive_mode)),
            Command::Pwd => Box::new(commands::Pwd),
            Command::Cwd { path } => Box::new(commands::Cwd::new(path)),
            Command::Cdup => Box::new(commands::Cdup),
            Command::Opts { option } => Box::new(commands::Opts::new(option)),
            Command::Dele { path } => Box::new(commands::Dele::new(path)),
            Command::Rmd { path } => Box::new(commands::Rmd::new(path)),
            Command::Quit => Box::new(commands::Quit),
            Command::Mkd { path } => Box::new(commands::Mkd::new(path)),
            Command::Allo { .. } => Box::new(commands::Allo),
            Command::Abor => Box::new(commands::Abor),
            Command::Stou => Box::new(commands::Stou),
            Command::Rnfr { file } => Box::new(commands::Rnfr::new(file)),
            Command::Rnto { file } => Box::new(commands::Rnto::new(file)),
            Command::Auth { protocol } => Box::new(commands::Auth::new(protocol)),
            Command::Pbsz {} => Box::new(commands::Pbsz),
            Command::Ccc => Box::new(commands::Ccc),
            Command::Prot { param } => Box::new(commands::Prot::new(param)),
            Command::Size { file } => Box::new(commands::Size::new(file)),
            Command::Rest { offset } => Box::new(commands::Rest::new(offset)),
            Command::Mdtm { file } => Box::new(commands::Mdtm::new(file)),
            Command::Mfmt { modified, file } => Box::new(commands::Mfmt::new(modified, file)),
            Command::Md5 { file } => Box::new(commands::Md5::new(file)),
            Command::Mlst { path } => Box::new(commands::Mlst::new(path)),
            Command::Mlsd { .. } => Box::new(commands::Mlsd),
            Command::Appe { .. } => Box::new(commands::Appe),
            Command::Site { command, arguments } => Box::new(commands::Site::new(command, arguments)),
            Command::Other { .. } => return Ok(Reply::new(ReplyCode::CommandSyntaxError, "Command not implemented")),
        };

        handler.handle(args).await
    }
}

#[async_trait]
impl<Storage, User> ControlChanMiddleware for PrimaryEventHandler<Storage, User>
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    async fn handle(&mut self, event: Event) -> Result<Reply, ControlChanError> {
        match event {
            Event::Command(cmd) => self.handle_command(cmd).await,
            Event::InternalMsg(msg) => self.handle_internal_msg(msg).await,
        }
    }
}
