//! The Modify Fact: Modification Time (`MFMT`) command, which sets the modification time of a file.
//!
//! See [draft-somers-ftp-mfxx](https://datatracker.ietf.org/doc/html/draft-somers-ftp-mfxx-04#section-3).

use crate::{
    auth::UserDetail,
    server::{
        chancomms::ControlChanMsg,
        controlchan::{
            Reply, ReplyCode,
            error::{ControlChanError, ControlChanErrorKind},
            handler::{CommandContext, CommandHandler},
        },
    },
    storage::{FEATURE_MFMT, StorageBackend},
};
use async_trait::async_trait;
use std::{path::PathBuf, sync::Arc, time::SystemTime};
use time::{UtcDateTime, macros::format_description};

#[derive(Debug)]
pub struct Mfmt {
    modified: UtcDateTime,
    path: PathBuf,
}

impl Mfmt {
    pub fn new(modified: UtcDateTime, path: PathBuf) -> Self {
        Mfmt { modified, path }
    }
}

/// Converts without panicking when the platform cannot represent the time, such as years before
/// 1601 on Windows.
fn system_time(utc: UtcDateTime) -> Option<SystemTime> {
    let since_epoch = utc - UtcDateTime::UNIX_EPOCH;
    if since_epoch.is_negative() {
        SystemTime::UNIX_EPOCH.checked_sub(since_epoch.unsigned_abs())
    } else {
        SystemTime::UNIX_EPOCH.checked_add(since_epoch.unsigned_abs())
    }
}

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Mfmt
where
    User: UserDetail,
    Storage: StorageBackend<User> + 'static,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError> {
        if args.storage_features & FEATURE_MFMT == 0 {
            return Ok(Reply::new(ReplyCode::CommandNotImplemented, "Not supported by the selected storage back-end."));
        }
        let Some(modified) = system_time(self.modified) else {
            return Ok(Reply::new(ReplyCode::ParameterSyntaxError, "Modification time is out of range"));
        };
        let timestamp = self
            .modified
            .format(format_description!("[year][month][day][hour][minute][second]"))
            .map_err(|_| ControlChanError::new(ControlChanErrorKind::InternalServerError))?;
        let success = Reply::new(ReplyCode::FileStatus, format!("Modify={timestamp}; {}", self.path.display()));

        let session = args.session.lock().await;
        let user = session.user.clone();
        let storage = Arc::clone(&session.storage);
        let path = session.cwd.join(&self.path);
        let tx = args.tx_control_chan.clone();
        let logger = args.logger;

        tokio::spawn(async move {
            let message = match storage.set_modified((*user).as_ref().unwrap(), &path, modified).await {
                Ok(()) => ControlChanMsg::CommandChannelReply(success),
                Err(err) => {
                    slog::warn!(logger, "MFMT: Failed to set the modification time of {:?}: {}", path, err);
                    ControlChanMsg::StorageError(err)
                }
            };
            if let Err(err) = tx.send(message).await {
                slog::warn!(logger, "MFMT: Could not send internal message to notify of the result: {}", err);
            }
        });
        Ok(Reply::none())
    }
}
