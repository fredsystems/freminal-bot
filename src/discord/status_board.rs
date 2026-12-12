//! The status board: a live status message in the status channel, and a line
//! per notable event in the log channel (or the status channel without one).

use std::{sync::Arc, time::Duration};

use jiff::Timestamp;
use poise::serenity_prelude::{
    ConnectionStage, CreateAllowedMentions, CreateMessage, ShardManager,
};
use tokio::sync::mpsc;
use tracing::warn;

use super::{
    embeds::status_embed,
    managed::{self, STATUS_KEY},
};
use crate::{app::App, worker::error_chain};

const SAMPLE_EVERY: Duration = Duration::from_secs(30);
const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);

/// Runs until the note queue closes (shutdown).
pub async fn run(app: Arc<App>, shards: Arc<ShardManager>, mut notes: mpsc::Receiver<String>) {
    let mut sample = tokio::time::interval(SAMPLE_EVERY);
    let mut refresh = tokio::time::interval(REFRESH_EVERY);
    loop {
        tokio::select! {
            _ = sample.tick() => sample_connection(&app, &shards).await,
            _ = refresh.tick() => refresh_status(&app).await,
            note = notes.recv() => match note {
                Some(note) => post_note(&app, &note).await,
                None => return,
            },
        }
    }
}

async fn sample_connection(app: &App, shards: &ShardManager) {
    let (connected, latency) = {
        let runners = shards.runners.lock().await;
        runners.values().next().map_or((false, None), |runner| {
            (runner.stage == ConnectionStage::Connected, runner.latency)
        })
    };
    // The first connection after startup is not a reconnect; startup posts
    // its own note.
    let before = app.health.snapshot();
    let first_connection = before.connection_since == before.started;
    if app
        .health
        .set_connection(connected, latency, Timestamp::now())
    {
        if !first_connection {
            app.health.note(if connected {
                "🟢 Reconnected to Discord"
            } else {
                "🔴 Lost the Discord connection"
            });
        }
        // Includes the first connection: the board drawn at startup still
        // says disconnected until it is redrawn.
        refresh_status(app).await;
    }
}

/// Re-renders the status message. Best effort: failures are logged only.
pub async fn refresh_status(app: &App) {
    let Some(channel) = app.channels.read().await.status else {
        return;
    };
    let (posts, links) = match app.db.counts().await {
        Ok(counts) => counts,
        Err(e) => {
            warn!(error = %error_chain(&e), "could not read counts for the status board");
            (0, 0)
        }
    };
    let embed = status_embed(&app.health.snapshot(), posts, links, Timestamp::now());
    if let Err(e) = managed::ensure(&app.http, &app.db, STATUS_KEY, channel, embed).await {
        warn!(error = %error_chain(&e), "could not update the status board");
    }
}

/// Posts a note immediately, bypassing the queue. For shutdown, when the
/// board task may not get another turn.
pub async fn post_now(app: &App, note: &str) {
    let post = post_note(app, note);
    if tokio::time::timeout(Duration::from_secs(5), post)
        .await
        .is_err()
    {
        warn!("timed out posting a status note");
    }
}

async fn post_note(app: &App, note: &str) {
    let channels = *app.channels.read().await;
    let Some(channel) = channels.log.or(channels.status) else {
        return;
    };
    let text = format!("<t:{}:T> {note}", Timestamp::now().as_second());
    let message = CreateMessage::new()
        .content(crate::text::truncate(&text, 2000))
        .allowed_mentions(CreateAllowedMentions::new());
    if let Err(e) = channel.send_message(&app.http, message).await {
        warn!(error = %e, "could not post a status note");
    }
}
