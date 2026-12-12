//! Applying contribution roles to server members.

use std::{collections::BTreeSet, sync::Arc};

use poise::serenity_prelude::{
    ChannelId, CreateAllowedMentions, CreateMessage, GuildId, Http, RoleId, UserId,
};
use tracing::{info, warn};

use super::{DiscordError, UNKNOWN_MEMBER, error_code};
use crate::{
    config::Settings,
    db::{Db, Link},
    roles::{ContributionStats, RoleKind, RolePlan, Thresholds},
};

#[derive(Debug, Clone)]
pub struct Members {
    http: Arc<Http>,
    db: Db,
    guild: GuildId,
    roles: Vec<(RoleKind, RoleId)>,
    shoutouts: Option<ChannelId>,
    thresholds: Thresholds,
}

/// The roles configured on this server, in tier order.
#[must_use]
pub fn configured_roles(settings: &Settings) -> Vec<(RoleKind, RoleId)> {
    [
        (RoleKind::BugReporter, settings.role_bug_reporter_id),
        (RoleKind::BugHunter, settings.role_bug_hunter_id),
        (RoleKind::Contributor, settings.role_contributor_id),
        (RoleKind::Core, settings.role_core_id),
    ]
    .into_iter()
    .filter_map(|(kind, id)| id.map(|id| (kind, RoleId::from(id))))
    .collect()
}

/// The message sent privately when roles are granted.
#[must_use]
pub fn grant_dm(roles: &BTreeSet<RoleKind>) -> String {
    format!(
        "🎉 You've earned {} on the Freminal Discord. Thanks for helping make Freminal better!",
        role_list(roles)
    )
}

/// The public shoutout, for users who opted in.
#[must_use]
pub fn shoutout(user: UserId, roles: &BTreeSet<RoleKind>) -> String {
    format!("🎉 <@{user}> earned {}. Thank you!", role_list(roles))
}

fn role_list(roles: &BTreeSet<RoleKind>) -> String {
    let names: Vec<String> = roles
        .iter()
        .map(|r| format!("**{}**", r.display_name()))
        .collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => format!("the {one} role"),
        [rest @ .., last] => format!("the {} and {last} roles", rest.join(", ")),
    }
}

impl Members {
    #[must_use]
    pub fn new(http: Arc<Http>, db: Db, settings: &Settings) -> Self {
        Self {
            http,
            db,
            guild: GuildId::from(settings.discord_guild_id),
            roles: configured_roles(settings),
            shoutouts: settings.discord_shoutouts_channel_id.map(ChannelId::from),
            thresholds: Thresholds::from_settings(settings),
        }
    }

    #[must_use]
    pub const fn thresholds(&self) -> Thresholds {
        self.thresholds
    }

    #[must_use]
    pub fn enabled_roles(&self) -> Vec<RoleKind> {
        self.roles.iter().map(|(kind, _)| *kind).collect()
    }

