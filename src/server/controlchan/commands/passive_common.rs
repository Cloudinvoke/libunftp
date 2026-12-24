//! Contains shared code for the PASV and EPSV commands.

use crate::{
    auth::UserDetail,
    server::{
        ControlChanErrorKind, ControlChanMsg,
        chancomms::{DataChanRequest, SwitchboardMessage, SwitchboardSender},
        controlchan::{
            Reply, ReplyCode,
            error::ControlChanError,
            handler::{CommandContext, follow_up},
        },
        datachan,
        session::SharedSession,
    },
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::{fmt::Debug, io, net::SocketAddr, ops::RangeInclusive, sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::{
    mpsc::{Receiver, Sender, channel},
    oneshot,
};

const BIND_RETRIES: u8 = 10;
const LISTEN_BACKLOG: u32 = 1024;
#[cfg(not(test))]
const PASSIVE_ACCEPT_TIMEOUT: Duration = Duration::from_secs(15);
// The unit tests below wait for this timeout.
#[cfg(test)]
const PASSIVE_ACCEPT_TIMEOUT: Duration = Duration::from_secs(1);

#[async_trait]
pub(crate) trait LegacyReplyProducer<Storage, User>: Send + Sync + Debug
where
    Storage: StorageBackend<User> + 'static,
    User: UserDetail + 'static,
{
    async fn build_reply(&self, args: &CommandContext<Storage, User>, port: u16) -> Result<Reply, ControlChanError>;
}

#[tracing_attributes::instrument]
pub(crate) fn try_port_range(local_addr: SocketAddr, passive_ports: RangeInclusive<u16>) -> io::Result<TcpListener> {
    try_port_range_with_listener(local_addr, passive_ports, |socket| socket.listen(LISTEN_BACKLOG))
}

// Keep listener creation inside the allocation attempt. Injecting this operation lets tests
// force Linux's bind/listen collision without depending on thread scheduling.
fn try_port_range_with_listener(
    local_addr: SocketAddr,
    passive_ports: RangeInclusive<u16>,
    mut listen: impl FnMut(TcpSocket) -> io::Result<TcpListener>,
) -> io::Result<TcpListener> {
    // A dual-stack control connection has an IPv4-mapped local address. Bind an IPv4 socket for it so the
    // passive port is bound to the same address that the PASV reply advertises.
    let ip = local_addr.ip().to_canonical();
    // The range can hold 65536 ports, which is too many to count with a u16.
    let rng_length = (u32::from(*passive_ports.end()) + 1).saturating_sub(u32::from(*passive_ports.start()));
    if rng_length == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The passive port range is empty"));
    }

    let mut listener: io::Result<TcpListener> = Err(io::Error::new(io::ErrorKind::InvalidInput, "Bind retries cannot be 0"));

    for _ in 1..BIND_RETRIES {
        let random_u32 = {
            let mut data = [0; 4];
            getrandom::fill(&mut data).expect("Error generating random port");
            u32::from_ne_bytes(data)
        };

        let port = random_u32 % rng_length + *passive_ports.start() as u32;
        let s = match ip {
            std::net::IpAddr::V4(_) => TcpSocket::new_v4()?,
            std::net::IpAddr::V6(_) => TcpSocket::new_v6()?,
        };
        // Lets the port be bound again while an earlier connection on it is in TIME_WAIT (#526). On
        // Windows it would also let it be bound while another session is listening on it, and
        // Windows allows a bind over TIME_WAIT without it.
        #[cfg(not(windows))]
        s.set_reuseaddr(true)?;
        // On Linux two sessions can both bind the same port with SO_REUSEADDR, and only the first
        // to listen gets it: the other's listen fails with EADDRINUSE, so it tries another port (#614).
        listener = s.bind(std::net::SocketAddr::new(ip, port as u16)).and_then(|()| listen(s));
        if listener.is_ok() {
            break;
        }
    }

    listener
}

// modifies the session by adding channels that are used to communicate with the data connection
// processing loop.
#[tracing_attributes::instrument]
async fn setup_inter_loop_comms<S, U>(session: SharedSession<S, U>, control_loop_tx: Sender<ControlChanMsg>)
where
    U: UserDetail + 'static,
    S: StorageBackend<U> + 'static,
    S::Metadata: Metadata,
{
    let (cmd_tx, cmd_rx): (Sender<DataChanRequest>, Receiver<DataChanRequest>) = channel(1);
    let (data_abort_tx, data_abort_rx): (Sender<()>, Receiver<()>) = channel(1);

    let mut session = session.lock().await;
    session.data_cmd_tx = Some(cmd_tx);
    session.data_cmd_rx = Some(cmd_rx);
    session.data_abort_tx = Some(data_abort_tx);
    session.data_abort_rx = Some(data_abort_rx);
    session.control_msg_tx = Some(control_loop_tx);
}

// Returns the reply to a command that gave up an awaited data connection. If a transfer command was
// waiting for that connection, `transfer_reply` completes it first: after its 150 reply it still needs
// a completion reply, and replies are sent in the order of the commands
// ([RFC 959 section 5.4](https://www.rfc-editor.org/rfc/rfc959#section-5.4)). A handler returns only
// one reply, so in that case the reply to the command itself is queued to follow it. The client may
// have sent its next command already, and the reply to that one must come after both.
pub(super) fn complete_waiting_transfer(
    tx_follow_up: &Sender<ControlChanMsg>,
    transfer_was_waiting: bool,
    transfer_reply: Reply,
    reply: Reply,
) -> Result<Reply, ControlChanError> {
    if !transfer_was_waiting {
        return Ok(reply);
    }
    follow_up(tx_follow_up, ControlChanMsg::CommandChannelReply(reply))?;
    Ok(transfer_reply)
}

// The completion reply for a transfer command whose data connection was never opened.
pub(super) fn not_connected_reply() -> Reply {
    Reply::new(ReplyCode::CantOpenDataConnection, "Data connection was not opened")
}

// Opens a data port for PASV or EPSV, in place of one that the client asked for earlier and did not use.
#[tracing_attributes::instrument]
pub(super) async fn handle<S, U, T>(cmd: &T, args: CommandContext<S, U>) -> Result<Reply, ControlChanError>
where
    U: UserDetail + 'static,
    S: StorageBackend<U> + 'static,
    S::Metadata: Metadata,
    T: LegacyReplyProducer<S, U>,
{
    let tx_follow_up = args.tx_follow_up.clone();
    // Close the previous port before opening one, as the passive port range may have no other.
    let transfer_was_waiting = args.session.lock().await.cancel_awaited_data_connection().await;
    let reply = match args.tx_prebound_loop.clone() {
        Some(tx) => handle_delegated_mode(cmd, args, tx).await,
        None => handle_legacy_mode(cmd, args).await,
    }?;
    complete_waiting_transfer(&tx_follow_up, transfer_was_waiting, not_connected_reply(), reply)
}

// For legacy mode we choose a data port here and start listening on it while letting the control
// channel know (via method return) what the address is that the client should connect to.
#[tracing_attributes::instrument]
async fn handle_legacy_mode<S, U, T>(cmd: &T, args: CommandContext<S, U>) -> Result<Reply, ControlChanError>
where
    U: UserDetail + 'static,
    S: StorageBackend<U> + 'static,
    S::Metadata: Metadata,
    T: LegacyReplyProducer<S, U>,
{
    let binder = args.session.lock().await.binder.clone();
    let listener = match binder {
        Some(binder) => binder
            .lock()
            .await
            .bind(args.local_addr.ip().to_canonical(), args.passive_ports.clone())
            .await
            .and_then(|socket| socket.listen(LISTEN_BACKLOG)),
        None => try_port_range(args.local_addr, args.passive_ports.clone()),
    };
    let listener = match listener {
        Err(_) => return Ok(Reply::new(ReplyCode::CantOpenDataConnection, "No data connection established")),
        Ok(l) => l,
    };

    let port = listener.local_addr()?.port();

    let reply = cmd.build_reply(&args, port).await?;
    if can_connect(&reply) {
        setup_inter_loop_comms(args.session.clone(), args.tx_control_chan.clone()).await;
        // The session stays locked until it has the handle of the task, so the task can't end first.
        let mut session = args.session.lock().await;
        let control_ip = session.client_addr().ip();
        // The task must not keep the session alive: dropping the session is what closes the port when
        // the control connection ends.
        let weak_session = Arc::downgrade(&args.session);
        // Open the data connection in a new task and process it.
        // We cannot await this since we first need to let the client know where to connect :-)
        session.passive_listener = Some(tokio::spawn(async move {
            // Timeout if the client doesn't connect to the socket in a while, to avoid leaving the socket hanging open permanently.
            // Keep accepting until the deadline if a peer from a mismatched IP races the client.
            let deadline = tokio::time::Instant::now() + PASSIVE_ACCEPT_TIMEOUT;
            loop {
                match tokio::time::timeout_at(deadline, listener.accept()).await {
                    Ok(Ok((mut socket, peer_addr))) => {
                        let (controlchan_ip, datachan_ip) = datachan::canonical_peer_ips(control_ip, peer_addr.ip());
                        if controlchan_ip != datachan_ip {
                            slog::warn!(
                                args.logger,
                                "Closing datachannel for IP ({}) that does not match the IP({}) of the control channel.",
                                datachan_ip,
                                controlchan_ip
                            );
                            if let Err(err) = socket.shutdown().await {
                                slog::debug!(args.logger, "Couldn't close rejected datachannel socket: {:?}", err);
                            }
                            continue;
                        }
                        if let Some(session) = weak_session.upgrade() {
                            // Pass the address on, as asking the socket for it fails if the client has reset
                            // the connection. The session would then keep waiting for a connection.
                            datachan::spawn_processing(args.logger, session, socket, Some(peer_addr.ip())).await;
                        }
                        return;
                    }
                    Ok(Err(e)) => {
                        slog::error!(args.logger, "Error waiting for data connection: {}", e);
                        break;
                    }
                    Err(_) => {
                        slog::warn!(args.logger, "Client did not connect to data port in time");
                        break;
                    }
                }
            }

            // Nobody can connect anymore, so let the next transfer command fail with 425 instead of
            // waiting forever, and do the same for one that is waiting already.
            drop(listener);
            let Some(session) = weak_session.upgrade() else { return };
            let transfer_was_waiting = {
                let mut session = session.lock().await;
                // Detach this task first, or it would cancel itself.
                session.passive_listener = None;
                session.cancel_awaited_data_connection().await
            };
            if transfer_was_waiting && let Err(err) = args.tx_control_chan.send(ControlChanMsg::CommandChannelReply(not_connected_reply())).await {
                slog::warn!(args.logger, "Could not notify control channel of the missing data connection: {}", err);
            }
        }));
    }

    Ok(reply)
}

// For delegated mode, we prepare the session and let the listener loop know (via channel) that it
// should choose a data port and check for connections on it.
#[tracing_attributes::instrument]
async fn handle_delegated_mode<S, U, T>(cmd: &T, mut args: CommandContext<S, U>, tx: SwitchboardSender<S, U>) -> Result<Reply, ControlChanError>
where
    U: UserDetail + 'static,
    S: StorageBackend<U> + 'static,
    S::Metadata: Metadata,
    T: LegacyReplyProducer<S, U>,
{
    let (connection, previous) = {
        let mut session = args.session.lock().await;
        (session.control_connection, session.switchboard_active_datachan.take())
    };
    let Some(connection) = connection else {
        slog::error!(args.logger, "Could not allocate port for session without connection details");
        return Ok(Reply::new(ReplyCode::CantOpenDataConnection, "Could not allocate passive port"));
    };
    // The address that the client knows. In proxy protocol mode that is the one of the proxy.
    args.local_addr = connection.destination;

    let (reply_tx, reply_rx) = oneshot::channel();
    tx.send(SwitchboardMessage::AssignDataPortCommand {
        session: args.session.clone(),
        client: connection.source.ip(),
        previous,
        reply_tx,
    })
    .await
    .map_err(|_| ControlChanErrorKind::InternalServerError)?;

    let data_port = match reply_rx.await {
        Ok(Ok(data_port)) => data_port,
        Ok(Err(_)) => return Ok(Reply::new(ReplyCode::CantOpenDataConnection, "Could not allocate passive port")),
        Err(_) => return Ok(Reply::new(ReplyCode::CantOpenDataConnection, "Internal error: Channel closed")),
    };

    // Not in the listener loop, as this may have to look up a host name, and that loop serves all clients.
    let reply = cmd.build_reply(&args, data_port.port()).await?;
    if !can_connect(&reply) {
        tx.send(SwitchboardMessage::CloseDataPortCommand(args.session, data_port))
            .await
            .map_err(|_| ControlChanErrorKind::InternalServerError)?;
        return Ok(reply);
    }
    args.session.lock().await.switchboard_active_datachan = Some(data_port);
    // Not any earlier: until the port is assigned, the previous one still leads to this session,
    // and a late connection to it would be taken for the new one.
    setup_inter_loop_comms(args.session, args.tx_control_chan).await;
    Ok(reply)
}

// Whether the reply gives the client a port to connect to.
fn can_connect(reply: &Reply) -> bool {
    match reply {
        Reply::None => true,
        Reply::CodeAndMsg { code, .. } | Reply::MultiLine { code, .. } => (200..=399).contains(&(*code as u32)),
    }
}

#[cfg(test)]
mod tests {
    use super::{PASSIVE_ACCEPT_TIMEOUT, try_port_range};
    use crate::ServerBuilder;
    use std::{
        net::{Ipv4Addr, SocketAddr},
        time::Duration,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
    };
    use unftp_core::auth::DefaultUser;
    use unftp_sbe_fs::Filesystem;

    // These tests of the accept timeout are here and not in `tests/`, because only here is it short.
    struct Client(BufReader<TcpStream>);

    impl Client {
        // Logs in to a server of its own, which serves the source of this crate.
        async fn log_in() -> Self {
            let server = ServerBuilder::<Filesystem, DefaultUser>::new(Box::new(|| Filesystem::new(env!("CARGO_MANIFEST_DIR")).unwrap()))
                .build()
                .unwrap();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let control = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move { server.service(stream).await });
            let mut client = Client(BufReader::new(control));
            assert!(client.reply().await.starts_with("220 "));
            assert!(client.command("USER anonymous").await.starts_with("331 "));
            assert!(client.command("PASS anonymous").await.starts_with("230 "));
            client
        }

        async fn reply(&mut self) -> String {
            let mut line = String::new();
            tokio::time::timeout(PASSIVE_ACCEPT_TIMEOUT * 5, self.0.read_line(&mut line))
                .await
                .expect("no reply")
                .unwrap();
            line
        }

        async fn command(&mut self, command: &str) -> String {
            self.0.get_mut().write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
            self.reply().await
        }

        async fn epsv(&mut self) -> SocketAddr {
            let reply = self.command("EPSV").await;
            assert!(reply.starts_with("229 "), "{reply}");
            (Ipv4Addr::LOCALHOST, reply.split('|').nth(3).unwrap().parse().unwrap()).into()
        }
    }

    #[tokio::test]
    async fn a_transfer_command_after_the_accept_timeout_gets_425() {
        let mut client = Client::log_in().await;
        let addr = client.epsv().await;
        tokio::time::sleep(PASSIVE_ACCEPT_TIMEOUT + Duration::from_millis(500)).await;
        assert!(TcpStream::connect(addr).await.is_err());
        assert!(client.command("NLST").await.starts_with("425 "));

        let addr = client.epsv().await;
        let _data = TcpStream::connect(addr).await.unwrap();
        assert!(client.command("NLST").await.starts_with("150 "));
        assert!(client.reply().await.starts_with("226 "));
    }

    // A client may send the transfer command first and connect later. If it never connects, RFC 959
    // section 5.4 lists 425 as a completion reply after 150.
    #[tokio::test]
    async fn a_transfer_command_waiting_at_the_accept_timeout_gets_425_once() {
        let mut client = Client::log_in().await;
        client.epsv().await;
        assert!(client.command("NLST").await.starts_with("150 "));
        assert!(client.reply().await.starts_with("425 "));
        assert!(client.command("NOOP").await.starts_with("200 "));
        assert!(client.command("NLST").await.starts_with("425 "));
    }

    // Whether the server still accepts these connections is a matter of luck. In both cases each
    // command must get its replies, and the listing must be complete if the reply says so.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_connection_at_the_accept_timeout_works_or_gets_425() {
        let clients: Vec<_> = (0..40)
            .map(|i| {
                tokio::spawn(async move {
                    let mut client = Client::log_in().await;
                    let addr = client.epsv().await;
                    let connect_at = tokio::time::Instant::now() + PASSIVE_ACCEPT_TIMEOUT - Duration::from_millis(10) + Duration::from_micros(500) * i;
                    let command_first = i % 2 == 0;
                    if command_first {
                        assert!(client.command("NLST").await.starts_with("150 "));
                    }
                    tokio::time::sleep_until(connect_at).await;
                    let data = TcpStream::connect(addr).await;
                    let mut reply = if command_first { client.reply().await } else { client.command("NLST").await };
                    if reply.starts_with("150 ") {
                        reply = client.reply().await;
                    }
                    if !reply.starts_with("425 ") {
                        assert!(reply.starts_with("226 "), "{reply}");
                        let mut listing = String::new();
                        data.unwrap().read_to_string(&mut listing).await.unwrap();
                        assert!(listing.contains("Cargo.toml"));
                    }
                    assert!(client.command("NOOP").await.starts_with("200 "));
                })
            })
            .collect();
        for client in clients {
            client.await.unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn listen_collision_retries_and_can_exhaust_attempts() {
        use super::{BIND_RETRIES, LISTEN_BACKLOG, try_port_range_with_listener};
        use std::io::ErrorKind;
        use tokio::net::TcpSocket;

        // Bind the competitor before either socket listens, then make it win. This
        // forces the reported kernel failure at listen, rather than at bind.
        for always_collide in [false, true] {
            let mut attempts = 0;
            let result = try_port_range_with_listener(SocketAddr::from((Ipv4Addr::LOCALHOST, 21)), 0..=0, |socket| {
                attempts += 1;
                if always_collide || attempts == 1 {
                    let competitor = TcpSocket::new_v4().unwrap();
                    competitor.set_reuseaddr(true).unwrap();
                    competitor.bind(socket.local_addr().unwrap()).unwrap();
                    let _winner = competitor.listen(LISTEN_BACKLOG).unwrap();
                    let result = socket.listen(LISTEN_BACKLOG);
                    assert_eq!(result.as_ref().unwrap_err().kind(), ErrorKind::AddrInUse);
                    result
                } else {
                    socket.listen(LISTEN_BACKLOG)
                }
            });
            if always_collide {
                assert_eq!(result.unwrap_err().kind(), ErrorKind::AddrInUse);
                assert_eq!(attempts, BIND_RETRIES - 1);
            } else {
                let listener = result.unwrap();
                assert_eq!(attempts, 2);
                let client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
                let (_, peer) = listener.accept().await.unwrap();
                assert_eq!(peer, client.local_addr().unwrap());
            }
        }
    }

    // Two sessions must never get the same passive port: the second listener would take or reset
    // the first session's data connection.
    #[tokio::test]
    async fn a_listening_passive_port_is_not_handed_out_again() {
        let local_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 21));
        let listener = try_port_range(local_addr, 0..=0).unwrap();
        let port = listener.local_addr().unwrap().port();

        assert!(try_port_range(local_addr, port..=port).is_err());
    }

    // A session's passive port closes its data connection first, which leaves the port in
    // TIME_WAIT. The next session must still be able to get it (#526).
    #[tokio::test]
    async fn a_passive_port_in_time_wait_is_handed_out_again() {
        let local_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 21));
        let listener = try_port_range(local_addr, 0..=0).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
        let (server_side, _) = listener.accept().await.unwrap();
        drop(server_side);
        assert_eq!(client.read(&mut [0; 1]).await.unwrap(), 0);
        drop(client);
        drop(listener);

        let rebound = try_port_range(local_addr, port..=port).unwrap();
        assert_eq!(rebound.local_addr().unwrap().port(), port);
    }
}
