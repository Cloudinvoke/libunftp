//! The RFC 959 Delete (`DELE`) command
//
// This command causes the file specified in the pathname to be
// deleted at the server site.  If an extra level of protection
// is desired (such as the query, "Do you really wish to delete?"),
// it should be provided by the user-FTP process.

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
use std::sync::Arc;

#[derive(Debug)]
pub struct Dele {
    path: String,
}

impl Dele {
    pub fn new(path: String) -> Self {
        Dele { path }
    }
}

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Dele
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
        match storage.del((*user).as_ref().unwrap(), path).await {
            Ok(_) => {
                slog::info!(args.logger, "DELE: Successfully removed file {:?}", path_str);
                follow_up(&args.tx_follow_up, ControlChanMsg::DelFileSuccess { path: path_str })?;
            }
            Err(err) => follow_up(&args.tx_follow_up, ControlChanMsg::StorageError(err))?,
        }
        Ok(Reply::none())
    }
}
