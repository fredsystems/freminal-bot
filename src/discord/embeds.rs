//! Embed builders. Pure functions of their input, so they are tested by
//! serialising the result.
//!
//! Everything here renders text that originates on GitHub. It only ever goes
//! into embeds, which Discord never turns into pings, and every message the
//! bot sends also disables mentions explicitly.

use poise::serenity_prelude::{CreateEmbed, CreateEmbedFooter, Timestamp};
use sha2::{Digest, Sha256};

use crate::{
    github::model::{Issue, PullRequest, Release, ReviewState},
    roles::{ContributionStats, RoleKind, Thresholds},
    status::{ItemKind, ItemStatus, ReleaseTrack},
    text::{excerpt, truncate},
};

const DESCRIPTION_LIMIT: usize = 1500;
const ACTIVITY_LIMIT: usize = 700;
const FIELD_LIMIT: usize = 1024;
const TITLE_LIMIT: usize = 256;

fn timestamp(ts: jiff::Timestamp) -> Option<Timestamp> {
    Timestamp::from_unix_timestamp(ts.as_second()).ok()
}

/// `[login](profile)`, plus a Discord mention when the account is linked.
fn person(login: &str, url: &str, discord: Option<u64>) -> String {
    discord.map_or_else(
        || format!("[{login}]({url})"),
        |id| format!("[{login}]({url}) · <@{id}>"),
    )
}

fn labels(names: impl Iterator<Item = String>) -> Option<String> {
    let joined = names
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then(|| truncate(&joined, FIELD_LIMIT))
}

fn with_timestamp(embed: CreateEmbed, ts: Option<jiff::Timestamp>) -> CreateEmbed {
    match ts.and_then(timestamp) {
        Some(t) => embed.timestamp(t),
        None => embed,
    }
}

/// The starter message of an issue's forum post.
pub fn issue_embed(issue: &Issue, author_discord: Option<u64>) -> CreateEmbed {
    let status = ItemStatus::of_issue(issue);
    let mut embed = CreateEmbed::new()
        .title(truncate(
            &format!("#{} {}", issue.number, issue.title),
            TITLE_LIMIT,
        ))
        .url(&issue.html_url)
        .colour(status.colour())
        .description(excerpt(issue.body.as_deref(), DESCRIPTION_LIMIT))
        .field("Status", status.label(), true)
        .field(
            "Opened by",
            person(&issue.user.login, &issue.user.html_url, author_discord),
            true,
        )
        .footer(CreateEmbedFooter::new(ItemKind::Issue.noun()));
    if let Some(labels) = labels(issue.labels.iter().map(|l| l.name.clone())) {
        embed = embed.field("Labels", labels, false);
    }
    with_timestamp(embed, Some(issue.created_at))
}

/// The starter message of a pull request's forum post.
pub fn pull_embed(pull: &PullRequest, author_discord: Option<u64>) -> CreateEmbed {
    let status = ItemStatus::of_pull(pull);
    let mut embed = CreateEmbed::new()
        .title(truncate(
            &format!("#{} {}", pull.number, pull.title),
            TITLE_LIMIT,
        ))
        .url(&pull.html_url)
        .colour(status.colour())
        .description(excerpt(pull.body.as_deref(), DESCRIPTION_LIMIT))
        .field("Status", status.label(), true)
        .field(
            "Author",
            person(&pull.user.login, &pull.user.html_url, author_discord),
            true,
        )
        .field(
            "Branch",
            truncate(
                &format!("`{}` → `{}`", pull.head.name, pull.base.name),
                FIELD_LIMIT,
            ),
            false,
        )
        .footer(CreateEmbedFooter::new(ItemKind::Pull.noun()));
    if let (Some(add), Some(del), Some(files)) =
        (pull.additions, pull.deletions, pull.changed_files)
    {
        embed = embed.field("Changes", format!("+{add} −{del} in {files} files"), true);
    }
    if let Some(labels) = labels(pull.labels.iter().map(|l| l.name.clone())) {
        embed = embed.field("Labels", labels, false);
    }
    with_timestamp(embed, Some(pull.created_at))
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes;
    let mut tenths = 0;
    let mut unit = 0;
    while value >= 1024 && unit < UNITS.len() - 1 {
        tenths = (value % 1024) * 10 / 1024;
        value /= 1024;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{value}.{tenths} {}", UNITS[unit])
    }
}

