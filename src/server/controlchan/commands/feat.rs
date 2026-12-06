//! The [RFC 2389](https://www.rfc-editor.org/rfc/rfc2389#section-3) Feature (`FEAT`) command

use crate::{
    auth::UserDetail,
    options::ActivePassiveMode,
    server::{
        controlchan::{
            Reply, ReplyCode,
            error::ControlChanError,
            handler::{CommandContext, CommandHandler},
        },
        ftpserver::options::SiteMd5,
    },
    storage::{FEATURE_RESTART, FEATURE_SITEMD5, Metadata, StorageBackend},
};
use async_trait::async_trait;

#[derive(Debug)]
pub struct Feat {
    active_passive_mode: ActivePassiveMode,
}

impl Feat {
    pub fn new(active_passive_mode: ActivePassiveMode) -> Self {
        Self { active_passive_mode }
    }
}

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Feat
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError> {
        // RFC 2389 section 3.2:
        //   feature-listing = "211-" *TCHAR CRLF
        //                     1*( SP feature CRLF )
        //                     "211 End" CRLF
        // Each feature line must be indented by a single space.
        let mut feat_text: Vec<String> = vec![
            " SIZE".to_string(),
            " MDTM".to_string(),
            " UTF8".to_string(),
            " EPSV".to_string(),
            " MLST".to_string(),
            " MLSD".to_string(),
        ];
        if self.active_passive_mode != ActivePassiveMode::PassiveOnly {
            feat_text.push(" EPRT".to_string());
        }

        if args.tls_configured {
            feat_text.push(" AUTH TLS".to_string());
            feat_text.push(" PBSZ".to_string());
            feat_text.push(" PROT".to_string());
        }
        if args.storage_features & FEATURE_RESTART > 0 {
            feat_text.push(" REST STREAM".to_string());
        }
        if args.sitemd5 != SiteMd5::None && args.storage_features & FEATURE_SITEMD5 > 0 {
            feat_text.push(" SITE MD5".to_string());
        }
        for site_command in args.site_handlers.values() {
            for entry in &site_command.feat_entries {
                feat_text.push(format!(" {entry}"));
            }
        }

        // Show them in alphabetical order without duplicate feature lines.
        feat_text.sort_unstable();
        feat_text.dedup();
        feat_text.insert(0, "Extensions supported:".to_string());
        feat_text.push("END".to_string());

        let reply = Reply::new_multiline(ReplyCode::SystemStatus, feat_text);
        Ok(reply)
    }
}
