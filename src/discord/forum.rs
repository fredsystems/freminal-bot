//! One forum post per issue or pull request, kept in step with GitHub.
//!
//! A post's tag shows its state; closed items are archived, so the forum's
//! active list is the open work. Replies in the thread record what happened.
//! Closed posts are also locked: members may reply in open posts, and a reply
//! to an archived but unlocked post would reopen it.

use std::{collections::HashMap, sync::Arc};

use poise::serenity_prelude::{
    self as serenity, AutoArchiveDuration, ChannelId, ChannelType, CreateAllowedMentions,
    CreateEmbed, CreateForumPost, CreateMessage, EditMessage, EditThread, ForumTagId, Http,
    MessageId,
};
use tracing::{info, warn};

use super::{
    DiscordError, UNKNOWN_CHANNEL,
    embeds::{Activity, activity_embed, content_hash},
    error_code,
};
use crate::{
    db::{Db, TrackedItem},
    status::{ItemKind, ItemStatus},
};

/// Forum tag IDs for each status, resolved by name at startup.
#[derive(Debug, Clone, Default)]
pub struct TagSet {
    by_status: HashMap<ItemStatus, ForumTagId>,
}

impl TagSet {
    /// Matches each status's tag name against the forum's tags,
    /// case-insensitively. Returns the set and the names that were missing.
    #[must_use]
    pub fn match_names(
        available: &[(ForumTagId, String)],
        statuses: &[ItemStatus],
    ) -> (Self, Vec<&'static str>) {
        let mut by_status = HashMap::new();
        let mut missing = Vec::new();
        for &status in statuses {
            let wanted = status.tag_name();
            match available
                .iter()
                .find(|(_, name)| name.eq_ignore_ascii_case(wanted))
            {
                Some((id, _)) => {
                    by_status.insert(status, *id);
                }
                None if !missing.contains(&wanted) => missing.push(wanted),
                None => {}
            }
        }
        (Self { by_status }, missing)
    }

    #[must_use]
    pub fn for_status(&self, status: ItemStatus) -> Vec<ForumTagId> {
        self.by_status.get(&status).copied().into_iter().collect()
    }
}

/// What to do with an item's post.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStep {
    /// Closed and never posted: old history is not backfilled.
    Skip,
    Create,
    Update(UpdatePlan),
}

/// What an existing post needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdatePlan {
    pub thread_id: u64,
    pub content_changed: bool,
    pub status_changed: bool,
}

impl SyncStep {
    #[must_use]
    pub fn plan(existing: Option<&TrackedItem>, status: ItemStatus, hash: &str) -> Self {
        match existing {
            None if status.is_open() => Self::Create,
            None => Self::Skip,
            Some(item) => Self::Update(UpdatePlan {
                thread_id: item.thread_id,
                content_changed: item.content_hash != hash,
                status_changed: item.status != status,
            }),
        }
    }
}

/// The desired state of one item's post.
#[derive(Debug, Clone)]
pub struct ItemView {
    pub kind: ItemKind,
    pub number: u64,
    pub name: String,
    pub status: ItemStatus,
    pub embed: CreateEmbed,
}

fn no_mentions() -> CreateAllowedMentions {
    CreateAllowedMentions::new()
}

#[derive(Debug, Clone)]
pub struct Forums {
    http: Arc<Http>,
    db: Db,
    issues: (ChannelId, TagSet),
    pulls: (ChannelId, TagSet),
}

impl Forums {
    /// Looks both forum channels up and resolves their tags.
    ///
    /// # Errors
    ///
    /// Fails when a channel cannot be fetched or is not a forum. Missing tags
    /// are logged, not fatal: posts are created without them.
    pub async fn resolve(
        http: Arc<Http>,
        db: Db,
        issues_forum: ChannelId,
        pulls_forum: ChannelId,
    ) -> Result<Self, DiscordError> {
        let issue_tags = resolve_tags(&http, issues_forum, &ItemStatus::ISSUE_STATES).await?;
        let pull_tags = resolve_tags(&http, pulls_forum, &ItemStatus::PULL_STATES).await?;
        Ok(Self {
            http,
            db,
            issues: (issues_forum, issue_tags),
            pulls: (pulls_forum, pull_tags),
        })
    }

    const fn forum(&self, kind: ItemKind) -> &(ChannelId, TagSet) {
        match kind {
            ItemKind::Issue => &self.issues,
            ItemKind::Pull => &self.pulls,
        }
    }

