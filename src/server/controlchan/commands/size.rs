//! The [RFC 3659 File Size (`SIZE`) command](https://www.rfc-editor.org/rfc/rfc3659#section-4).
//
// RFC 3659 section 4.2:
// "Where the command is correctly parsed but the size is not available,
// perhaps because the pathname identifies no existing entity or because
// the entity named cannot be transferred in the current MODE and TYPE
// (or at all), then a 550 reply should be sent."

use crate::{
    auth::UserDetail,
    server::{
        chancomms::ControlChanMsg,
        controlchan::{Reply, ReplyCode},
        controlchan::{
            error::ControlChanError,
            handler::{CommandContext, CommandHandler, follow_up},
        },
    },
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::{path::PathBuf, sync::Arc};

#[derive(Debug)]
pub struct Size {
    path: PathBuf,
}

impl Size {
    pub fn new(path: PathBuf) -> Self {
        Size { path }
    }
}

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Size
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
        match storage.metadata((*user).as_ref().unwrap(), &path).await {
            Ok(metadata) if !metadata.is_file() => Ok(Reply::new(ReplyCode::FileError, "Not a plain file")),
            Ok(metadata) => {
                let file_len = metadata.len();
                slog::info!(args.logger, "SIZE: Successful size command for file {:?}: (size: {})", &path, file_len);
                Ok(Reply::new(ReplyCode::FileStatus, file_len.to_string()))
            }
            Err(err) => {
                slog::warn!(args.logger, "SIZE: Command failed for file {:?}: {}", &path, err);
                follow_up(&args.tx_follow_up, ControlChanMsg::StorageError(err))?;
                Ok(Reply::none())
            }
        }
    }
}
