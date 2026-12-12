//! Discord bot for the Freminal project.

mod app;
mod config;
mod db;
mod discord;
mod github;
mod health;
mod jobs;
mod layout;
mod roles;
mod status;
mod text;
mod webhook;
mod worker;

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::Context as _;
use clap::Parser;
use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateAllowedMentions, CreateMessage, GuildId, Http,
};
use secrecy::ExposeSecret;
use tokio::sync::{RwLock, watch};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::{
    app::App,
    config::{Secrets, Settings},
    db::Db,
    discord::{
        commands::{self, Error},
        embeds::help_embed,
        forum::Forums,
        managed::{self, HELP_KEY},
        members::Members,
        releases::Releases,
        server_layout::{Mode, ServerLayout, SpecialChannels},
        status_board,
    },
    github::GitHub,
    health::Health,
    jobs::{Job, Jobs},
    layout::{DEFAULT_LAYOUT, Layout, render_welcome},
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

/// The configured role IDs the layout can refer to by key.
fn role_keys(settings: &Settings) -> BTreeMap<&'static str, u64> {
    [
        ("bug_reporter", settings.role_bug_reporter_id),
        ("bug_hunter", settings.role_bug_hunter_id),
        ("contributor", settings.role_contributor_id),
        ("core", settings.role_core_id),
        ("admin", settings.role_admin_id),
    ]
    .into_iter()
    .filter_map(|(key, id)| id.map(|id| (key, id.get())))
    .collect()
}

fn load_layout(settings: &Settings) -> anyhow::Result<Layout> {
    let text = match &settings.layout_file {
        Some(path) => std::fs::read_to_string(path)
            .with_context(|| format!("reading layout file {}", path.display()))?,
        None => DEFAULT_LAYOUT.to_owned(),
    };
    Layout::parse(&text).context("invalid layout")
}

/// `--check-layout` / `--apply-layout`: run the layout once against the live
/// server and exit. Uses only the REST API, so it is safe next to a running
/// bot.
async fn layout_only(settings: &Settings, secrets: &Secrets, layout: Layout) -> anyhow::Result<()> {
    let mode = if settings.apply_layout {
        Mode::Apply
    } else {
        Mode::Check
    };
    let http = Arc::new(Http::new(secrets.discord_token.expose_secret()));
    let server_layout = ServerLayout::new(
        http,
        GuildId::from(settings.discord_guild_id),
        layout,
        role_keys(settings),
    );
    let report = server_layout.run(mode).await?;
    println!("{}", report.summary());
    Ok(())
}

async fn run(settings: Settings, secrets: Secrets) -> anyhow::Result<()> {
    let layout = load_layout(&settings)?;
    if settings.check_layout || settings.apply_layout {
        return layout_only(&settings, &secrets, layout).await;
    }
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
    let (health, notes) = Health::new(jiff::Timestamp::now());
    let server_layout = ServerLayout::new(
        Arc::clone(&http),
        GuildId::from(settings.discord_guild_id),
        layout,
        role_keys(&settings),
    );
    let app = Arc::new(App {
        settings,
        db,
        github,
        http,
        members,
        jobs: jobs.clone(),
        health: Arc::new(health),
        layout: server_layout,
        channels: RwLock::new(SpecialChannels::default()),
    });
    startup_layout(&app).await;
    app.health.note(format!(
        "🚀 Started freminal-bot {}",
        env!("CARGO_PKG_VERSION")
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_signal().await;
        info!("shutting down");
        let _ = shutdown_tx.send(true);
    });

    tokio::spawn(Worker::new(Arc::clone(&app), forums, releases).run(queue));
    spawn_schedules(&jobs);

    let server = start_webhook_server(
        &app,
        WebhookState {
            secret: Arc::new(secrets.github_webhook_secret),
            jobs,
            db: app.db.clone(),
            health: Arc::clone(&app.health),
        },
        shutdown_rx.clone(),
    )
    .await?;

    let mut client = discord_client(&token, Arc::clone(&app)).await?;
    let shards = Arc::clone(&client.shard_manager);
    tokio::spawn(status_board::run(
        Arc::clone(&app),
        Arc::clone(&shards),
        notes,
    ));
    tokio::select! {
        result = client.start() => result.context("Discord gateway connection failed")?,
        () = shutdown_signalled(shutdown_rx) => {
            status_board::post_now(&app, "👋 Shutting down").await;
            shards.shutdown_all().await;
        }
    }
    server.await?.context("webhook server failed")?;
    Ok(())
}

