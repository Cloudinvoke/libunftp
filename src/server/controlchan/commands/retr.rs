//! The RFC 959 Retrieve (`RETR`) command
//
// This command causes the server-DTP to transfer a copy of the
// file, specified in the pathname, to the server- or user-DTP
// at the other end of the data connection.  The status and
// contents of the file at the server site shall be unaffected.

use crate::{
    auth::UserDetail,
    metrics,
    server::{
        ReplyCode,
        chancomms::{DataChanCmd, DataChanRequest},
        controlchan::{
            Reply,
            command::Command,
            error::ControlChanError,
            handler::{CommandContext, CommandHandler},
        },
        session::SharedSession,
    },
    storage::{ErrorKind, Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::sync::Arc;
use unftp_core::auth::StoragePermissions;

#[derive(Debug)]
pub struct Retr;

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Retr
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError> {
        let (cmd, path): (DataChanCmd, String) = match args.parsed_command.clone() {
            Command::Retr { path } => {
                let path_clone = path.clone();
                (DataChanCmd::Retr { path }, path_clone)
            }
            _ => panic!("Programmer error, expected command to be RETR"),
        };

        let logger = args.logger;
        if is_missing(&args.session, &path).await {
            slog::warn!(logger, "RETR: file not found: {:?}", path);
            let mut session = args.session.lock().await;
            session.close_data_channel().await;
            // The offset was meant for this command, so the next one must not get it.
            let start_pos = std::mem::take(&mut session.start_pos);
            // The data channel registers the outcome of the transfers that it gets to see.
            if start_pos == 0 {
                metrics::inc_transferred("retr", "client-error");
            }
            return Ok(Reply::new(ReplyCode::FileError, "File not found"));
        }

        let mut session = args.session.lock().await;
        let start_pos = std::mem::take(&mut session.start_pos);
        match session.data_cmd_tx.take() {
            Some(tx) => {
                let request = DataChanRequest {
                    command: cmd,
                    data_tls: session.data_tls,
                    start_pos,
                };
                tokio::spawn(async move {
                    if let Err(err) = tx.send(request).await {
                        slog::warn!(logger, "RETR: could not notify data channel to respond with RETR. {}", err);
                    }
                });
                Ok(Reply::new(ReplyCode::FileStatusOkay, "Sending data"))
            }
            None => {
                slog::warn!(logger, "RETR: no data connection established for RETRing {:?}", path);

                Ok(Reply::new(ReplyCode::CantOpenDataConnection, "No data connection established"))
            }
        }
    }
}

// Tells if a file is known not to exist, so that RETR can refuse it before the 150 reply.
//
// [RFC 959 section 5.4](https://www.rfc-editor.org/rfc/rfc959#section-5.4) lists 550 as a reply to RETR
// instead of 150, not after it, and some clients take the 150 as proof that the file exists. There are
// scanners that look for a free file name with RETR, and they never get to STOR if every name seems to
// be in use.
//
// Only a definite answer counts. After any other error the transfer is attempted, because a storage
// back-end may be able to serve a file that it can't describe.
async fn is_missing<Storage, User>(session: &SharedSession<Storage, User>, path: &str) -> bool
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    // The session must not stay locked during the lookup, which can take long.
    let (user, storage, path) = {
        let session = session.lock().await;
        if session.data_cmd_tx.is_none() {
            // The reply is 425, whether the file exists or not.
            return false;
        }
        (session.user.clone(), Arc::clone(&session.storage), session.cwd.join(path))
    };
    let Some(user) = user.as_ref() else { return false };
    // The lookup is part of the download, so it needs that permission and not STAT. Without the permission
    // the transfer is attempted and fails, so the replies don't tell which files exist.
    let metadata = storage.operation_metadata(user, &path, StoragePermissions::GET).await;
    matches!(metadata, Err(err) if err.kind() == ErrorKind::PermanentFileNotAvailable)
}
