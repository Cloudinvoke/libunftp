//! The RFC 959 Make Directory (`MKD`) command
//
// This command causes the directory specified in the pathname
// to be created as a directory (if the pathname is absolute)
// or as a subdirectory of the current working directory (if
// the pathname is relative).

use crate::{
    auth::UserDetail,
    server::{
        chancomms::ControlChanMsg,
        controlchan::{
            Reply,
            error::ControlChanError,
            handler::{CommandContext, CommandHandler, follow_up},
        },
    },
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::{path::PathBuf, sync::Arc};

#[derive(Debug)]
pub struct Mkd {
    path: PathBuf,
}

impl Mkd {
    pub fn new(path: PathBuf) -> Self {
        Mkd { path }
    }
}

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Mkd
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError> {
        let (user, storage, path) = {
            let session = args.session.lock().await;
            (session.user.clone(), Arc::clone(&session.storage), session.cwd.join(&self.path))
        };
        let path_str = path.to_string_lossy().to_string();
        match storage.mkd((*user).as_ref().unwrap(), &path).await {
            Ok(_) => {
                slog::info!(args.logger, "MKD: Successfully created directory {:?}", path_str);
                follow_up(&args.tx_follow_up, ControlChanMsg::MkDirSuccess { path: path_str })?;
            }
            Err(err) => {
                slog::warn!(args.logger, "MKD: Failure creating directory {:?} {}", path_str, err);
                follow_up(&args.tx_follow_up, ControlChanMsg::StorageError(err))?;
            }
        }
        Ok(Reply::none())
    }
}
