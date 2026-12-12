//! Discord bot for the Freminal project.

mod app;
mod config;
mod db;
mod discord;
mod github;
mod jobs;
mod roles;
mod status;
mod text;
mod webhook;
mod worker;

use std::{sync::Arc, time::Duration};

use anyhow::Context as _;
use clap::Parser;
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId, Http};
use secrecy::ExposeSecret;
use tokio::sync::watch;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::{
    app::App,
    config::{Secrets, Settings},
    db::Db,
    discord::{
        commands::{self, Error},
        forum::Forums,
        members::Members,
        releases::Releases,
    },
    github::GitHub,
    jobs::{Job, Jobs},
    webhook::WebhookState,
    worker::{Worker, error_chain},
};

const RECONCILE_EVERY: Duration = Duration::from_secs(6 * 3600);
const RECOUNT_EVERY: Duration = Duration::from_secs(24 * 3600);
/// Let startup reconciliation finish before the first full recount.
const FIRST_RECOUNT_AFTER: Duration = Duration::from_secs(10 * 60);
const QUEUE_CAPACITY: usize = 1024;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        // Colour only on a terminal; under systemd the escapes end up as
        // literal noise in the journal.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let settings = Settings::parse();
    let secrets = Secrets::from_env()?;
    run(settings, secrets).await
}

async fn run(settings: Settings, secrets: Secrets) -> anyhow::Result<()> {
    let db = Db::open(&settings.database_path)
        .with_context(|| format!("opening {}", settings.database_path.display()))?;
    let github = GitHub::connect(
        settings.github_app_id,
        &secrets.github_app_private_key,
        settings.github_repo.clone(),
        settings.github_client_id.clone(),
    )
    .await
    .with_context(|| {
        format!(
            "authenticating as the GitHub App on {}",
            settings.github_repo
        )
    })?;
    info!(repo = %settings.github_repo, "authenticated with GitHub");

    let token = secrets.discord_token.expose_secret().to_owned();
    let http = Arc::new(Http::new(&token));
    let forums = Forums::resolve(
        Arc::clone(&http),
        db.clone(),
        ChannelId::from(settings.discord_issues_forum_id),
        ChannelId::from(settings.discord_pulls_forum_id),
    )
    .await
    .context("resolving the issue and pull request forums")?;
    let releases = Releases::new(
        Arc::clone(&http),
        db.clone(),
        ChannelId::from(settings.discord_releases_channel_id),
        ChannelId::from(settings.discord_nightly_channel_id),
        settings.nightly_tag_prefix.clone(),
    );
    let (jobs, queue) = Jobs::channel(QUEUE_CAPACITY);
    let members = Members::new(Arc::clone(&http), db.clone(), &settings);
    let app = Arc::new(App {
        settings,
        db,
        github,
        members,
        jobs: jobs.clone(),
    });

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_signal().await;
        info!("shutting down");
        let _ = shutdown_tx.send(true);
    });

    tokio::spawn(Worker::new(Arc::clone(&app), forums, releases).run(queue));
    tokio::spawn(periodic(
        jobs.clone(),
        || Job::Reconcile,
        Duration::ZERO,
        RECONCILE_EVERY,
    ));
    tokio::spawn(periodic(
        jobs.clone(),
        || Job::RecountAll,
        FIRST_RECOUNT_AFTER,
        RECOUNT_EVERY,
    ));

    let listener = tokio::net::TcpListener::bind(app.settings.listen_addr)
        .await
        .with_context(|| format!("binding {}", app.settings.listen_addr))?;
    info!(addr = %app.settings.listen_addr, path = webhook::WEBHOOK_PATH, "webhook endpoint listening");
    let router = webhook::router(WebhookState {
        secret: Arc::new(secrets.github_webhook_secret),
        jobs,
        db: app.db.clone(),
    });
    let server = tokio::spawn(
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signalled(shutdown_rx.clone()))
            .into_future(),
    );

    let mut client = discord_client(&token, Arc::clone(&app)).await?;
    let shards = Arc::clone(&client.shard_manager);
    tokio::select! {
        result = client.start() => result.context("Discord gateway connection failed")?,
        () = shutdown_signalled(shutdown_rx) => shards.shutdown_all().await,
    }
    server.await?.context("webhook server failed")?;
    Ok(())
}

async fn discord_client(token: &str, app: Arc<App>) -> anyhow::Result<serenity::Client> {
    let guild = GuildId::from(app.settings.discord_guild_id);
    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: commands::all(),
            on_error: |error| Box::pin(on_error(error)),
            event_handler: |framework, event| Box::pin(on_event(framework, event)),
            ..Default::default()
        })
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                poise::builtins::register_in_guild(ctx, &framework.options().commands, guild)
                    .await?;
                info!(user = %ready.user.name, "connected to Discord");
                Ok(app)
            })
        })
        .build();
    // GUILD_MEMBERS is privileged: enable "Server Members Intent" for the
    // application in the Discord developer portal.
    let intents = serenity::GatewayIntents::GUILDS | serenity::GatewayIntents::GUILD_MEMBERS;
    serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .await
        .context("building the Discord client")
}

async fn on_event(
    framework: poise::FrameworkContext<'_, Arc<App>, Error>,
    event: &serenity::FullEvent,
) -> Result<(), Error> {
    let app = framework.user_data;
    if let serenity::FullEvent::GuildMemberRemoval { guild_id, user, .. } = event
        && *guild_id == GuildId::from(app.settings.discord_guild_id)
        && app.db.delete_link(user.id.get()).await?.is_some()
    {
        info!(user = %user.id, "linked user left the server; link removed");
    }
    Ok(())
}

async fn on_error(error: poise::FrameworkError<'_, Arc<App>, Error>) {
    match error {
        poise::FrameworkError::Command { error, ctx, .. } => {
            error!(command = %ctx.command().name, error = %error_chain(error.as_ref()), "command failed");
            let reply = poise::CreateReply::default()
                .ephemeral(true)
                .content("Something went wrong. Please try again later.");
            if let Err(e) = ctx.send(reply).await {
                warn!(error = %e, "could not report command failure");
            }
        }
        other => {
            if let Err(e) = poise::builtins::on_error(other).await {
                warn!(error = %e, "error while handling a framework error");
            }
        }
    }
}

async fn periodic(jobs: Jobs, job: fn() -> Job, first: Duration, every: Duration) {
    tokio::time::sleep(first).await;
    let mut ticker = tokio::time::interval(every);
    loop {
        ticker.tick().await;
        if jobs.send(job()).await.is_err() {
            return;
        }
    }
}

async fn shutdown_signalled(mut rx: watch::Receiver<bool>) {
    // An error means the sender is gone, which also means shut down.
    let _ = rx.wait_for(|stop| *stop).await;
}

async fn wait_for_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            warn!(error = %e, "could not listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(e) => {
                warn!(error = %e, "could not listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
