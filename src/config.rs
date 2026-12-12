//! Runtime configuration.
//!
//! Everything comes from the environment (or the matching command-line flag).
//! Secrets are read only from the environment, never from flags, so they do not
//! appear in the process list. Each secret `NAME` may instead be given as
//! `NAME_FILE`, a path to a file holding it, which is how systemd credentials
//! and sops-rendered files are passed in.

use std::{fmt, io, net::SocketAddr, num::NonZeroU64, path::PathBuf, str::FromStr};

use clap::Parser;
use secrecy::SecretString;

/// Non-secret settings.
#[derive(Debug, Clone, Parser)]
#[command(version, about)]
pub struct Settings {
    /// Address the GitHub webhook endpoint listens on.
    #[arg(long, env = "LISTEN_ADDR", default_value = "127.0.0.1:8787")]
    pub listen_addr: SocketAddr,

    /// Path of the `SQLite` database file.
    #[arg(long, env = "DATABASE_PATH", default_value = "freminal-bot.sqlite")]
    pub database_path: PathBuf,

    /// The repository to follow, as `owner/name`.
    #[arg(long, env = "GITHUB_REPO", default_value = "fredsystems/freminal")]
    pub github_repo: RepoName,

    /// The GitHub App's numeric ID.
    #[arg(long, env = "GITHUB_APP_ID")]
    pub github_app_id: u64,

    /// The GitHub App's client ID, used for the device flow behind `/link`.
    #[arg(long, env = "GITHUB_CLIENT_ID")]
    pub github_client_id: String,

    /// Releases whose tag starts with this are nightlies, as are prereleases.
    #[arg(long, env = "NIGHTLY_TAG_PREFIX", default_value = "nightly-")]
    pub nightly_tag_prefix: String,

    /// The Discord server the bot manages.
    #[arg(long, env = "DISCORD_GUILD_ID")]
    pub discord_guild_id: NonZeroU64,

    /// Forum channel holding one post per issue.
    #[arg(long, env = "DISCORD_ISSUES_FORUM_ID")]
    pub discord_issues_forum_id: NonZeroU64,

    /// Forum channel holding one post per pull request.
    #[arg(long, env = "DISCORD_PULLS_FORUM_ID")]
    pub discord_pulls_forum_id: NonZeroU64,

    /// Text channel for stable releases.
    #[arg(long, env = "DISCORD_RELEASES_CHANNEL_ID")]
    pub discord_releases_channel_id: NonZeroU64,

    /// Text channel for nightly builds.
    #[arg(long, env = "DISCORD_NIGHTLY_CHANNEL_ID")]
    pub discord_nightly_channel_id: NonZeroU64,

    /// Optional channel for public "you earned a role" posts. Users opt in
    /// with `/shoutouts`.
    #[arg(long, env = "DISCORD_SHOUTOUTS_CHANNEL_ID")]
    pub discord_shoutouts_channel_id: Option<NonZeroU64>,

    /// Role for people who reported an issue. Unset disables the role.
    #[arg(long, env = "DISCORD_ROLE_BUG_REPORTER_ID")]
    pub role_bug_reporter_id: Option<NonZeroU64>,

    /// Role for people whose issues were resolved. Unset disables the role.
    #[arg(long, env = "DISCORD_ROLE_BUG_HUNTER_ID")]
    pub role_bug_hunter_id: Option<NonZeroU64>,

    /// Role for people with a merged pull request. Unset disables the role.
    #[arg(long, env = "DISCORD_ROLE_CONTRIBUTOR_ID")]
    pub role_contributor_id: Option<NonZeroU64>,

    /// Role for regular contributors. Unset disables the role.
    #[arg(long, env = "DISCORD_ROLE_CORE_ID")]
    pub role_core_id: Option<NonZeroU64>,

    /// Role whose members may use admin commands (`/resync`, `/layout`).
    /// Unset leaves it to Discord's command permissions (Manage Server).
    #[arg(long, env = "DISCORD_ROLE_ADMIN_ID")]
    pub role_admin_id: Option<NonZeroU64>,

