//! The RFC 959 Rename From (`RNFR`) command

use crate::{
    auth::UserDetail,
    server::{
        ControlChanMsg,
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

#[derive(Debug)]
pub struct Rnfr {
    path: PathBuf,
}

impl Rnfr {
    pub fn new(path: PathBuf) -> Self {
        Rnfr { path }
    }
}

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Rnfr
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError> {
        // The session stays locked, and this command ends before the next one starts. RNTO may have been
        // sent along with it, and needs the path that is stored here.
        let mut session = args.session.lock().await;
        let storage = Arc::clone(&session.storage);
        let path = session.cwd.join(self.path.clone());

        match storage.symlink_metadata((*session.user).as_ref().unwrap(), &path).await {
            Ok(_) => {
                session.rename_from = Some(path);
                Ok(Reply::new(ReplyCode::FileActionPending, "Tell me, what would you like the new name to be?"))
            }
            Err(err) => {
                follow_up(&args.tx_follow_up, ControlChanMsg::StorageError(err))?;
                Ok(Reply::none())
            }
        }
    }
}