    /// Brings an item's post in line with `view`, posting `activity` in the
    /// thread if given.
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn sync(
        &self,
        view: ItemView,
        activity: Option<Activity>,
    ) -> Result<(), DiscordError> {
        let hash = content_hash(&view.name, view.status, &view.embed);
        let existing = self.db.tracked_item(view.kind, view.number).await?;
        match SyncStep::plan(existing.as_ref(), view.status, &hash) {
            SyncStep::Skip => Ok(()),
            SyncStep::Create => self.create(&view, hash).await,
            SyncStep::Update(plan) => {
                let result = self.update(&view, &hash, plan, activity).await;
                match result {
                    Err(DiscordError::Serenity(e)) if error_code(&e) == Some(UNKNOWN_CHANNEL) => {
                        warn!(
                            kind = view.kind.key(),
                            number = view.number,
                            "post was deleted; recreating"
                        );
                        self.db.forget_tracked_item(view.kind, view.number).await?;
                        if view.status.is_open() {
                            self.create(&view, hash).await?;
                        }
                        Ok(())
                    }
                    other => other,
                }
            }
        }
    }

    async fn create(&self, view: &ItemView, hash: String) -> Result<(), DiscordError> {
        let (forum, tags) = self.forum(view.kind);
        let message = CreateMessage::new()
            .embed(view.embed.clone())
            .allowed_mentions(no_mentions());
        let post = forum
            .create_forum_post(
                &self.http,
                CreateForumPost::new(view.name.clone(), message)
                    .auto_archive_duration(AutoArchiveDuration::OneWeek)
                    .set_applied_tags(tags.for_status(view.status)),
            )
            .await?;
        self.db
            .save_tracked_item(
                view.kind,
                view.number,
                TrackedItem {
                    thread_id: post.id.get(),
                    status: view.status,
                    content_hash: hash,
                },
            )
            .await?;
        info!(kind = view.kind.key(), number = view.number, thread = %post.id, "created post");
        Ok(())
    }

    async fn update(
        &self,
        view: &ItemView,
        hash: &str,
        plan: UpdatePlan,
        activity: Option<Activity>,
    ) -> Result<(), DiscordError> {
        let UpdatePlan {
            thread_id,
            content_changed,
            status_changed,
        } = plan;
        if !content_changed && !status_changed && activity.is_none() {
            return Ok(());
        }
        let thread = ChannelId::new(thread_id);
        // An archived thread rejects edits until it is reopened. Open posts
        // can be archived too, by Discord's inactivity timer, so this is
        // unconditional rather than based on the stored status.
        thread
            .edit_thread(&self.http, EditThread::new().archived(false).locked(false))
            .await?;
        if content_changed {
            // A forum post's starter message has the same ID as its thread.
            thread
                .edit_message(
                    &self.http,
                    MessageId::new(thread_id),
                    EditMessage::new()
                        .embed(view.embed.clone())
                        .allowed_mentions(no_mentions()),
                )
                .await?;
        }
        if let Some(activity) = activity {
            thread
                .send_message(
                    &self.http,
                    CreateMessage::new()
                        .embed(activity_embed(&activity))
                        .allowed_mentions(no_mentions()),
                )
                .await?;
        }
        let (_, tags) = self.forum(view.kind);
        thread
            .edit_thread(
                &self.http,
                EditThread::new()
                    .name(view.name.clone())
                    .applied_tags(tags.for_status(view.status))
                    .archived(!view.status.is_open())
                    .locked(!view.status.is_open()),
            )
            .await?;
        self.db
            .save_tracked_item(
                view.kind,
                view.number,
                TrackedItem {
                    thread_id,
                    status: view.status,
                    content_hash: hash.to_owned(),
                },
            )
            .await?;
        Ok(())
    }

    /// Posts activity in an item's thread without touching the starter
    /// message, for events that do not carry the full item (comments,
    /// reviews). Does nothing for untracked items.
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn post_activity(
        &self,
        kind: ItemKind,
        number: u64,
        activity: &Activity,
    ) -> Result<(), DiscordError> {
        let Some(item) = self.db.tracked_item(kind, number).await? else {
            return Ok(());
        };
        let thread = ChannelId::new(item.thread_id);
        let archived = !item.status.is_open();
        let result = async {
            thread
                .edit_thread(&self.http, EditThread::new().archived(false).locked(false))
                .await?;
            thread
                .send_message(
                    &self.http,
                    CreateMessage::new()
                        .embed(activity_embed(activity))
                        .allowed_mentions(no_mentions()),
                )
                .await?;
            if archived {
                thread
                    .edit_thread(&self.http, EditThread::new().archived(true).locked(true))
                    .await?;
            }
            Ok::<(), serenity::Error>(())
        }
        .await;
        match result {
            Err(e) if error_code(&e) == Some(UNKNOWN_CHANNEL) => {
                self.db.forget_tracked_item(kind, number).await?;
                Ok(())
            }
            other => Ok(other?),
        }
    }

