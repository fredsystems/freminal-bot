//! Everything that talks to Discord.

pub mod commands;
pub mod embeds;
pub mod forum;
pub mod managed;
pub mod members;
pub mod releases;
pub mod server_layout;
pub mod status_board;

use poise::serenity_prelude::{self as serenity, ChannelId};

use crate::db::DbError;

#[derive(Debug, thiserror::Error)]
pub enum DiscordError {
    #[error("Discord request failed")]
    Serenity(#[source] Box<serenity::Error>),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("channel {0} is not a forum channel")]
    NotAForum(ChannelId),
}

impl From<serenity::Error> for DiscordError {
    fn from(error: serenity::Error) -> Self {
        Self::Serenity(Box::new(error))
    }
}

/// Discord's JSON error code, when the error is an API rejection.
#[must_use]
pub const fn error_code(error: &serenity::Error) -> Option<isize> {
    match error {
        serenity::Error::Http(serenity::HttpError::UnsuccessfulRequest(response)) => {
            Some(response.error.code)
        }
        _ => None,
    }
}

/// Discord's "Unknown Channel": a thread or channel was deleted by hand.
pub const UNKNOWN_CHANNEL: isize = 10003;
/// Discord's "Unknown Member": the user is no longer in the server.
pub const UNKNOWN_MEMBER: isize = 10007;
