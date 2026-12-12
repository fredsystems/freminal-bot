//! Slash commands.

use std::sync::Arc;

use poise::{
    CreateReply,
    serenity_prelude::{CreateEmbed, CreateEmbedFooter},
};
use tracing::{info, warn};

use super::embeds::whoami_embed;
use crate::{
    app::App,
    github::device::{DeviceCodes, DeviceFlowError},
    jobs::Job,
    worker::error_chain,
};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Context<'a> = poise::Context<'a, Arc<App>, Error>;

const ACCENT: u32 = 0x0058_65F2;

/// Every command, for registration.
#[must_use]
pub fn all() -> Vec<poise::Command<Arc<App>, Error>> {
    vec![link(), unlink(), whoami(), shoutouts(), resync()]
}

fn link_prompt(codes: &DeviceCodes) -> CreateEmbed {
    let minutes = codes.expires_in / 60;
    CreateEmbed::new()
        .title("Link your GitHub account")
        .colour(ACCENT)
        .description(format!(
            "1. Open **{uri}**\n2. Enter the code **`{code}`**\n3. Approve the request\n\n\
             This message updates once you're done. The code expires in {minutes} minutes.",
            uri = codes.verification_uri,
            code = codes.user_code,
        ))
        .footer(CreateEmbedFooter::new(
            "Only your public GitHub identity is read. No access to your repositories is requested.",
        ))
}

fn notice(text: impl Into<String>) -> CreateReply {
    CreateReply::default()
        .ephemeral(true)
        .embed(CreateEmbed::new().colour(ACCENT).description(text))
}

/// Link your GitHub account to earn contributor roles
#[poise::command(slash_command, guild_only, ephemeral)]
pub async fn link(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;
    let app = ctx.data();
    let codes = match app.github.start_device_flow().await {
        Ok(codes) => codes,
        Err(e) => {
            warn!(error = %e, "could not start device flow");
            ctx.send(notice(
                "Linking is unavailable right now. Please try again later.",
            ))
            .await?;
            return Ok(());
        }
    };
    let reply = ctx
        .send(
            CreateReply::default()
                .ephemeral(true)
                .embed(link_prompt(&codes)),
        )
        .await?;

    let user = match app.github.complete_device_flow(&codes).await {
        Ok(user) => user,
        Err(e) => {
            let text = match e {
                DeviceFlowError::Expired => "The code expired. Run `/link` again to get a new one.",
                DeviceFlowError::Denied => "Linking was cancelled on GitHub.",
                DeviceFlowError::Rejected(_) | DeviceFlowError::Transport(_) => {
                    warn!(error = %e, "device flow failed");
                    "Something went wrong talking to GitHub. Please try again."
                }
            };
            reply.edit(ctx, notice(text)).await?;
            return Ok(());
        }
    };

    let discord_id = ctx.author().id.get();
    let previous = app
        .db
        .save_link(discord_id, user.id, user.login.clone())
        .await?;
    if let Some(previous) = previous
        && let Err(e) = app.members.strip(previous).await
    {
        warn!(error = %error_chain(&e), previous, "could not strip roles from previous owner");
    }
    info!(discord = discord_id, github = %user.login, "linked account");
    app.jobs
        .send(Job::Recount {
            github_user_id: user.id,
        })
        .await?;
    reply
        .edit(
            ctx,
            notice(format!(
                "✅ Linked to **[{login}](https://github.com/{login})**. Counting your \
                 contributions now; you'll get a DM if that earns you any roles. \
                 Use `/whoami` to see your progress.",
                login = user.login
            )),
        )
        .await?;
    Ok(())
}

/// Unlink your GitHub account and remove the roles it earned
#[poise::command(slash_command, guild_only, ephemeral)]
pub async fn unlink(ctx: Context<'_>) -> Result<(), Error> {
    let app = ctx.data();
    let discord_id = ctx.author().id.get();
    if app.db.link_for_discord(discord_id).await?.is_none() {
        ctx.send(notice("Your account isn't linked.")).await?;
        return Ok(());
    }
    app.members.strip(discord_id).await?;
    app.db.delete_link(discord_id).await?;
    info!(discord = discord_id, "unlinked account");
    ctx.send(notice("Unlinked. The roles it earned have been removed."))
        .await?;
    Ok(())
}

/// Show your linked GitHub account and progress toward each role
#[poise::command(slash_command, guild_only, ephemeral)]
pub async fn whoami(ctx: Context<'_>) -> Result<(), Error> {
    let app = ctx.data();
    let Some(link) = app.db.link_for_discord(ctx.author().id.get()).await? else {
        ctx.send(notice("Your account isn't linked. Use `/link` to link it."))
            .await?;
        return Ok(());
    };
    let stats = app.db.stats(link.github_user_id).await?;
    let embed = whoami_embed(
        &link.github_login,
        stats,
        app.members.thresholds(),
        &app.members.enabled_roles(),
        link.shoutouts,
    );
    ctx.send(CreateReply::default().ephemeral(true).embed(embed))
        .await?;
    Ok(())
}

/// Choose whether new roles are announced publicly
#[poise::command(slash_command, guild_only, ephemeral)]
pub async fn shoutouts(
    ctx: Context<'_>,
    #[description = "Announce your new roles in the shoutouts channel"] enabled: bool,
) -> Result<(), Error> {
    let app = ctx.data();
    if !app.db.set_shoutouts(ctx.author().id.get(), enabled).await? {
        ctx.send(notice("Link your account with `/link` first."))
            .await?;
        return Ok(());
    }
    let text = if enabled {
        "Public shoutouts are on. New roles will be announced."
    } else {
        "Public shoutouts are off. You'll still get a DM."
    };
    ctx.send(notice(text)).await?;
    Ok(())
}

/// Re-sync forum posts and releases with GitHub and recount every linked user
#[poise::command(
    slash_command,
    guild_only,
    ephemeral,
    default_member_permissions = "MANAGE_GUILD"
)]
pub async fn resync(ctx: Context<'_>) -> Result<(), Error> {
    let app = ctx.data();
    app.jobs.send(Job::Reconcile).await?;
    app.jobs.send(Job::RecountAll).await?;
    ctx.send(notice("Queued a full re-sync and recount."))
        .await?;
    Ok(())
}
