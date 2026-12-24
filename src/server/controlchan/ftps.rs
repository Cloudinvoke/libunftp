use async_trait::async_trait;

use crate::{
    auth::UserDetail,
    server::{
        Command, Event, Reply, ReplyCode, controlchan::error::ControlChanError, controlchan::middleware::ControlChanMiddleware,
        ftpserver::options::FtpsRequired, session::SharedSession,
    },
    storage::{Metadata, StorageBackend},
};

// Middleware that enforces FTPS on the control channel according to the specified setting/requirement.
pub struct FtpsControlChanEnforcerMiddleware<Storage, User, Next>
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    Next: ControlChanMiddleware,
{
    pub session: SharedSession<Storage, User>,
    pub ftps_requirement: FtpsRequired,
    pub next: Next,
}

#[async_trait]
impl<Storage, User, Next> ControlChanMiddleware for FtpsControlChanEnforcerMiddleware<Storage, User, Next>
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    Next: ControlChanMiddleware,
{
    async fn handle(&mut self, event: Event) -> Result<Reply, ControlChanError> {
        match (self.ftps_requirement, event) {
            (FtpsRequired::None, event) => self.next.handle(event).await,
            (FtpsRequired::All, event) => match event {
                Event::Command(Command::Ccc) => Ok(Reply::new(ReplyCode::FtpsRequired, "Cannot downgrade connection, TLS enforced.")),
                Event::Command(Command::User { .. }) | Event::Command(Command::Pass { .. }) => {
                    let is_tls = async {
                        let session = self.session.lock().await;
                        session.cmd_tls.is_active()
                    }
                    .await;
                    match is_tls {
                        true => self.next.handle(event).await,
                        false => Ok(Reply::new(ReplyCode::FtpsRequired, "A TLS connection is required on the control channel")),
                    }
                }
                _ => self.next.handle(event).await,
            },
            (FtpsRequired::Accounts, event) => {
                let (is_tls, username) = async {
                    let session = self.session.lock().await;
                    (session.cmd_tls.is_active(), session.username.clone())
                }
                .await;
                match (is_tls, event) {
                    (true, Event::Command(Command::Ccc)) if username.as_deref().is_some_and(|u| u != "anonymous") => {
                        Ok(Reply::new(ReplyCode::FtpsRequired, "Cannot downgrade connection, TLS enforced."))
                    }
                    (true, event) => self.next.handle(event).await,
                    (false, Event::Command(Command::User { username })) => {
                        if is_anonymous_user(&username[..])? {
                            self.next.handle(Event::Command(Command::User { username })).await
                        } else {
                            Ok(Reply::new(ReplyCode::FtpsRequired, "A TLS connection is required on the control channel"))
                        }
                    }
                    (false, Event::Command(Command::Pass { password })) => {
                        match username {
                            // Clients that do not wait for replies send PASS after a refused USER. The
                            // password may belong to an account, so refuse it as FtpsRequired::All does.
                            None => Ok(Reply::new(ReplyCode::FtpsRequired, "A TLS connection is required on the control channel")),
                            Some(username) => {
                                if is_anonymous_user(username)? {
                                    self.next.handle(Event::Command(Command::Pass { password })).await
                                } else {
                                    Ok(Reply::new(ReplyCode::FtpsRequired, "A TLS connection is required on the control channel"))
                                }
                            }
                        }
                    }
                    (false, event) => self.next.handle(event).await,
                }
            }
        }
    }
}

// Middleware that enforces FTPS on the data channel according to the specified setting/requirement.
pub struct FtpsDataChanEnforcerMiddleware<Storage, User, Next>
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    Next: ControlChanMiddleware,
{
    pub session: SharedSession<Storage, User>,
    pub ftps_requirement: FtpsRequired,
    pub next: Next,
}

#[async_trait]
impl<Storage, User, Next> ControlChanMiddleware for FtpsDataChanEnforcerMiddleware<Storage, User, Next>
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    Next: ControlChanMiddleware,
{
    async fn handle(&mut self, event: Event) -> Result<Reply, ControlChanError> {
        // RFC 4217 section 9: protection policy must also be checked for each transfer,
        // since PROT can change after data-channel setup.
        // https://www.rfc-editor.org/rfc/rfc4217#section-9
        let uses_data_channel = matches!(
            &event,
            Event::Command(
                Command::Pasv
                    | Command::Epsv
                    | Command::Port { .. }
                    | Command::Eprt { .. }
                    | Command::Retr { .. }
                    | Command::Stor { .. }
                    | Command::Appe { .. }
                    | Command::Stou
                    | Command::List { .. }
                    | Command::Nlst { .. }
                    | Command::Mlsd { .. }
            )
        );
        if uses_data_channel && self.ftps_requirement != FtpsRequired::None {
            let mut session = self.session.lock().await;
            let required = match self.ftps_requirement {
                FtpsRequired::All => true,
                FtpsRequired::Accounts => session.username.as_deref() != Some("anonymous"),
                FtpsRequired::None => false,
            };
            if required && !session.data_tls {
                // The handlers of these commands use up the `REST` offset, but they don't get to run.
                if matches!(
                    &event,
                    Event::Command(Command::Retr { .. } | Command::Stor { .. } | Command::Appe { .. } | Command::Stou)
                ) {
                    session.start_pos = 0;
                }
                return Ok(Reply::new(ReplyCode::FtpsRequired, "A TLS connection is required on the data channel"));
            }
        }
        self.next.handle(event).await
    }
}

fn is_anonymous_user(username: impl AsRef<[u8]>) -> Result<bool, std::str::Utf8Error> {
    let username_str = std::str::from_utf8(username.as_ref())?;
    Ok(username_str == "anonymous")
}
