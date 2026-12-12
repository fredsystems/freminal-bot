//! State shared by the webhook endpoint, the worker and the slash commands.

use crate::{config::Settings, db::Db, discord::members::Members, github::GitHub, jobs::Jobs};

#[derive(Debug)]
pub struct App {
    pub settings: Settings,
    pub db: Db,
    pub github: GitHub,
    pub members: Members,
    pub jobs: Jobs,
}
