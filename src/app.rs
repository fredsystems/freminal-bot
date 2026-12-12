//! State shared by the webhook endpoint, the worker and the slash commands.

use std::sync::Arc;

use poise::serenity_prelude::Http;
use tokio::sync::RwLock;

use crate::{
    config::Settings,
    db::Db,
    discord::{
        members::Members,
        server_layout::{ServerLayout, SpecialChannels},
    },
    github::GitHub,
    health::Health,
    jobs::Jobs,
};

#[derive(Debug)]
pub struct App {
    pub settings: Settings,
    pub db: Db,
    pub github: GitHub,
    pub http: Arc<Http>,
    pub members: Members,
    pub jobs: Jobs,
    pub health: Arc<Health>,
    pub layout: ServerLayout,
    /// Welcome, commands and status channels, as found or created by the
    /// last layout run.
    pub channels: RwLock<SpecialChannels>,
}