/// Markdown links to the release's assets, as many as fit in one field.
fn downloads(release: &Release) -> Option<String> {
    let mut out = String::new();
    let mut shown = 0usize;
    for asset in &release.assets {
        let line = format!(
            "[{}]({}) ({})\n",
            asset.name,
            asset.browser_download_url,
            human_size(asset.size)
        );
        // Leave room for the "and N more" line.
        if out.len() + line.len() > FIELD_LIMIT - 40 {
            break;
        }
        out.push_str(&line);
        shown += 1;
    }
    let hidden = release.assets.len() - shown;
    if hidden > 0 {
        out.push_str("…and ");
        out.push_str(&hidden.to_string());
        out.push_str(" more on the release page");
    }
    let trimmed = out.trim_end();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// A release announcement.
pub fn release_embed(release: &Release, track: ReleaseTrack) -> CreateEmbed {
    let heading = match track {
        ReleaseTrack::Stable => "Release",
        ReleaseTrack::Nightly => "Nightly build",
    };
    let mut embed = CreateEmbed::new()
        .title(truncate(release.display_name(), TITLE_LIMIT))
        .url(&release.html_url)
        .colour(track.colour())
        .description(excerpt(release.body.as_deref(), DESCRIPTION_LIMIT))
        .field("Tag", format!("`{}`", release.tag_name), true)
        .footer(CreateEmbedFooter::new(heading));
    if let Some(downloads) = downloads(release) {
        embed = embed.field("Downloads", downloads, false);
    }
    with_timestamp(embed, release.published_at)
}

/// Something that happened on an item, posted as a reply in its thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activity {
    Reopened {
        by: String,
    },
    Closed {
        status: ItemStatus,
        by: String,
    },
    ReadyForReview {
        by: String,
    },
    ConvertedToDraft {
        by: String,
    },
    Comment {
        author: String,
        body: Option<String>,
        url: String,
    },
    Review {
        author: String,
        state: ReviewState,
        body: Option<String>,
        url: String,
    },
}

/// The reply embed for an [`Activity`].
pub fn activity_embed(activity: &Activity) -> CreateEmbed {
    match activity {
        Activity::Reopened { by } => CreateEmbed::new()
            .colour(ItemStatus::Open.colour())
            .description(format!("🟢 Reopened by **{by}**")),
        Activity::Closed { status, by } => CreateEmbed::new()
            .colour(status.colour())
            .description(format!("{} by **{by}**", status.label())),
        Activity::ReadyForReview { by } => CreateEmbed::new()
            .colour(ItemStatus::Open.colour())
            .description(format!("👀 Marked ready for review by **{by}**")),
        Activity::ConvertedToDraft { by } => CreateEmbed::new()
            .colour(ItemStatus::Draft.colour())
            .description(format!("📝 Converted to draft by **{by}**")),
        Activity::Comment { author, body, url } => CreateEmbed::new()
            .title(truncate(&format!("💬 {author} commented"), TITLE_LIMIT))
            .url(url)
            .description(excerpt(body.as_deref(), ACTIVITY_LIMIT)),
        Activity::Review {
            author,
            state,
            body,
            url,
        } => {
            let (verb, colour) = match state {
                ReviewState::Approved => ("✅ approved these changes", 0x002D_A44E),
                ReviewState::ChangesRequested => ("🔁 requested changes", 0x00CF_222E),
                _ => ("💬 reviewed", 0x006E_7781),
            };
            CreateEmbed::new()
                .title(truncate(&format!("{author} {verb}"), TITLE_LIMIT))
                .url(url)
                .colour(colour)
                .description(excerpt(body.as_deref(), ACTIVITY_LIMIT))
        }
    }
}

