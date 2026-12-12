//! Messages the bot keeps up to date in place and pinned: the help message
//! and the status board.

use poise::serenity_prelude::{
    ChannelId, CreateAllowedMentions, CreateEmbed, CreateMessage, EditMessage, Http, MessageId,
};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use super::{DiscordError, error_code};
use crate::db::{BotMessage, Db};

/// Discord's "Unknown Message": deleted by hand.
const UNKNOWN_MESSAGE: isize = 10008;

pub const HELP_KEY: &str = "help";
pub const STATUS_KEY: &str = "status";

fn hash(embed: &CreateEmbed) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(embed).unwrap_or_default(),
    ))
}

/// Makes the message stored under `key` show `embed` in `channel`: edits it
/// if the content changed, and posts (and pins) a new one if it was deleted
/// or the channel changed.
///
/// # Errors
///
/// Fails on Discord or database errors.
pub async fn ensure(
    http: &Http,
    db: &Db,
    key: &'static str,
    channel: ChannelId,
    embed: CreateEmbed,
) -> Result<(), DiscordError> {
    let content_hash = hash(&embed);
    if let Some(existing) = db.bot_message(key).await?
        && existing.channel_id == channel.get()
    {
        if existing.content_hash == content_hash {
            return Ok(());
        }
        let edit = channel
            .edit_message(
                http,
                MessageId::new(existing.message_id),
                EditMessage::new()
                    .embed(embed.clone())
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
            .await;
        match edit {
            Ok(_) => {
                db.save_bot_message(
                    key,
                    BotMessage {
                        content_hash,
                        ..existing
                    },
                )
                .await?;
                return Ok(());
            }
            Err(e) if error_code(&e) == Some(UNKNOWN_MESSAGE) => {
                info!(key, "managed message was deleted; posting a new one");
            }
            Err(e) => return Err(e.into()),
        }
    }
    let message = channel
        .send_message(
            http,
            CreateMessage::new()
                .embed(embed)
                .allowed_mentions(CreateAllowedMentions::new()),
        )
        .await?;
    if let Err(e) = channel.pin(http, message.id).await {
        warn!(key, error = %e, "could not pin managed message");
    }
    db.save_bot_message(
        key,
        BotMessage {
            channel_id: channel.get(),
            message_id: message.id.get(),
            content_hash,
        },
    )
    .await?;
    Ok(())
}