    /// Print how the server differs from the layout, change nothing, and exit.
    #[arg(long)]
    pub check_layout: bool,

    /// Create missing channels and reset permissions to the layout, then
    /// exit. Uses only the REST API, so it is safe next to a running bot.
    #[arg(long, conflicts_with = "check_layout")]
    pub apply_layout: bool,

    /// Server layout file. Unset uses the layout built into the bot.
    #[arg(long, env = "LAYOUT_FILE")]
    pub layout_file: Option<PathBuf>,

    /// Issues opened (and not closed as "not planned") for Bug Reporter.
    #[arg(long, env = "THRESHOLD_BUG_REPORTER", default_value_t = 1)]
    pub threshold_bug_reporter: u32,

    /// Issues closed as completed for Bug Hunter.
    #[arg(long, env = "THRESHOLD_BUG_HUNTER", default_value_t = 3)]
    pub threshold_bug_hunter: u32,

    /// Merged pull requests for Contributor.
    #[arg(long, env = "THRESHOLD_CONTRIBUTOR", default_value_t = 1)]
    pub threshold_contributor: u32,

    /// Merged pull requests for Core.
    #[arg(long, env = "THRESHOLD_CORE", default_value_t = 10)]
    pub threshold_core: u32,
}

/// An `owner/name` repository reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoName {
    pub owner: String,
    pub name: String,
}

impl RepoName {
    /// Case-insensitive match against a payload's `full_name`.
    #[must_use]
    pub fn matches(&self, full_name: &str) -> bool {
        full_name.eq_ignore_ascii_case(&self.to_string())
    }
}

impl fmt::Display for RepoName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

impl FromStr for RepoName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (owner, name) = s
            .split_once('/')
            .ok_or_else(|| format!("expected owner/name, got {s:?}"))?;
        if owner.is_empty() || name.is_empty() || name.contains('/') {
            return Err(format!("expected owner/name, got {s:?}"));
        }
        Ok(Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }
}

