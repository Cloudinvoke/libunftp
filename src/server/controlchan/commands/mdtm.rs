//! The RFC 3659 Modification Time (`MDTM`) command.
//!
//! See [RFC 3659 section 3](https://www.rfc-editor.org/rfc/rfc3659.html#section-3).

use crate::{
    auth::UserDetail,
    server::{
        chancomms::ControlChanMsg,
        controlchan::{
            Reply, ReplyCode,
            error::ControlChanError,
            handler::{CommandContext, CommandHandler, follow_up},
        },
    },
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::{path::PathBuf, sync::Arc};
use time::{format_description::FormatItem, macros::format_description};

const RFC3659_TIME: &[FormatItem<'_>] = format_description!("[year][month][day][hour][minute][second]");

#[derive(Debug)]
pub struct Mdtm {
    path: PathBuf,
}

impl Mdtm {
    pub fn new(path: PathBuf) -> Self {
        Mdtm { path }
    }
}

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Mdtm
where
    User: UserDetail,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: 'static + Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError> {
        let (user, storage, path) = {
            let session = args.session.lock().await;
            (session.user.clone(), Arc::clone(&session.storage), session.cwd.join(&self.path))
        };
        let mtime = match storage
            .metadata((*user).as_ref().unwrap(), &path)
            .await
            .and_then(|metadata| metadata.modified())
        {
            Ok(mtime) => mtime,
            Err(err) => {
                slog::warn!(args.logger, "MDTM: Could not get the modified time of {:?}: {}", path, err);
                follow_up(&args.tx_follow_up, ControlChanMsg::StorageError(err))?;
                return Ok(Reply::none());
            }
        };
        match super::utc_from_system_time(mtime).and_then(|mtime| mtime.format(RFC3659_TIME).ok()) {
            Some(mtime) => {
                slog::info!(args.logger, "MDTM: Successfully fetched modification time for path {:?}", path);
                Ok(Reply::new(ReplyCode::FileStatus, mtime))
            }
            None => {
                slog::warn!(args.logger, "MDTM: could not format modification time for path {:?}", path);
                // RFC 3659 section 3.2: when modification time information is
                // unavailable for the named entity, a 550 reply should be sent.
                Ok(Reply::new(ReplyCode::FileError, "Modification time is out of range"))
            }
        }
    }
}
