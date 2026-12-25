//! Shared setup for active data connections (`PORT` and `EPRT`).

use super::passive_common::{complete_waiting_transfer, not_connected_reply};
use crate::{
    auth::UserDetail,
    server::{
        ControlChanMsg,
        chancomms::DataChanRequest,
        controlchan::{Reply, error::ControlChanError},
        datachan,
        session::SharedSession,
    },
    storage::{Metadata, StorageBackend},
};
use tokio::{
    net::TcpStream,
    sync::mpsc::{Receiver, Sender, channel},
};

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

// Makes `stream` the data connection of the session, in place of one that the client asked for earlier
// and did not open. Returns the reply to the command, for which `reply` is the normal one.
#[tracing_attributes::instrument]
pub(super) async fn use_data_connection<S, U>(
    logger: slog::Logger,
    session: SharedSession<S, U>,
    tx_control_chan: Sender<ControlChanMsg>,
    tx_follow_up_reply: Sender<Reply>,
    stream: TcpStream,
    reply: Reply,
) -> Result<Reply, ControlChanError>
where
    U: UserDetail + 'static,
    S: StorageBackend<U> + 'static,
    S::Metadata: Metadata,
{
    let transfer_was_waiting = session.lock().await.cancel_awaited_data_connection().await;
    setup_inter_loop_comms(session.clone(), tx_control_chan).await;
    datachan::spawn_processing(logger, session, stream, None).await;
    complete_waiting_transfer(&tx_follow_up_reply, transfer_was_waiting, not_connected_reply(), reply)
}