/// Secret settings.
#[derive(Debug)]
pub struct Secrets {
    pub discord_token: SecretString,
    /// PEM-encoded RSA private key of the GitHub App.
    pub github_app_private_key: SecretString,
    pub github_webhook_secret: SecretString,
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("{name} is not set (set {name} or {name}_FILE)")]
    Missing { name: &'static str },
    #[error("both {name} and {name}_FILE are set; use one")]
    Ambiguous { name: &'static str },
    #[error("{name}_FILE points at {path}, which could not be read")]
    Unreadable {
        name: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{name} is empty")]
    Empty { name: &'static str },
}

impl Secrets {
    /// Loads every secret from the process environment.
    ///
    /// # Errors
    ///
    /// Fails when a secret is missing, empty, given twice, or its file cannot
    /// be read.
    pub fn from_env() -> Result<Self, SecretError> {
        let env = |key: &str| std::env::var(key).ok();
        let read = |path: &std::path::Path| std::fs::read_to_string(path);
        Ok(Self {
            discord_token: load_secret("DISCORD_TOKEN", env, read)?,
            github_app_private_key: load_secret("GITHUB_APP_PRIVATE_KEY", env, read)?,
            github_webhook_secret: load_secret("GITHUB_WEBHOOK_SECRET", env, read)?,
        })
    }
}

/// Resolves one secret from `NAME` or `NAME_FILE`, trimming surrounding
/// whitespace (secret files usually end in a newline).
fn load_secret(
    name: &'static str,
    env: impl Fn(&str) -> Option<String>,
    read: impl Fn(&std::path::Path) -> io::Result<String>,
) -> Result<SecretString, SecretError> {
    let direct = env(name);
    let file = env(&format!("{name}_FILE"));
    let raw = match (direct, file) {
        (Some(_), Some(_)) => return Err(SecretError::Ambiguous { name }),
        (Some(value), None) => value,
        (None, Some(path)) => {
            let path = PathBuf::from(path);
            read(&path).map_err(|source| SecretError::Unreadable { name, path, source })?
        }
        (None, None) => return Err(SecretError::Missing { name }),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SecretError::Empty { name });
    }
    Ok(SecretString::from(trimmed.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use secrecy::ExposeSecret;

    use super::*;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| map.get(key).cloned()
    }

    fn no_files(_: &std::path::Path) -> io::Result<String> {
        Err(io::Error::from(io::ErrorKind::NotFound))
    }

    #[test]
    fn repo_name_parses_owner_and_name() {
        let repo: RepoName = "fredsystems/freminal".parse().unwrap();
        assert_eq!(repo.owner, "fredsystems");
        assert_eq!(repo.name, "freminal");
        assert_eq!(repo.to_string(), "fredsystems/freminal");
    }

    #[test]
    fn repo_name_rejects_malformed_input() {
        for bad in ["freminal", "/freminal", "fredsystems/", "a/b/c"] {
            assert!(bad.parse::<RepoName>().is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn repo_name_matches_case_insensitively() {
        let repo: RepoName = "fredsystems/freminal".parse().unwrap();
        assert!(repo.matches("FredSystems/Freminal"));
        assert!(!repo.matches("fredsystems/other"));
    }

    #[test]
    fn secret_from_variable_is_trimmed() {
        let secret = load_secret("TOKEN", env_of(&[("TOKEN", " abc\n")]), no_files).unwrap();
        assert_eq!(secret.expose_secret(), "abc");
    }

    #[test]
    fn secret_from_file() {
        let read = |path: &std::path::Path| {
            assert_eq!(path, std::path::Path::new("/run/creds/token"));
            Ok("from-file\n".to_owned())
        };
        let secret =
            load_secret("TOKEN", env_of(&[("TOKEN_FILE", "/run/creds/token")]), read).unwrap();
        assert_eq!(secret.expose_secret(), "from-file");
    }

    #[test]
    fn secret_errors() {
        assert!(matches!(
            load_secret("TOKEN", env_of(&[]), no_files),
            Err(SecretError::Missing { .. })
        ));
        assert!(matches!(
            load_secret(
                "TOKEN",
                env_of(&[("TOKEN", "a"), ("TOKEN_FILE", "b")]),
                no_files
            ),
            Err(SecretError::Ambiguous { .. })
        ));
        assert!(matches!(
            load_secret("TOKEN", env_of(&[("TOKEN_FILE", "/missing")]), no_files),
            Err(SecretError::Unreadable { .. })
        ));
        assert!(matches!(
            load_secret("TOKEN", env_of(&[("TOKEN", "  \n")]), no_files),
            Err(SecretError::Empty { .. })
        ));
    }

    #[test]
    fn settings_parse_with_defaults() {
        let settings = Settings::try_parse_from([
            "freminal-bot",
            "--github-app-id",
            "1",
            "--github-client-id",
            "Iv1.abc",
            "--discord-guild-id",
            "10",
            "--discord-issues-forum-id",
            "11",
            "--discord-pulls-forum-id",
            "12",
            "--discord-releases-channel-id",
            "13",
            "--discord-nightly-channel-id",
            "14",
        ])
        .unwrap();
        // Only flag-supplied values are asserted: clap also reads the real
        // environment, which a developer shell may have populated.
        assert_eq!(settings.github_app_id, 1);
        assert_eq!(settings.discord_guild_id.get(), 10);
        assert_eq!(settings.discord_nightly_channel_id.get(), 14);
    }

    #[test]
    fn zero_discord_ids_are_rejected() {
        let result = Settings::try_parse_from([
            "freminal-bot",
            "--github-app-id",
            "1",
            "--github-client-id",
            "x",
            "--discord-guild-id",
            "0",
            "--discord-issues-forum-id",
            "11",
            "--discord-pulls-forum-id",
            "12",
            "--discord-releases-channel-id",
            "13",
            "--discord-nightly-channel-id",
            "14",
        ]);
        assert!(result.is_err());
    }
}
