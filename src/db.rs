//! `SQLite` persistence.
//!
//! Discord and GitHub IDs are `u64`; `SQLite` integers are `i64`. They are
//! stored bit-for-bit (`cast_signed` / `cast_unsigned`), so large Discord
//! snowflakes round-trip exactly even though they read as negative in `sqlite3`.

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    roles::{ContributionStats, RoleKind},
    status::{ItemKind, ItemStatus, ReleaseTrack},
};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database worker thread failed")]
    Join(#[from] tokio::task::JoinError),
    #[error("database lock poisoned by an earlier panic")]
    Poisoned,
    #[error("database holds an unknown {what} value {value:?}")]
    Corrupt { what: &'static str, value: String },
}

impl<T> From<PoisonError<T>> for DbError {
    fn from(_: PoisonError<T>) -> Self {
        Self::Poisoned
    }
}

/// Ordered schema migrations; `PRAGMA user_version` records how many ran.
const MIGRATIONS: &[&str] = &[
    r"
    CREATE TABLE tracked_items (
        kind TEXT NOT NULL,
        number INTEGER NOT NULL,
        thread_id INTEGER NOT NULL,
        status TEXT NOT NULL,
        content_hash TEXT NOT NULL,
        PRIMARY KEY (kind, number)
    );
    CREATE TABLE releases (
        release_id INTEGER PRIMARY KEY,
        track TEXT NOT NULL,
        channel_id INTEGER NOT NULL,
        message_id INTEGER NOT NULL,
        pinned INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE links (
        discord_user_id INTEGER PRIMARY KEY,
        github_user_id INTEGER NOT NULL UNIQUE,
        github_login TEXT NOT NULL,
        shoutouts INTEGER NOT NULL DEFAULT 0,
        linked_at TEXT NOT NULL
    );
    CREATE TABLE granted_roles (
        discord_user_id INTEGER NOT NULL,
        role TEXT NOT NULL,
        PRIMARY KEY (discord_user_id, role)
    );
    CREATE TABLE stats (
        github_user_id INTEGER PRIMARY KEY,
        reported INTEGER NOT NULL,
        completed INTEGER NOT NULL,
        merged INTEGER NOT NULL,
        updated_at TEXT NOT NULL
    );
    CREATE TABLE deliveries (
        delivery_id TEXT PRIMARY KEY,
        received_at INTEGER NOT NULL
    );
",
    r"
    CREATE TABLE bot_messages (
        key TEXT PRIMARY KEY,
        channel_id INTEGER NOT NULL,
        message_id INTEGER NOT NULL,
        content_hash TEXT NOT NULL
    );
",
];

/// Webhook delivery IDs are kept this long for de-duplication.
const DELIVERY_RETENTION_SECS: i64 = 7 * 24 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedItem {
    pub thread_id: u64,
    pub status: ItemStatus,
    pub content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedRelease {
    pub release_id: u64,
    pub track: ReleaseTrack,
    pub channel_id: u64,
    pub message_id: u64,
    pub pinned: bool,
}

/// A message the bot keeps up to date in place (pinned help, status board).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotMessage {
    pub channel_id: u64,
    pub message_id: u64,
    pub content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub discord_user_id: u64,
    pub github_user_id: u64,
    pub github_login: String,
    pub shoutouts: bool,
}

/// A cheaply clonable handle to the database.
#[derive(Debug, Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

const fn to_sql(id: u64) -> i64 {
    id.cast_signed()
}

const fn from_sql(id: i64) -> u64 {
    id.cast_unsigned()
}

fn track_from_key(key: &str) -> Result<ReleaseTrack, DbError> {
    match key {
        "stable" => Ok(ReleaseTrack::Stable),
        "nightly" => Ok(ReleaseTrack::Nightly),
        other => Err(DbError::Corrupt {
            what: "release track",
            value: other.to_owned(),
        }),
    }
}

impl Db {
    /// Opens (creating if needed) and migrates the database at `path`.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be opened or a migration fails.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        Self::from_connection(Connection::open(path)?)
    }

    /// An in-memory database, for tests.
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, DbError> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(mut conn: Connection) -> Result<Self, DbError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let applied = usize::try_from(version)
            .ok()
            .filter(|&v| v <= MIGRATIONS.len())
            .ok_or_else(|| DbError::Corrupt {
                what: "schema version (written by a newer build?)",
                value: version.to_string(),
            })?;
        for (index, migration) in (1i64..).zip(MIGRATIONS).skip(applied) {
            let tx = conn.transaction()?;
            tx.execute_batch(migration)?;
            tx.pragma_update(None, "user_version", index)?;
            tx.commit()?;
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    async fn call<R, F>(&self, f: F) -> Result<R, DbError>
    where
        R: Send + 'static,
        F: FnOnce(&Connection) -> Result<R, DbError> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let guard = conn.lock()?;
            f(&guard)
        })
        .await?
    }

    // ── Forum items ──────────────────────────────────────────────────────

    pub async fn tracked_item(
        &self,
        kind: ItemKind,
        number: u64,
    ) -> Result<Option<TrackedItem>, DbError> {
        self.call(move |c| {
            let row = c
                .query_row(
                    "SELECT thread_id, status, content_hash FROM tracked_items
                     WHERE kind = ?1 AND number = ?2",
                    params![kind.key(), to_sql(number)],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get(2)?)),
                )
                .optional()?;
            row.map(|(thread, status, content_hash)| {
                Ok(TrackedItem {
                    thread_id: from_sql(thread),
                    status: ItemStatus::from_key(&status).ok_or(DbError::Corrupt {
                        what: "item status",
                        value: status,
                    })?,
                    content_hash,
                })
            })
            .transpose()
        })
        .await
    }

    pub async fn save_tracked_item(
        &self,
        kind: ItemKind,
        number: u64,
        item: TrackedItem,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO tracked_items (kind, number, thread_id, status, content_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (kind, number) DO UPDATE SET
                    thread_id = excluded.thread_id,
                    status = excluded.status,
                    content_hash = excluded.content_hash",
                params![
                    kind.key(),
                    to_sql(number),
                    to_sql(item.thread_id),
                    item.status.key(),
                    item.content_hash
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn forget_tracked_item(&self, kind: ItemKind, number: u64) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "DELETE FROM tracked_items WHERE kind = ?1 AND number = ?2",
                params![kind.key(), to_sql(number)],
            )?;
            Ok(())
        })
        .await
    }

    /// Numbers of items whose post still shows them open.
    pub async fn open_tracked_numbers(&self, kind: ItemKind) -> Result<Vec<u64>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT number FROM tracked_items
                 WHERE kind = ?1 AND status IN ('open', 'draft') ORDER BY number",
            )?;
            let numbers = stmt
                .query_map(params![kind.key()], |r| r.get::<_, i64>(0))?
                .map(|n| n.map(from_sql))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(numbers)
        })
        .await
    }

    // ── Releases ─────────────────────────────────────────────────────────

    pub async fn tracked_release(
        &self,
        release_id: u64,
    ) -> Result<Option<TrackedRelease>, DbError> {
        self.call(move |c| {
            let row = c
                .query_row(
                    "SELECT track, channel_id, message_id, pinned FROM releases
                     WHERE release_id = ?1",
                    params![to_sql(release_id)],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, bool>(3)?,
                        ))
                    },
                )
                .optional()?;
            row.map(|(track, channel, message, pinned)| {
                Ok(TrackedRelease {
                    release_id,
                    track: track_from_key(&track)?,
                    channel_id: from_sql(channel),
                    message_id: from_sql(message),
                    pinned,
                })
            })
            .transpose()
        })
        .await
    }

    pub async fn save_release(&self, release: TrackedRelease) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO releases (release_id, track, channel_id, message_id, pinned)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (release_id) DO UPDATE SET
                    track = excluded.track,
                    channel_id = excluded.channel_id,
                    message_id = excluded.message_id,
                    pinned = excluded.pinned",
                params![
                    to_sql(release.release_id),
                    release.track.key(),
                    to_sql(release.channel_id),
                    to_sql(release.message_id),
                    release.pinned
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn pinned_releases(
        &self,
        track: ReleaseTrack,
    ) -> Result<Vec<TrackedRelease>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT release_id, channel_id, message_id FROM releases
                 WHERE track = ?1 AND pinned = 1",
            )?;
            let rows = stmt
                .query_map(params![track.key()], |r| {
                    Ok(TrackedRelease {
                        release_id: from_sql(r.get(0)?),
                        track,
                        channel_id: from_sql(r.get(1)?),
                        message_id: from_sql(r.get(2)?),
                        pinned: true,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn forget_release(&self, release_id: u64) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "DELETE FROM releases WHERE release_id = ?1",
                params![to_sql(release_id)],
            )?;
            Ok(())
        })
        .await
    }

    // ── Links ────────────────────────────────────────────────────────────

    fn link_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Link> {
        Ok(Link {
            discord_user_id: from_sql(r.get(0)?),
            github_user_id: from_sql(r.get(1)?),
            github_login: r.get(2)?,
            shoutouts: r.get(3)?,
        })
    }

    pub async fn link_for_discord(&self, discord_user_id: u64) -> Result<Option<Link>, DbError> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT discord_user_id, github_user_id, github_login, shoutouts
                 FROM links WHERE discord_user_id = ?1",
                params![to_sql(discord_user_id)],
                Self::link_from_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn link_for_github(&self, github_user_id: u64) -> Result<Option<Link>, DbError> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT discord_user_id, github_user_id, github_login, shoutouts
                 FROM links WHERE github_user_id = ?1",
                params![to_sql(github_user_id)],
                Self::link_from_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn all_links(&self) -> Result<Vec<Link>, DbError> {
        self.call(|c| {
            let mut stmt = c.prepare(
                "SELECT discord_user_id, github_user_id, github_login, shoutouts
                 FROM links ORDER BY discord_user_id",
            )?;
            let links = stmt
                .query_map([], Self::link_from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(links)
        })
        .await
    }

    /// Links a Discord user to a GitHub account, replacing any earlier link of
    /// either. Returns the Discord user who previously held this GitHub
    /// account, if it was someone else; their bot-granted roles must go.
    pub async fn save_link(
        &self,
        discord_user_id: u64,
        github_user_id: u64,
        github_login: String,
    ) -> Result<Option<u64>, DbError> {
        self.call(move |c| {
            let previous: Option<i64> = c
                .query_row(
                    "SELECT discord_user_id FROM links
                     WHERE github_user_id = ?1 AND discord_user_id != ?2",
                    params![to_sql(github_user_id), to_sql(discord_user_id)],
                    |r| r.get(0),
                )
                .optional()?;
            c.execute(
                "DELETE FROM links WHERE github_user_id = ?1 AND discord_user_id != ?2",
                params![to_sql(github_user_id), to_sql(discord_user_id)],
            )?;
            c.execute(
                "INSERT INTO links (discord_user_id, github_user_id, github_login, linked_at)
                 VALUES (?1, ?2, ?3, datetime('now'))
                 ON CONFLICT (discord_user_id) DO UPDATE SET
                    github_user_id = excluded.github_user_id,
                    github_login = excluded.github_login,
                    linked_at = excluded.linked_at",
                params![
                    to_sql(discord_user_id),
                    to_sql(github_user_id),
                    github_login
                ],
            )?;
            Ok(previous.map(from_sql))
        })
        .await
    }

    pub async fn update_login(&self, github_user_id: u64, login: String) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "UPDATE links SET github_login = ?2 WHERE github_user_id = ?1",
                params![to_sql(github_user_id), login],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn set_shoutouts(
        &self,
        discord_user_id: u64,
        enabled: bool,
    ) -> Result<bool, DbError> {
        self.call(move |c| {
            let changed = c.execute(
                "UPDATE links SET shoutouts = ?2 WHERE discord_user_id = ?1",
                params![to_sql(discord_user_id), enabled],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Removes a user's link and their grant records.
    pub async fn delete_link(&self, discord_user_id: u64) -> Result<Option<Link>, DbError> {
        let link = self.link_for_discord(discord_user_id).await?;
        self.call(move |c| {
            c.execute(
                "DELETE FROM links WHERE discord_user_id = ?1",
                params![to_sql(discord_user_id)],
            )?;
            c.execute(
                "DELETE FROM granted_roles WHERE discord_user_id = ?1",
                params![to_sql(discord_user_id)],
            )?;
            Ok(())
        })
        .await?;
        Ok(link)
    }

    // ── Roles and stats ──────────────────────────────────────────────────

    pub async fn granted_roles(&self, discord_user_id: u64) -> Result<BTreeSet<RoleKind>, DbError> {
        self.call(move |c| {
            let mut stmt =
                c.prepare("SELECT role FROM granted_roles WHERE discord_user_id = ?1")?;
            let keys = stmt
                .query_map(params![to_sql(discord_user_id)], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            // Unknown keys come from a role this build no longer has; skip them.
            Ok(keys.iter().filter_map(|k| RoleKind::from_key(k)).collect())
        })
        .await
    }

    pub async fn record_grant(&self, discord_user_id: u64, role: RoleKind) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT OR IGNORE INTO granted_roles (discord_user_id, role) VALUES (?1, ?2)",
                params![to_sql(discord_user_id), role.key()],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn forget_grant(&self, discord_user_id: u64, role: RoleKind) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "DELETE FROM granted_roles WHERE discord_user_id = ?1 AND role = ?2",
                params![to_sql(discord_user_id), role.key()],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn save_stats(
        &self,
        github_user_id: u64,
        stats: ContributionStats,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO stats (github_user_id, reported, completed, merged, updated_at)
                 VALUES (?1, ?2, ?3, ?4, datetime('now'))
                 ON CONFLICT (github_user_id) DO UPDATE SET
                    reported = excluded.reported,
                    completed = excluded.completed,
                    merged = excluded.merged,
                    updated_at = excluded.updated_at",
                params![
                    to_sql(github_user_id),
                    stats.reported,
                    stats.completed,
                    stats.merged
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn stats(&self, github_user_id: u64) -> Result<Option<ContributionStats>, DbError> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT reported, completed, merged FROM stats WHERE github_user_id = ?1",
                params![to_sql(github_user_id)],
                |r| {
                    Ok(ContributionStats {
                        reported: r.get(0)?,
                        completed: r.get(1)?,
                        merged: r.get(2)?,
                    })
                },
            )
            .optional()?)
        })
        .await
    }

    // ── Bot-maintained messages ──────────────────────────────────────────

    pub async fn bot_message(&self, key: &'static str) -> Result<Option<BotMessage>, DbError> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT channel_id, message_id, content_hash FROM bot_messages WHERE key = ?1",
                params![key],
                |r| {
                    Ok(BotMessage {
                        channel_id: from_sql(r.get(0)?),
                        message_id: from_sql(r.get(1)?),
                        content_hash: r.get(2)?,
                    })
                },
            )
            .optional()?)
        })
        .await
    }

    pub async fn save_bot_message(
        &self,
        key: &'static str,
        message: BotMessage,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO bot_messages (key, channel_id, message_id, content_hash)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (key) DO UPDATE SET
                    channel_id = excluded.channel_id,
                    message_id = excluded.message_id,
                    content_hash = excluded.content_hash",
                params![
                    key,
                    to_sql(message.channel_id),
                    to_sql(message.message_id),
                    message.content_hash
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Counts for the status board: tracked posts and linked users.
    pub async fn counts(&self) -> Result<(u64, u64), DbError> {
        self.call(|c| {
            let items: i64 = c.query_row("SELECT COUNT(*) FROM tracked_items", [], |r| r.get(0))?;
            let links: i64 = c.query_row("SELECT COUNT(*) FROM links", [], |r| r.get(0))?;
            Ok((items.cast_unsigned(), links.cast_unsigned()))
        })
        .await
    }

    // ── Webhook deliveries ───────────────────────────────────────────────

    /// Records a delivery ID. Returns `false` if it was already seen, which
    /// happens when GitHub redelivers.
    pub async fn record_delivery(
        &self,
        delivery_id: String,
        now_unix: i64,
    ) -> Result<bool, DbError> {
        self.call(move |c| {
            c.execute(
                "DELETE FROM deliveries WHERE received_at < ?1",
                params![now_unix - DELIVERY_RETENTION_SECS],
            )?;
            let inserted = c.execute(
                "INSERT OR IGNORE INTO deliveries (delivery_id, received_at) VALUES (?1, ?2)",
                params![delivery_id, now_unix],
            )?;
            Ok(inserted > 0)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_in_memory().unwrap()
    }

    #[tokio::test]
    async fn migrations_are_idempotent_on_reopen() {
        let dir = std::env::temp_dir().join(format!("freminal-bot-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        let _ = std::fs::remove_file(&path);
        {
            let db = Db::open(&path).unwrap();
            db.save_stats(1, ContributionStats::default())
                .await
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert!(db.stats(1).await.unwrap().is_some());
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn tracked_items_round_trip_with_large_ids() {
        let db = db();
        let item = TrackedItem {
            thread_id: u64::MAX - 5,
            status: ItemStatus::Draft,
            content_hash: "abc".into(),
        };
        db.save_tracked_item(ItemKind::Pull, 40, item.clone())
            .await
            .unwrap();
        assert_eq!(
            db.tracked_item(ItemKind::Pull, 40).await.unwrap(),
            Some(item)
        );
        assert_eq!(db.tracked_item(ItemKind::Issue, 40).await.unwrap(), None);
        assert_eq!(
            db.open_tracked_numbers(ItemKind::Pull).await.unwrap(),
            vec![40]
        );

        let merged = TrackedItem {
            thread_id: 1,
            status: ItemStatus::Merged,
            content_hash: "def".into(),
        };
        db.save_tracked_item(ItemKind::Pull, 40, merged)
            .await
            .unwrap();
        assert_eq!(
            db.open_tracked_numbers(ItemKind::Pull).await.unwrap(),
            Vec::<u64>::new()
        );

        db.forget_tracked_item(ItemKind::Pull, 40).await.unwrap();
        assert_eq!(db.tracked_item(ItemKind::Pull, 40).await.unwrap(), None);
    }

    #[tokio::test]
    async fn releases_and_pins() {
        let db = db();
        let release = TrackedRelease {
            release_id: 9,
            track: ReleaseTrack::Nightly,
            channel_id: 100,
            message_id: 200,
            pinned: true,
        };
        db.save_release(release.clone()).await.unwrap();
        assert_eq!(db.tracked_release(9).await.unwrap(), Some(release.clone()));
        assert_eq!(
            db.pinned_releases(ReleaseTrack::Nightly).await.unwrap(),
            vec![release]
        );
        assert_eq!(
            db.pinned_releases(ReleaseTrack::Stable).await.unwrap(),
            vec![]
        );
        db.forget_release(9).await.unwrap();
        assert_eq!(db.tracked_release(9).await.unwrap(), None);
    }

    #[tokio::test]
    async fn linking_moves_an_account_between_users() {
        let db = db();
        assert_eq!(db.save_link(1, 500, "octocat".into()).await.unwrap(), None);
        db.record_grant(1, RoleKind::Contributor).await.unwrap();

        // The same GitHub account linked from another Discord user moves.
        assert_eq!(
            db.save_link(2, 500, "octocat".into()).await.unwrap(),
            Some(1)
        );
        assert_eq!(db.link_for_discord(1).await.unwrap(), None);
        assert_eq!(
            db.link_for_github(500)
                .await
                .unwrap()
                .unwrap()
                .discord_user_id,
            2
        );

        // Relinking the same pair is not a move.
        assert_eq!(db.save_link(2, 500, "octocat".into()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn relinking_replaces_a_users_previous_account() {
        let db = db();
        db.save_link(1, 500, "old".into()).await.unwrap();
        db.save_link(1, 600, "new".into()).await.unwrap();
        assert_eq!(db.link_for_github(500).await.unwrap(), None);
        assert_eq!(
            db.link_for_discord(1).await.unwrap().unwrap().github_login,
            "new"
        );
    }

    #[tokio::test]
    async fn shoutouts_login_updates_and_deletion() {
        let db = db();
        assert!(!db.set_shoutouts(1, true).await.unwrap(), "no link yet");
        db.save_link(1, 500, "octocat".into()).await.unwrap();
        assert!(db.set_shoutouts(1, true).await.unwrap());
        db.update_login(500, "renamed".into()).await.unwrap();
        let link = db.link_for_discord(1).await.unwrap().unwrap();
        assert!(link.shoutouts);
        assert_eq!(link.github_login, "renamed");
        assert_eq!(db.all_links().await.unwrap(), vec![link.clone()]);

        db.record_grant(1, RoleKind::BugReporter).await.unwrap();
        assert_eq!(db.delete_link(1).await.unwrap(), Some(link));
        assert!(db.granted_roles(1).await.unwrap().is_empty());
        assert_eq!(db.all_links().await.unwrap(), vec![]);
    }

    #[tokio::test]
    async fn grants_round_trip() {
        let db = db();
        db.record_grant(1, RoleKind::Core).await.unwrap();
        db.record_grant(1, RoleKind::Core).await.unwrap();
        db.record_grant(1, RoleKind::BugHunter).await.unwrap();
        assert_eq!(
            db.granted_roles(1).await.unwrap(),
            [RoleKind::BugHunter, RoleKind::Core].into_iter().collect()
        );
        db.forget_grant(1, RoleKind::Core).await.unwrap();
        assert_eq!(
            db.granted_roles(1).await.unwrap(),
            std::iter::once(RoleKind::BugHunter).collect()
        );
    }

    #[tokio::test]
    async fn stats_upsert() {
        let db = db();
        let stats = ContributionStats {
            reported: 2,
            completed: 1,
            merged: 4,
        };
        db.save_stats(7, stats).await.unwrap();
        assert_eq!(db.stats(7).await.unwrap(), Some(stats));
        assert_eq!(db.stats(8).await.unwrap(), None);
    }

    #[tokio::test]
    async fn bot_messages_round_trip_and_counts() {
        let db = db();
        assert_eq!(db.bot_message("help").await.unwrap(), None);
        let message = BotMessage {
            channel_id: 1,
            message_id: 2,
            content_hash: "h".into(),
        };
        db.save_bot_message("help", message.clone()).await.unwrap();
        assert_eq!(db.bot_message("help").await.unwrap(), Some(message));
        db.save_link(1, 500, "a".into()).await.unwrap();
        assert_eq!(db.counts().await.unwrap(), (0, 1));
    }

    #[tokio::test]
    async fn deliveries_are_deduplicated_and_pruned() {
        let db = db();
        assert!(db.record_delivery("a".into(), 1_000_000).await.unwrap());
        assert!(!db.record_delivery("a".into(), 1_000_001).await.unwrap());
        let later = 1_000_000 + DELIVERY_RETENTION_SECS + 1;
        assert!(
            db.record_delivery("a".into(), later).await.unwrap(),
            "pruned"
        );
    }
}