async fn start_webhook_server(
    app: &App,
    state: WebhookState,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<tokio::task::JoinHandle<std::io::Result<()>>> {
    let addr = app.settings.listen_addr;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    info!(addr = %addr, path = webhook::WEBHOOK_PATH, "webhook endpoint listening");
    Ok(tokio::spawn(
        axum::serve(listener, webhook::router(state))
            .with_graceful_shutdown(shutdown_signalled(shutdown))
            .into_future(),
    ))
}

/// Creates missing channels, reports drift, and refreshes the pinned help.
/// Layout problems are reported, never fatal: the feeds still work.
async fn startup_layout(app: &App) {
    match app.layout.run(Mode::Ensure).await {
        Ok(report) => {
            *app.channels.write().await = report.channels;
            if report.is_clean() && report.created.is_empty() {
                info!("server matches the layout");
            } else {
                warn!(summary = %report.summary(), "layout report");
                app.health
                    .note(format!("🗂️ Layout at startup:\n{}", report.summary()));
            }
        }
        Err(e) => {
            error!(error = %error_chain(&e), "could not read the server for the layout");
            app.health
                .note(format!("❌ Layout check failed: {}", error_chain(&e)));
        }
    }
    let bot_commands = app.channels.read().await.bot_commands;
    if let Some(channel) = bot_commands {
        let embed = help_embed(&commands::help_entries(), false);
        if let Err(e) = managed::ensure(&app.http, &app.db, HELP_KEY, channel, embed).await {
            warn!(error = %error_chain(&e), "could not update the pinned help message");
        }
    }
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
    let guild = GuildId::from(app.settings.discord_guild_id);
    match event {
        serenity::FullEvent::GuildMemberRemoval { guild_id, user, .. } if *guild_id == guild => {
            if app.db.delete_link(user.id.get()).await?.is_some() {
                info!(user = %user.id, "linked user left the server; link removed");
            }
        }
        serenity::FullEvent::GuildMemberAddition { new_member }
            if new_member.guild_id == guild && !new_member.user.bot =>
        {
            welcome(app, new_member.user.id).await;
        }
        _ => {}
    }
    Ok(())
}

/// Posts the layout's welcome message. Best effort.
async fn welcome(app: &App, user: serenity::UserId) {
    let channels = *app.channels.read().await;
    let (Some(channel), Some(template)) = (
        channels.welcome,
        app.layout.layout().welcome_message.as_deref(),
    ) else {
        return;
    };
    let text = render_welcome(
        template.trim(),
        user.get(),
        channels.bot_commands.map(ChannelId::get),
    );
    let message = CreateMessage::new()
        .content(text)
        .allowed_mentions(CreateAllowedMentions::new().users([user]));
    if let Err(e) = channel.send_message(&app.http, message).await {
        warn!(error = %e, "could not post the welcome message");
    }
}

async fn on_error(error: poise::FrameworkError<'_, Arc<App>, Error>) {
    match error {
        poise::FrameworkError::CommandCheckFailed { ctx, .. } => {
            let reply = poise::CreateReply::default()
                .ephemeral(true)
                .content("That command is for admins only.");
            if let Err(e) = ctx.send(reply).await {
                warn!(error = %e, "could not report a failed check");
            }
        }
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

/// Reconcile now and every few hours; recount everyone daily.
fn spawn_schedules(jobs: &Jobs) {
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