    /// Reopens an open item's post if Discord archived it for inactivity,
    /// so the forum's active list keeps showing all open work.
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn keep_active(&self, kind: ItemKind, number: u64) -> Result<(), DiscordError> {
        let Some(item) = self.db.tracked_item(kind, number).await? else {
            return Ok(());
        };
        if !item.status.is_open() {
            return Ok(());
        }
        let thread = ChannelId::new(item.thread_id);
        let archived = match thread.to_channel(&*self.http).await {
            Ok(channel) => channel
                .guild()
                .and_then(|c| c.thread_metadata)
                .is_some_and(|m| m.archived),
            Err(e) if error_code(&e) == Some(UNKNOWN_CHANNEL) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if archived {
            thread
                .edit_thread(&self.http, EditThread::new().archived(false).locked(false))
                .await?;
            info!(kind = kind.key(), number, "reopened auto-archived post");
        }
        Ok(())
    }

    /// Deletes an item's post (the issue was deleted or transferred).
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn remove(&self, kind: ItemKind, number: u64) -> Result<(), DiscordError> {
        let Some(item) = self.db.tracked_item(kind, number).await? else {
            return Ok(());
        };
        match ChannelId::new(item.thread_id).delete(&self.http).await {
            Err(e) if error_code(&e) != Some(UNKNOWN_CHANNEL) => return Err(e.into()),
            _ => {}
        }
        self.db.forget_tracked_item(kind, number).await?;
        info!(kind = kind.key(), number, "removed post");
        Ok(())
    }
}

async fn resolve_tags(
    http: &Http,
    channel_id: ChannelId,
    statuses: &[ItemStatus],
) -> Result<TagSet, DiscordError> {
    let channel = http
        .get_channel(channel_id)
        .await?
        .guild()
        .filter(|c| c.kind == ChannelType::Forum)
        .ok_or(DiscordError::NotAForum(channel_id))?;
    let available: Vec<(ForumTagId, String)> = channel
        .available_tags
        .iter()
        .map(|t| (t.id, t.name.clone()))
        .collect();
    let (tags, missing) = TagSet::match_names(&available, statuses);
    if !missing.is_empty() {
        warn!(
            forum = %channel.name,
            missing = ?missing,
            "forum is missing status tags; posts will be created without them"
        );
    }
    Ok(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked(status: ItemStatus, hash: &str) -> TrackedItem {
        TrackedItem {
            thread_id: 99,
            status,
            content_hash: hash.into(),
        }
    }

    #[test]
    fn plan_creates_open_items_and_skips_closed_history() {
        assert_eq!(
            SyncStep::plan(None, ItemStatus::Open, "h"),
            SyncStep::Create
        );
        assert_eq!(
            SyncStep::plan(None, ItemStatus::Draft, "h"),
            SyncStep::Create
        );
        assert_eq!(
            SyncStep::plan(None, ItemStatus::Merged, "h"),
            SyncStep::Skip
        );
        assert_eq!(
            SyncStep::plan(None, ItemStatus::NotPlanned, "h"),
            SyncStep::Skip
        );
    }

    #[test]
    fn plan_detects_changes() {
        let item = tracked(ItemStatus::Open, "h");
        assert_eq!(
            SyncStep::plan(Some(&item), ItemStatus::Open, "h"),
            SyncStep::Update(UpdatePlan {
                thread_id: 99,
                content_changed: false,
                status_changed: false,
            })
        );
        assert_eq!(
            SyncStep::plan(Some(&item), ItemStatus::Merged, "h2"),
            SyncStep::Update(UpdatePlan {
                thread_id: 99,
                content_changed: true,
                status_changed: true,
            })
        );
    }

    #[test]
    fn plan_updates_closed_posts_on_reopen() {
        let item = tracked(ItemStatus::Completed, "h");
        assert_eq!(
            SyncStep::plan(Some(&item), ItemStatus::Open, "h2"),
            SyncStep::Update(UpdatePlan {
                thread_id: 99,
                content_changed: true,
                status_changed: true,
            })
        );
    }

    #[test]
    fn tags_match_case_insensitively_and_report_missing() {
        let available = vec![
            (ForumTagId::new(1), "open".to_owned()),
            (ForumTagId::new(2), "CLOSED".to_owned()),
        ];
        let (tags, missing) = TagSet::match_names(&available, &ItemStatus::PULL_STATES);
        assert_eq!(tags.for_status(ItemStatus::Open), vec![ForumTagId::new(1)]);
        assert_eq!(
            tags.for_status(ItemStatus::Closed),
            vec![ForumTagId::new(2)]
        );
        assert_eq!(
            tags.for_status(ItemStatus::Merged),
            Vec::<ForumTagId>::new()
        );
        assert_eq!(missing, vec!["Draft", "Merged"]);
    }

    #[test]
    fn shared_tag_names_are_reported_once() {
        let (_, missing) = TagSet::match_names(&[], &[ItemStatus::Completed, ItemStatus::Closed]);
        assert_eq!(missing, vec!["Closed"]);
    }
}