/// A fingerprint of what a post shows, so unchanged posts are not edited.
#[must_use]
pub fn content_hash(thread_name: &str, status: ItemStatus, embed: &CreateEmbed) -> String {
    let mut hasher = Sha256::new();
    hasher.update(thread_name.as_bytes());
    hasher.update([0]);
    hasher.update(status.key().as_bytes());
    hasher.update([0]);
    // Serialising a builder only fails for non-string map keys, which an
    // embed never has; an empty fallback just costs one extra edit.
    hasher.update(serde_json::to_vec(embed).unwrap_or_default());
    hex::encode(hasher.finalize())
}

/// The `/whoami` summary: linked account, counts, and progress per role.
pub fn whoami_embed(
    login: &str,
    stats: Option<ContributionStats>,
    thresholds: Thresholds,
    enabled_roles: &[RoleKind],
    shoutouts: bool,
) -> CreateEmbed {
    let mut embed = CreateEmbed::new()
        .title(format!("Linked to {login}"))
        .url(format!("https://github.com/{login}"))
        .colour(ACCENT);
    match stats {
        None => {
            embed = embed.description("Your contributions have not been counted yet.");
        }
        Some(stats) => {
            let lines: Vec<String> = enabled_roles
                .iter()
                .map(|&role| {
                    let have = role.stat(stats);
                    let need = thresholds.for_role(role);
                    let mark = if need > 0 && have >= need {
                        "✅"
                    } else {
                        "▫️"
                    };
                    format!(
                        "{mark} **{}**: {have}/{need} {}",
                        role.display_name(),
                        role.measure()
                    )
                })
                .collect();
            embed = embed.description(if lines.is_empty() {
                "No contribution roles are configured on this server.".to_owned()
            } else {
                lines.join("\n")
            });
        }
    }
    embed.footer(CreateEmbedFooter::new(if shoutouts {
        "Public shoutouts: on (/shoutouts to change)"
    } else {
        "Public shoutouts: off (/shoutouts to change)"
    }))
}

/// One line of `/help`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpEntry {
    /// With the slash and any subcommand: `/layout check`.
    pub usage: String,
    pub description: String,
    pub admin: bool,
}

/// The command list, for `/help` and the pinned message. Admin commands are
/// listed only when `show_admin` is set.
pub fn help_embed(entries: &[HelpEntry], show_admin: bool) -> CreateEmbed {
    let line = |e: &HelpEntry| format!("`{}`: {}", e.usage, e.description);
    let everyone: Vec<String> = entries.iter().filter(|e| !e.admin).map(line).collect();
    let mut embed = CreateEmbed::new()
        .title("freminal-bot commands")
        .colour(ACCENT)
        .description(everyone.join("\n"))
        .footer(CreateEmbedFooter::new(
            "Replies are only visible to you. Run commands in this channel.",
        ));
    if show_admin {
        let admin: Vec<String> = entries.iter().filter(|e| e.admin).map(line).collect();
        if !admin.is_empty() {
            embed = embed.field("Admin", truncate(&admin.join("\n"), FIELD_LIMIT), false);
        }
    }
    embed
}

const ACCENT: u32 = 0x0058_65F2;

/// Discord's `<t:...:R>` markup: a timestamp each client shows relative to
/// its own clock, so "3 minutes ago" keeps counting without edits.
fn relative(ts: jiff::Timestamp) -> String {
    format!("<t:{}:R>", ts.as_second())
}