    fn role_id(&self, kind: RoleKind) -> Option<RoleId> {
        self.roles
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, id)| *id)
    }

    /// The configured roles the member currently holds, or `None` if they are
    /// no longer in the server.
    async fn held(&self, user: UserId) -> Result<Option<BTreeSet<RoleKind>>, DiscordError> {
        let member = match self.http.get_member(self.guild, user).await {
            Ok(member) => member,
            Err(e) if error_code(&e) == Some(UNKNOWN_MEMBER) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        Ok(Some(
            self.roles
                .iter()
                .filter(|(_, id)| member.roles.contains(id))
                .map(|(kind, _)| *kind)
                .collect(),
        ))
    }

    /// Adds and removes roles so the member matches `stats`, then tells them
    /// about anything new.
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn apply(&self, link: &Link, stats: ContributionStats) -> Result<(), DiscordError> {
        let user = UserId::new(link.discord_user_id);
        let Some(held) = self.held(user).await? else {
            info!(user = %user, "linked user left the server; removing link");
            self.db.delete_link(link.discord_user_id).await?;
            return Ok(());
        };
        let enabled: BTreeSet<RoleKind> = self.enabled_roles().into_iter().collect();
        let earned: BTreeSet<RoleKind> = self
            .thresholds
            .earned(stats)
            .intersection(&enabled)
            .copied()
            .collect();
        let granted = self.db.granted_roles(link.discord_user_id).await?;
        let plan = RolePlan::compute(&earned, &granted, &held);
        if plan.is_empty() {
            return Ok(());
        }

        for &role in &plan.forget {
            self.db.forget_grant(link.discord_user_id, role).await?;
        }
        let mut added = BTreeSet::new();
        for &role in &plan.grant {
            let Some(id) = self.role_id(role) else {
                continue;
            };
            self.http
                .add_member_role(
                    self.guild,
                    user,
                    id,
                    Some("Earned through GitHub contributions"),
                )
                .await?;
            self.db.record_grant(link.discord_user_id, role).await?;
            added.insert(role);
        }
        for &role in &plan.revoke {
            let Some(id) = self.role_id(role) else {
                continue;
            };
            self.http
                .remove_member_role(self.guild, user, id, Some("No longer meets the threshold"))
                .await?;
            self.db.forget_grant(link.discord_user_id, role).await?;
        }
        info!(
            user = %user,
            github = %link.github_login,
            granted = ?plan.grant,
            revoked = ?plan.revoke,
            "updated roles"
        );
        if !added.is_empty() {
            self.announce(user, link.shoutouts, &added).await;
        }
        Ok(())
    }

    /// Best effort: a member with DMs closed, or a missing channel, should
    /// not fail the role update itself.
    async fn announce(&self, user: UserId, shoutouts: bool, roles: &BTreeSet<RoleKind>) {
        match user.create_dm_channel(&*self.http).await {
            Ok(dm) => {
                if let Err(e) = dm
                    .send_message(&self.http, CreateMessage::new().content(grant_dm(roles)))
                    .await
                {
                    warn!(error = %e, user = %user, "could not DM role grant");
                }
            }
            Err(e) => warn!(error = %e, user = %user, "could not open DM channel"),
        }
        if let (true, Some(channel)) = (shoutouts, self.shoutouts) {
            let message = CreateMessage::new()
                .content(shoutout(user, roles))
                .allowed_mentions(CreateAllowedMentions::new().users([user]));
            if let Err(e) = channel.send_message(&self.http, message).await {
                warn!(error = %e, "could not post shoutout");
            }
        }
    }

    /// Removes every role the bot granted to `discord_user_id` and forgets the
    /// grants. Used when a link is removed or moves to another user.
    ///
    /// # Errors
    ///
    /// Fails on Discord or database errors.
    pub async fn strip(&self, discord_user_id: u64) -> Result<(), DiscordError> {
        let user = UserId::new(discord_user_id);
        let granted = self.db.granted_roles(discord_user_id).await?;
        if let Some(held) = self.held(user).await? {
            for role in granted.intersection(&held) {
                let Some(id) = self.role_id(*role) else {
                    continue;
                };
                self.http
                    .remove_member_role(self.guild, user, id, Some("GitHub account unlinked"))
                    .await?;
            }
        }
        for role in granted {
            self.db.forget_grant(discord_user_id, role).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(roles: &[RoleKind]) -> BTreeSet<RoleKind> {
        roles.iter().copied().collect()
    }

    #[test]
    fn role_lists_read_naturally() {
        assert_eq!(
            grant_dm(&set(&[RoleKind::Contributor])),
            "🎉 You've earned the **Contributor** role on the Freminal Discord. Thanks for helping make Freminal better!"
        );
        assert_eq!(
            shoutout(
                UserId::new(5),
                &set(&[
                    RoleKind::BugReporter,
                    RoleKind::BugHunter,
                    RoleKind::Contributor
                ])
            ),
            "🎉 <@5> earned the **Bug Reporter**, **Bug Hunter** and **Contributor** roles. Thank you!"
        );
    }
}
