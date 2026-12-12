//! Release announcements: one message per release, with the newest release on
//! each track pinned.

use std::sync::Arc;

use poise::serenity_prelude::{
    ChannelId, CreateAllowedMentions, CreateMessage, EditMessage, Http, MessageId,
};
use tracing::{info, warn};

use super::{DiscordError, embeds::release_embed};
use crate::{
    db::{Db, TrackedRelease},
    github::model::Release,
    status::ReleaseTrack,
};

#[derive(Debug, Clone)]
pub struct Releases {
    http: Arc<Http>,
    db: Db,
    stable: ChannelId,
    nightly: ChannelId,
    nightly_prefix: String,
}

/// Newest non-draft release on each track, from a newest-first list.
#[must_use]
pub fn latest_per_track<'a>(
    releases: &'a [Release],
    nightly_prefix: &str,
) -> Vec<(ReleaseTrack, &'a Release)> {
    let mut out: Vec<(ReleaseTrack, &Release)> = Vec::new();
    for release in releases.iter().filter(|r| !r.draft) {
        let track = ReleaseTrack::of(release, nightly_prefix);
        match out.iter_mut().find(|(t, _)| *t == track) {
            Some((_, best)) if release.published_at > best.published_at => *best = release,
            Some(_) => {}
            None => out.push((track, release)),
        }
    }
    out
}

impl Releases {
    #[must_use]
    pub const fn new(
        http: Arc<Http>,
        db: Db,
        stable: ChannelId,
        nightly: ChannelId,
        nightly_prefix: String,
    ) -> Self {
        Self {
            http,
            db,
            stable,
            nightly,
            nightly_prefix,
        }
    }

    const fn channel(&self, track: ReleaseTrack) -> ChannelId {
        match track {
            ReleaseTrack::Stable => self.stable,
            ReleaseTrack::Nightly => self.nightly,
        }
    }

    /// Announces a newly published release and makes it the pinned one.
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn publish(&self, release: &Release) -> Result<(), DiscordError> {
        if release.draft {
            return Ok(());
        }
        if self.db.tracked_release(release.id).await?.is_some() {
            return self.edit(release).await;
        }
        let track = ReleaseTrack::of(release, &self.nightly_prefix);
        let channel = self.channel(track);
        let message = channel
            .send_message(
                &self.http,
                CreateMessage::new()
                    .embed(release_embed(release, track))
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
            .await?;
        let mut tracked = TrackedRelease {
            release_id: release.id,
            track,
            channel_id: channel.get(),
            message_id: message.id.get(),
            pinned: false,
        };
        self.db.save_release(tracked.clone()).await?;
        info!(tag = %release.tag_name, track = track.key(), "announced release");

        for previous in self.db.pinned_releases(track).await? {
            if let Err(e) = ChannelId::new(previous.channel_id)
                .unpin(&self.http, MessageId::new(previous.message_id))
                .await
            {
                warn!(error = %e, release = previous.release_id, "could not unpin previous release");
            }
            self.db
                .save_release(TrackedRelease {
                    pinned: false,
                    ..previous
                })
                .await?;
        }
        match channel.pin(&self.http, message.id).await {
            Ok(()) => {
                tracked.pinned = true;
                self.db.save_release(tracked).await?;
            }
            Err(e) => warn!(error = %e, tag = %release.tag_name, "could not pin release"),
        }
        Ok(())
    }

    /// Refreshes an announced release's message. Untracked releases are
    /// ignored: editing an old release should not announce it.
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn edit(&self, release: &Release) -> Result<(), DiscordError> {
        let Some(tracked) = self.db.tracked_release(release.id).await? else {
            return Ok(());
        };
        ChannelId::new(tracked.channel_id)
            .edit_message(
                &self.http,
                MessageId::new(tracked.message_id),
                EditMessage::new()
                    .embed(release_embed(release, tracked.track))
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
            .await?;
        Ok(())
    }

    /// Deletes a deleted release's announcement.
    ///
    /// # Errors
    ///
    /// Fails on database errors. A message that is already gone is fine.
    pub async fn remove(&self, release_id: u64) -> Result<(), DiscordError> {
        let Some(tracked) = self.db.tracked_release(release_id).await? else {
            return Ok(());
        };
        if let Err(e) = ChannelId::new(tracked.channel_id)
            .delete_message(&self.http, MessageId::new(tracked.message_id))
            .await
        {
            warn!(error = %e, release_id, "could not delete release message");
        }
        self.db.forget_release(release_id).await?;
        Ok(())
    }

    /// Announces the newest release on each track if it never was (the bot
    /// was down, or this is the first run).
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn reconcile(&self, recent: &[Release]) -> Result<(), DiscordError> {
        for (_, release) in latest_per_track(recent, &self.nightly_prefix) {
            if self.db.tracked_release(release.id).await?.is_none() {
                self.publish(release).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::event::fixtures;

    fn release(id: u64, tag: &str, prerelease: bool, published: &str) -> Release {
        let mut value = fixtures::release(id, tag, prerelease);
        value["published_at"] = published.into();
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn picks_newest_per_track_and_skips_drafts() {
        let mut draft = release(5, "v0.14.0", false, "2026-12-13T00:00:00Z");
        draft.draft = true;
        let releases = vec![
            draft,
            release(4, "nightly-20261212", true, "2026-12-12T06:26:00Z"),
            release(3, "nightly-20261210", true, "2026-12-10T17:23:04Z"),
            release(2, "v0.13.1", false, "2026-12-10T15:22:03Z"),
            release(1, "v0.13.0", false, "2026-11-20T00:00:00Z"),
        ];
        let latest = latest_per_track(&releases, "nightly-");
        let ids: Vec<(ReleaseTrack, u64)> = latest.iter().map(|(t, r)| (*t, r.id)).collect();
        assert_eq!(
            ids,
            vec![(ReleaseTrack::Nightly, 4), (ReleaseTrack::Stable, 2)]
        );
    }

    #[test]
    fn ordering_comes_from_publish_time_not_list_position() {
        let releases = vec![
            release(1, "v0.13.0", false, "2026-11-20T00:00:00Z"),
            release(2, "v0.13.1", false, "2026-12-10T15:22:03Z"),
        ];
        let latest = latest_per_track(&releases, "nightly-");
        assert_eq!(latest[0].1.id, 2);
    }
}