/// The status board message.
pub fn status_embed(
    snap: &crate::health::Snapshot,
    tracked_posts: u64,
    linked_users: u64,
    now: jiff::Timestamp,
) -> CreateEmbed {
    let discord = if snap.connected {
        snap.latency.map_or_else(
            || "🟢 Connected".to_owned(),
            |latency| format!("🟢 Connected ({} ms)", latency.as_millis()),
        )
    } else {
        format!("🔴 Disconnected since {}", relative(snap.connection_since))
    };
    let reconcile = snap.last_reconcile.as_ref().map_or_else(
        || "not yet".to_owned(),
        |o| match &o.result {
            Ok(summary) => format!("✅ {} ({summary})", relative(o.at)),
            Err(error) => format!("❌ {}: {}", relative(o.at), truncate(error, 300)),
        },
    );
    let webhook = snap.last_webhook.as_ref().map_or_else(
        || "none yet".to_owned(),
        |(at, event)| format!("{} (`{event}`)", relative(*at)),
    );
    let mut embed = CreateEmbed::new()
        .title("freminal-bot status")
        .colour(if snap.connected {
            0x002D_A44E
        } else {
            0x00CF_222E
        })
        .description(format!(
            "Last updated {}. If this is more than ~10 minutes old, the bot is down.",
            relative(now)
        ))
        .field("Discord", discord, true)
        .field("Version", snap.version, true)
        .field("Started", relative(snap.started), true)
        .field("Last reconcile", reconcile, false)
        .field(
            "Webhooks",
            format!("{} received; last {webhook}", snap.webhooks),
            false,
        )
        .field(
            "Jobs",
            format!("{} done, {} failed", snap.jobs_ok, snap.jobs_failed),
            true,
        )
        .field(
            "Tracking",
            format!("{tracked_posts} posts, {linked_users} linked users"),
            true,
        );
    if let Some((at, error)) = &snap.last_error {
        embed = embed.field(
            "Last error",
            format!("{}: {}", relative(*at), truncate(error, 500)),
            false,
        );
    }
    embed
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::github::event::fixtures;

    fn json(embed: &CreateEmbed) -> Value {
        serde_json::to_value(embed).unwrap()
    }

    fn field<'a>(embed: &'a Value, name: &str) -> Option<&'a str> {
        embed["fields"]
            .as_array()?
            .iter()
            .find(|f| f["name"] == name)
            .and_then(|f| f["value"].as_str())
    }

    #[test]
    fn issue_embed_shows_status_author_and_labels() {
        let issue: Issue =
            serde_json::from_value(fixtures::issue(12, "closed", Some("not_planned"))).unwrap();
        let embed = json(&issue_embed(&issue, Some(42)));
        assert_eq!(embed["title"], "#12 Cursor trail is left behind");
        assert_eq!(embed["description"], "Steps to reproduce");
        assert_eq!(field(&embed, "Status"), Some("⚪ Closed as not planned"));
        assert_eq!(
            field(&embed, "Opened by"),
            Some("[reporter](https://github.com/reporter) · <@42>")
        );
        assert_eq!(field(&embed, "Labels"), Some("`bug`"));
        assert!(embed["timestamp"].is_string());
    }

    #[test]
    fn pull_embed_shows_branch_and_changes() {
        let pull: PullRequest =
            serde_json::from_value(fixtures::pull(40, "open", true, false)).unwrap();
        let embed = json(&pull_embed(&pull, None));
        assert_eq!(field(&embed, "Status"), Some("📝 Draft"));
        assert_eq!(field(&embed, "Branch"), Some("`fix/cursor` → `main`"));
        assert_eq!(field(&embed, "Changes"), Some("+10 −2 in 3 files"));
        assert_eq!(field(&embed, "Labels"), None);
    }

    #[test]
    fn pull_embed_omits_changes_from_list_responses() {
        let mut pull: PullRequest =
            serde_json::from_value(fixtures::pull(40, "open", false, false)).unwrap();
        pull.additions = None;
        assert_eq!(field(&json(&pull_embed(&pull, None)), "Changes"), None);
    }

    #[test]
    fn release_embed_lists_downloads() {
        let release: Release =
            serde_json::from_value(fixtures::release(1, "nightly-20261212", true)).unwrap();
        let embed = json(&release_embed(&release, ReleaseTrack::Nightly));
        assert_eq!(embed["title"], "Freminal nightly-20261212");
        assert_eq!(embed["footer"]["text"], "Nightly build");
        assert_eq!(
            field(&embed, "Downloads"),
            Some("[freminal-linux-amd64](https://example.invalid/a) (1.0 KiB)")
        );
    }

    #[test]
    fn downloads_field_stays_within_discords_limit() {
        let mut release: Release =
            serde_json::from_value(fixtures::release(1, "v1", false)).unwrap();
        let asset = release.assets[0].clone();
        release.assets = vec![asset; 40];
        let value = downloads(&release).unwrap();
        assert!(value.chars().count() <= FIELD_LIMIT);
        assert!(value.ends_with("more on the release page"));
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(25 * 1024 * 1024), "25.0 MiB");
    }

    #[test]
    fn activity_embeds() {
        let closed = json(&activity_embed(&Activity::Closed {
            status: ItemStatus::Merged,
            by: "fred".into(),
        }));
        assert_eq!(closed["description"], "🟣 Merged by **fred**");

        let review = json(&activity_embed(&Activity::Review {
            author: "ann".into(),
            state: ReviewState::ChangesRequested,
            body: Some("please fix".into()),
            url: "https://example.invalid/r".into(),
        }));
        assert_eq!(review["title"], "ann 🔁 requested changes");
        assert_eq!(review["description"], "please fix");
    }

    #[test]
    fn content_hash_tracks_changes() {
        let issue: Issue = serde_json::from_value(fixtures::issue(1, "open", None)).unwrap();
        let a = content_hash("#1 a", ItemStatus::Open, &issue_embed(&issue, None));
        let b = content_hash("#1 a", ItemStatus::Open, &issue_embed(&issue, None));
        let c = content_hash("#1 a", ItemStatus::Open, &issue_embed(&issue, Some(5)));
        let d = content_hash("#1 b", ItemStatus::Open, &issue_embed(&issue, None));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }

    fn entries() -> Vec<HelpEntry> {
        vec![
            HelpEntry {
                usage: "/link".into(),
                description: "Link GitHub".into(),
                admin: false,
            },
            HelpEntry {
                usage: "/resync".into(),
                description: "Re-sync".into(),
                admin: true,
            },
        ]
    }

    #[test]
    fn help_hides_admin_commands_unless_asked() {
        let public = json(&help_embed(&entries(), false));
        assert_eq!(public["description"], "`/link`: Link GitHub");
        assert_eq!(field(&public, "Admin"), None);
        let admin = json(&help_embed(&entries(), true));
        assert_eq!(field(&admin, "Admin"), Some("`/resync`: Re-sync"));
    }

    fn snapshot() -> crate::health::Snapshot {
        let (health, _rx) = crate::health::Health::new(jiff::Timestamp::from_second(1000).unwrap());
        health.snapshot()
    }

    #[test]
    fn status_shows_connection_and_activity() {
        let now = jiff::Timestamp::from_second(2000).unwrap();
        let mut snap = snapshot();
        let down = json(&status_embed(&snap, 3, 1, now));
        assert_eq!(
            field(&down, "Discord"),
            Some("🔴 Disconnected since <t:1000:R>")
        );
        assert_eq!(field(&down, "Last reconcile"), Some("not yet"));
        assert_eq!(field(&down, "Tracking"), Some("3 posts, 1 linked users"));
        assert_eq!(field(&down, "Last error"), None);
        assert!(down["description"].as_str().unwrap().contains("<t:2000:R>"));

        snap.connected = true;
        snap.latency = Some(std::time::Duration::from_millis(42));
        snap.last_reconcile = Some(crate::health::Outcome {
            at: now,
            result: Err("GitHub said no".into()),
        });
        snap.last_error = Some((now, "boom".into()));
        let up = json(&status_embed(&snap, 3, 1, now));
        assert_eq!(field(&up, "Discord"), Some("🟢 Connected (42 ms)"));
        assert_eq!(
            field(&up, "Last reconcile"),
            Some("❌ <t:2000:R>: GitHub said no")
        );
        assert_eq!(field(&up, "Last error"), Some("<t:2000:R>: boom"));
    }

    #[test]
    fn whoami_shows_progress() {
        let thresholds = Thresholds {
            bug_reporter: 1,
            bug_hunter: 3,
            contributor: 1,
            core: 10,
        };
        let stats = ContributionStats {
            reported: 2,
            completed: 1,
            merged: 0,
        };
        let embed = json(&whoami_embed(
            "octocat",
            Some(stats),
            thresholds,
            &[RoleKind::BugReporter, RoleKind::BugHunter],
            false,
        ));
        assert_eq!(
            embed["description"],
            "✅ **Bug Reporter**: 2/1 issues reported\n▫️ **Bug Hunter**: 1/3 issues resolved"
        );
    }
}
