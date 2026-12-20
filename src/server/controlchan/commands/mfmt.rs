//! The Modify Fact: Modification Time (`MFMT`) command, which sets the modification time of a file.
//!
//! See [draft-somers-ftp-mfxx](https://datatracker.ietf.org/doc/html/draft-somers-ftp-mfxx-04#section-3).

use crate::{
    auth::UserDetail,
    server::{
        chancomms::ControlChanMsg,
        controlchan::{
            Reply, ReplyCode,
            error::ControlChanError,
            handler::{CommandContext, CommandHandler},
        },
    },
    storage::{FEATURE_MFMT, StorageBackend},
};
use async_trait::async_trait;
use std::{path::PathBuf, sync::Arc, time::SystemTime};
use time::{UtcDateTime, format_description::FormatItem, macros::format_description};

const RFC3659_TIME: &[FormatItem<'_>] = format_description!("[year][month][day][hour][minute][second]");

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

/// Formats a time as an RFC 3659 `time-val`, with a fractional part only when it has sub-seconds.
fn format_time(modified: SystemTime) -> Option<String> {
    let modified = super::utc_from_system_time(modified)?;
    let mut formatted = modified.format(RFC3659_TIME).ok()?;
    if modified.nanosecond() > 0 {
        formatted.push('.');
        formatted.push_str(format!("{:09}", modified.nanosecond()).trim_end_matches('0'));
    }
    Some(formatted)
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

        let session = args.session.lock().await;
        let user = session.user.clone();
        let storage = Arc::clone(&session.storage);
        let path = session.cwd.join(&self.path);
        let file = self.path.clone();
        let tx = args.tx_control_chan.clone();
        let logger = args.logger;

        tokio::spawn(async move {
            let message = match storage.set_modified((*user).as_ref().unwrap(), &path, modified).await {
                // draft-somers-ftp-mfxx-04 section 3.1: the reply carries the time actually stored,
                // which can differ from the requested one.
                Ok(stored) => ControlChanMsg::CommandChannelReply(match format_time(stored) {
                    Some(stored) => Reply::new(ReplyCode::FileStatus, format!("Modify={stored}; {}", file.display())),
                    None => {
                        slog::warn!(logger, "MFMT: The modification time stored for {:?} is out of range", path);
                        Reply::new(ReplyCode::LocalError, "Modification time was set but is out of range")
                    }
                }),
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
