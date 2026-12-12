//! Applies [`crate::layout`] to the server.

use std::{collections::BTreeMap, sync::Arc};

use poise::serenity_prelude::{
    ChannelId, ChannelType, CreateChannel, EditChannel, GuildId, Http, LightMethod,
    PermissionOverwrite, PermissionOverwriteType, Permissions, Request, RoleId, Route, UserId,
};
use serde::Deserialize;
use tokio::sync::Mutex;
use tracing::{info, warn};

use super::DiscordError;
use crate::layout::{
    ChannelKind, Drift, Existing, Layout, Overwrites, Purpose, RoleDirectory, Target,
    channel_drift, effective_permissions, has_bot_manage, match_layout, merge_overwrites,
    overwrite_drift, permission_names, unreachable,
};

/// What a layout run should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Startup: create anything missing, report drift without fixing it.
    Ensure,
    /// Report only; change nothing.
    Check,
    /// Create anything missing and fix all drift.
    Apply,
}

/// The channels the bot itself uses, by purpose.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpecialChannels {
    pub welcome: Option<ChannelId>,
    pub bot_commands: Option<ChannelId>,
    pub status: Option<ChannelId>,
    pub log: Option<ChannelId>,
}

impl SpecialChannels {
    const fn set(&mut self, purpose: Purpose, id: ChannelId) {
        match purpose {
            Purpose::Welcome => self.welcome = Some(id),
            Purpose::BotCommands => self.bot_commands = Some(id),
            Purpose::Status => self.status = Some(id),
            Purpose::Log => self.log = Some(id),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub created: Vec<String>,
    pub fixed: Vec<String>,
    /// Channel label and what differs, for drift left in place.
    pub drift: Vec<(String, Vec<String>)>,
    /// Entries that do not exist yet (check mode only).
    pub missing: Vec<String>,
    pub errors: Vec<String>,
    /// Permissions the bot's role lacks but the layout needs.
    pub missing_permissions: Option<String>,
    pub channels: SpecialChannels,
}

impl Report {
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.drift.is_empty()
            && self.missing.is_empty()
            && self.errors.is_empty()
            && self.missing_permissions.is_none()
    }

    /// A Discord-ready summary.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut lines = Vec::new();
        if let Some(missing) = &self.missing_permissions {
            lines.push(format!(
                "⚠️ The bot's role is missing permissions the layout needs: {missing}. \
                 Add them to the role in Server Settings → Roles."
            ));
        }
        let mut section = |title: &str, items: &[String]| {
            if !items.is_empty() {
                lines.push(format!("**{title}:** {}", items.join(", ")));
            }
        };
        section("Created", &self.created);
        section("Fixed", &self.fixed);
        section("Missing", &self.missing);
        for (label, drift) in &self.drift {
            lines.push(format!("**{label}** differs:\n• {}", drift.join("\n• ")));
        }
        for error in &self.errors {
            lines.push(format!("❌ {error}"));
        }
        if lines.is_empty() {
            "✅ The server matches the layout.".to_owned()
        } else {
            lines.join("\n")
        }
    }
}

// Channels and roles are read as raw JSON rather than through serenity's
// models: serenity 0.12 drops permission bits newer than itself (Pin
// Messages, Bypass Slowmode), and writing back an overwrite without them
// changes bits the bot may not hold, which Discord rejects.

#[derive(Debug, Deserialize)]
struct RawOverwrite {
    id: String,
    #[serde(rename = "type")]
    kind: u8,
    allow: String,
    deny: String,
}

#[derive(Debug, Deserialize)]
struct RawChannel {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: u8,
    parent_id: Option<String>,
    topic: Option<String>,
    #[serde(default)]
    permission_overwrites: Vec<RawOverwrite>,
}

#[derive(Debug, Deserialize)]
struct RawRoleTags {
    bot_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawRole {
    id: String,
    name: String,
    permissions: String,
    tags: Option<RawRoleTags>,
}

fn number(s: &str) -> Option<u64> {
    s.parse().ok()
}

/// Discord channel types: 0 text, 4 category, 15 forum.
fn to_existing(channel: &RawChannel) -> Option<Existing> {
    let overwrites = channel
        .permission_overwrites
        .iter()
        .filter_map(|o| {
            let id = number(&o.id)?;
            let target = match o.kind {
                0 => Target::Role(id),
                1 => Target::Member(id),
                _ => return None,
            };
            Some((target, (number(&o.allow)?, number(&o.deny)?)))
        })
        .collect();
    Some(Existing {
        id: number(&channel.id)?,
        name: channel.name.clone(),
        kind: match channel.kind {
            0 => Some(ChannelKind::Text),
            15 => Some(ChannelKind::Forum),
            _ => None,
        },
        is_category: channel.kind == 4,
        parent: channel.parent_id.as_deref().and_then(number),
        topic: channel.topic.clone(),
        overwrites,
    })
}

fn to_serenity(overwrites: &Overwrites) -> Vec<PermissionOverwrite> {
    overwrites
        .iter()
        .map(|(target, (allow, deny))| PermissionOverwrite {
            // from_bits_retain keeps permissions newer than serenity.
            allow: Permissions::from_bits_retain(*allow),
            deny: Permissions::from_bits_retain(*deny),
            kind: match target {
                Target::Role(id) => PermissionOverwriteType::Role(RoleId::new(*id)),
                Target::Member(id) => PermissionOverwriteType::Member(UserId::new(*id)),
            },
        })
        .collect()
}

const fn channel_type(kind: ChannelKind) -> ChannelType {
    match kind {
        ChannelKind::Text => ChannelType::Text,
        ChannelKind::Forum => ChannelType::Forum,
    }
}

/// Human description of one drift item.
fn describe(drift: &Drift, names: &BTreeMap<u64, String>) -> String {
    let target_name = |t: &Target| match t {
        Target::Role(id) => names
            .get(id)
            .map_or_else(|| format!("role {id}"), |n| format!("role {n}")),
        Target::Member(id) => format!("member <@{id}>"),
    };
    match drift {
        Drift::Name { have } => format!("named #{have}"),
        Drift::Topic { have } => format!("topic is {:?}", have.as_deref().unwrap_or("")),
        Drift::Parent => "in the wrong category".to_owned(),
        Drift::Overwrite { target, have, want } => match (have, want) {
            (None, Some(_)) => format!("no overwrite for {}", target_name(target)),
            (Some(_), None) => format!("extra overwrite for {}", target_name(target)),
            (Some((ha, hd)), Some((wa, wd))) => {
                let mut parts = Vec::new();
                let (ha, hd, wa, wd) = (*ha, *hd, *wa, *wd);
                if wa & !ha != 0 {
                    parts.push(format!("should allow {}", permission_names(wa & !ha)));
                }
                if ha & !wa != 0 {
                    parts.push(format!("should not allow {}", permission_names(ha & !wa)));
                }
                if wd & !hd != 0 {
                    parts.push(format!("should deny {}", permission_names(wd & !hd)));
                }
                if hd & !wd != 0 {
                    parts.push(format!("should not deny {}", permission_names(hd & !wd)));
                }
                format!("{}: {}", target_name(target), parts.join("; "))
            }
            (None, None) => String::new(),
        },
    }
}

/// What a run learned about the server before changing anything.
#[derive(Debug)]
struct Inspection {
    directory: RoleDirectory,
    /// Role ID -> name, for messages.
    names: BTreeMap<u64, String>,
    existing: Vec<Existing>,
    missing_permissions: Option<String>,
    /// The bot's server-wide permissions, its roles, and its user ID, for
    /// working out what it may do inside a category.
    bot_base: u64,
    bot_roles: Vec<u64>,
    bot_user: u64,
}

/// One layout run's shared inputs.
#[derive(Debug)]
struct Pass<'a> {
    mode: Mode,
    inspection: &'a Inspection,
    by_id: BTreeMap<u64, &'a Existing>,
    matches: crate::layout::Matches,
}

impl Pass<'_> {
    const fn is_admin(&self) -> bool {
        self.inspection.bot_base & Permissions::ADMINISTRATOR.bits() != 0
    }

    /// The permission bits the bot may write in one channel's (or
    /// category's) overwrites, given the overwrites it has now. Discord
    /// rejects any change to a bit the bot lacks server-wide, and to Manage
    /// Permissions unless the bot's role already has it allowed there.
    fn manageable(&self, have: &Overwrites) -> u64 {
        if self.is_admin() {
            return u64::MAX;
        }
        let base = self.inspection.bot_base;
        if has_bot_manage(have, self.inspection.directory.bot) {
            base
        } else {
            base & !Permissions::MANAGE_ROLES.bits()
        }
    }

    /// Writable overwrites for `want`, reporting what cannot be written.
    fn plan(
        &self,
        report: &mut Report,
        label: &str,
        have: &Overwrites,
        want: &Overwrites,
    ) -> Overwrites {
        let merged = merge_overwrites(have, want, self.manageable(have));
        for (target, bits) in unreachable(want, &merged) {
            let who = match target {
                Target::Role(id) => self
                    .inspection
                    .names
                    .get(&id)
                    .map_or_else(|| format!("role {id}"), |n| format!("role {n}")),
                Target::Member(id) => format!("member <@{id}>"),
            };
            let reason = if bits & Permissions::MANAGE_ROLES.bits() != 0 {
                "Discord lets only a person grant Manage Permissions, or the bot where its role already has it allowed"
            } else {
                "the bot's role does not have them"
            };
            report.errors.push(format!(
                "{label}: cannot set {} for {who} ({reason}); set it by hand or give the bot's role the permission",
                permission_names(bits)
            ));
        }
        merged
    }
}

#[derive(Debug)]
pub struct ServerLayout {
    http: Arc<Http>,
    guild: GuildId,
    layout: Layout,
    role_keys: BTreeMap<&'static str, u64>,
    /// Layout runs must not overlap: two would both create a missing channel.
    running: Mutex<()>,
}

impl ServerLayout {
    #[must_use]
    pub fn new(
        http: Arc<Http>,
        guild: GuildId,
        layout: Layout,
        role_keys: BTreeMap<&'static str, u64>,
    ) -> Self {
        Self {
            http,
            guild,
            layout,
            role_keys,
            running: Mutex::new(()),
        }
    }

    #[must_use]
    pub const fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Reads the server's roles, channels and the bot's own permissions.
    async fn inspect(&self) -> Result<Inspection, DiscordError> {
        let http = &*self.http;
        let roles: Vec<RawRole> = http
            .fire(Request::new(
                Route::GuildRoles {
                    guild_id: self.guild,
                },
                LightMethod::Get,
            ))
            .await?;
        let channels: Vec<RawChannel> = http
            .fire(Request::new(
                Route::GuildChannels {
                    guild_id: self.guild,
                },
                LightMethod::Get,
            ))
            .await?;
        let me = http.get_current_user().await?;
        let member = http.get_member(self.guild, me.id).await?;
        let everyone = self.guild.get();
        let bot_roles: Vec<u64> = member.roles.iter().map(|r| r.get()).collect();
        let roles: Vec<(u64, &RawRole)> = roles
            .iter()
            .filter_map(|r| Some((number(&r.id)?, r)))
            .collect();
        let bot_base = roles
            .iter()
            .filter(|(id, _)| *id == everyone || bot_roles.contains(id))
            .fold(0, |acc, (_, r)| acc | number(&r.permissions).unwrap_or(0));
        let missing_permissions = (bot_base & Permissions::ADMINISTRATOR.bits() == 0)
            .then(|| {
                let needed = self.layout.referenced_permissions()
                    | (Permissions::MANAGE_CHANNELS | Permissions::MANAGE_ROLES).bits();
                needed & !bot_base
            })
            .filter(|missing| *missing != 0)
            .map(permission_names);
        let me_id = me.id.get().to_string();
        let directory = RoleDirectory {
            everyone,
            bot: roles
                .iter()
                .find(|(_, r)| {
                    r.tags.as_ref().and_then(|t| t.bot_id.as_deref()) == Some(me_id.as_str())
                })
                .map(|(id, _)| *id),
            keys: self.role_keys.clone(),
            names: roles.iter().map(|(id, r)| (r.name.clone(), *id)).collect(),
        };
        let names = roles.iter().map(|(id, r)| (*id, r.name.clone())).collect();
        let existing = channels.iter().filter_map(to_existing).collect();
        Ok(Inspection {
            directory,
            names,
            existing,
            missing_permissions,
            bot_base,
            bot_roles,
            bot_user: me.id.get(),
        })
    }

    /// Compares the server with the layout and, depending on `mode`, creates
    /// and fixes channels. Problems with single channels are collected in the
    /// report rather than aborting the run.
    ///
    /// # Errors
    ///
    /// Fails only when the server's roles or channels cannot be read.
    pub async fn run(&self, mode: Mode) -> Result<Report, DiscordError> {
        let _guard = self.running.lock().await;
        let inspection = self.inspect().await?;
        let mut report = Report {
            missing_permissions: inspection.missing_permissions.clone(),
            ..Report::default()
        };
        let pass = Pass {
            mode,
            by_id: inspection.existing.iter().map(|e| (e.id, e)).collect(),
            matches: match_layout(&self.layout, &inspection.existing),
            inspection: &inspection,
        };
        for (ci, category) in self.layout.categories.iter().enumerate() {
            let parent = self.sync_category(&pass, &mut report, ci).await;
            for hi in 0..category.channels.len() {
                self.sync_channel(&pass, &mut report, (ci, hi), parent)
                    .await;
            }
        }
        if !report.drift.is_empty() {
            warn!(
                channels = report.drift.len(),
                "server differs from the layout; /layout apply fixes it"
            );
        }
        Ok(report)
    }

    /// Finds or creates category `ci` and checks its own overwrites if they
    /// are managed. Returns its ID when it exists.
    async fn sync_category(
        &self,
        pass: &Pass<'_>,
        report: &mut Report,
        ci: usize,
    ) -> Option<ChannelId> {
        let category = &self.layout.categories[ci];
        let want = match category
            .permissions
            .as_deref()
            .map(|p| pass.inspection.directory.overwrites(p))
            .transpose()
        {
            Ok(want) => want,
            Err(e) => {
                report
                    .errors
                    .push(format!("category {}: {e}", category.name));
                None
            }
        };
        let label = format!("category {}", category.name);
        if let Some(&id) = pass.matches.categories.get(&ci) {
            let editable = self.check_category_permissions(pass, report, ci, want.as_ref(), id);
            if editable && let (Some(want), Some(have)) = (&want, pass.by_id.get(&id)) {
                let want = &pass.plan(report, &label, &have.overwrites, want);
                let drift = overwrite_drift(&have.overwrites, want);
                if !drift.is_empty() {
                    let described = drift
                        .iter()
                        .map(|d| describe(d, &pass.inspection.names))
                        .collect();
                    let edit = EditChannel::new().permissions(to_serenity(want));
                    self.settle(
                        pass.mode,
                        report,
                        label,
                        ChannelId::new(id),
                        edit,
                        described,
                    )
                    .await;
                }
            }
            return Some(ChannelId::new(id));
        }
        if pass.mode == Mode::Check {
            report.missing.push(label);
            return None;
        }
        let mut builder = CreateChannel::new(category.name.clone()).kind(ChannelType::Category);
        if let Some(want) = &want {
            let want = pass.plan(report, &label, &Overwrites::new(), want);
            builder = builder.permissions(to_serenity(&want));
        }
        if ci == 0 {
            builder = builder.position(0);
        }
        match self.guild.create_channel(&*self.http, builder).await {
            Ok(created) => {
                info!(category = %category.name, "created category");
                report.created.push(label);
                Some(created.id)
            }
            Err(e) => {
                report.errors.push(format!("creating {label}: {e}"));
                None
            }
        }
    }

    /// Discord lets the bot set a permission on a channel only if the bot
    /// holds it in the channel's category too. Reports what is missing there,
    /// judged by the category's overwrites as they will be after an apply.
    /// Returns `false` when the bot cannot edit the category at all.
    fn check_category_permissions(
        &self,
        pass: &Pass<'_>,
        report: &mut Report,
        ci: usize,
        want: Option<&Overwrites>,
        id: u64,
    ) -> bool {
        let category = &self.layout.categories[ci];
        let inspection = pass.inspection;
        let bot_in = |overwrites: &Overwrites| {
            effective_permissions(
                inspection.bot_base,
                overwrites,
                inspection.directory.everyone,
                &inspection.bot_roles,
                inspection.bot_user,
            )
        };
        // Editing the category at all needs these in it, as it is now. No
        // layout run can grant them: that would itself be such an edit.
        let to_edit =
            (Permissions::VIEW_CHANNEL | Permissions::MANAGE_CHANNELS | Permissions::MANAGE_ROLES)
                .bits();
        if let Some(existing) = pass.by_id.get(&id) {
            let missing = to_edit & !bot_in(&existing.overwrites);
            if missing != 0 {
                report.errors.push(format!(
                    "category {}: the bot cannot edit it or its channels' permissions, because it \
                     lacks {} there. Fix once by hand: Edit Category → Permissions → add the bot's \
                     role and allow View Channels, Manage Channels and Manage Permissions (the channel-settings \
                     name for Manage Roles); then run /layout apply again.",
                    category.name,
                    permission_names(missing)
                ));
                return false;
            }
        }
        let Some(overwrites) = want.or_else(|| pass.by_id.get(&id).map(|e| &e.overwrites)) else {
            return true;
        };
        let effective = bot_in(overwrites);
        // Bits the bot lacks server-wide are reported once, as role
        // permissions; here only what this category itself withholds.
        let needed = category.channel_permissions() | Permissions::MANAGE_ROLES.bits();
        let missing = needed & !effective & inspection.bot_base;
        if missing != 0 {
            report.errors.push(format!(
                "category {}: the bot lacks {} inside this category, so it cannot set them on its \
                 channels. Give @bot an allow for them in the category's permissions.",
                category.name,
                permission_names(missing)
            ));
        }
        true
    }

    /// Finds or creates one channel and checks it against its spec.
    async fn sync_channel(
        &self,
        pass: &Pass<'_>,
        report: &mut Report,
        (ci, hi): (usize, usize),
        parent: Option<ChannelId>,
    ) {
        let channel = &self.layout.categories[ci].channels[hi];
        let label = format!("#{}", channel.name);
        let want = match pass.inspection.directory.overwrites(&channel.permissions) {
            Ok(want) => want,
            Err(e) => {
                report.errors.push(format!("{label}: {e}"));
                return;
            }
        };
        let id = if let Some(have) = pass
            .matches
            .channels
            .get(&(ci, hi))
            .and_then(|id| pass.by_id.get(id))
        {
            let full = pass.plan(report, &label, &have.overwrites, &want);
            let drift = channel_drift(channel, &full, parent.map(ChannelId::get), have);
            let want = full;
            if !drift.is_empty() {
                let mut edit = EditChannel::new()
                    .name(channel.name.clone())
                    .permissions(to_serenity(&want));
                if let Some(parent) = parent {
                    edit = edit.category(parent);
                }
                if let Some(topic) = &channel.topic {
                    edit = edit.topic(topic.clone());
                }
                let described = drift
                    .iter()
                    .map(|d| describe(d, &pass.inspection.names))
                    .collect();
                self.settle(
                    pass.mode,
                    report,
                    label,
                    ChannelId::new(have.id),
                    edit,
                    described,
                )
                .await;
            }
            Some(ChannelId::new(have.id))
        } else if pass.mode == Mode::Check {
            report.missing.push(label);
            None
        } else {
            let want = pass.plan(report, &label, &Overwrites::new(), &want);
            let mut builder = CreateChannel::new(channel.name.clone())
                .kind(channel_type(channel.kind))
                .permissions(to_serenity(&want));
            if let Some(parent) = parent {
                builder = builder.category(parent);
            }
            if let Some(topic) = &channel.topic {
                builder = builder.topic(topic.clone());
            }
            match self.guild.create_channel(&*self.http, builder).await {
                Ok(created) => {
                    info!(channel = %channel.name, "created channel");
                    report.created.push(label);
                    Some(created.id)
                }
                Err(e) => {
                    report.errors.push(format!("creating {label}: {e}"));
                    None
                }
            }
        };
        if let (Some(purpose), Some(id)) = (channel.purpose, id) {
            report.channels.set(purpose, id);
        }
    }

    /// Fixes drift in apply mode, otherwise records it.
    async fn settle(
        &self,
        mode: Mode,
        report: &mut Report,
        label: String,
        id: ChannelId,
        edit: EditChannel<'_>,
        drift: Vec<String>,
    ) {
        if mode != Mode::Apply {
            report.drift.push((label, drift));
            return;
        }
        match id.edit(&*self.http, edit).await {
            Ok(_) => {
                info!(channel = %label, "fixed layout drift");
                report.fixed.push(label);
            }
            Err(e) => report.errors.push(format!("fixing {label}: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_channels_keep_every_permission_bit() {
        let raw: Vec<RawChannel> = serde_json::from_str(
            r#"[
              {"id": "10", "name": "releases", "type": 0, "parent_id": "4", "topic": null,
               "permission_overwrites": [
                 {"id": "1", "type": 0, "allow": "1024", "deny": "6755399441055744"},
                 {"id": "7", "type": 1, "allow": "0", "deny": "1024"}
               ]},
              {"id": "4", "name": "GitHub", "type": 4, "parent_id": null},
              {"id": "11", "name": "issues", "type": 15, "parent_id": "4", "topic": "t"},
              {"id": "12", "name": "voice", "type": 2}
            ]"#,
        )
        .unwrap();
        let existing: Vec<Existing> = raw.iter().filter_map(to_existing).collect();
        // 6755399441055744 = PIN_MESSAGES | BYPASS_SLOWMODE, both unknown to serenity.
        assert_eq!(
            existing[0].overwrites.get(&Target::Role(1)),
            Some(&(1024, (1 << 51) | (1 << 52)))
        );
        assert_eq!(
            existing[0].overwrites.get(&Target::Member(7)),
            Some(&(0, 1024))
        );
        assert_eq!(existing[0].kind, Some(ChannelKind::Text));
        assert_eq!(existing[0].parent, Some(4));
        assert!(existing[1].is_category);
        assert_eq!(existing[2].kind, Some(ChannelKind::Forum));
        assert_eq!(existing[3].kind, None);
    }

    #[test]
    fn report_summaries() {
        assert_eq!(
            Report::default().summary(),
            "✅ The server matches the layout."
        );
        let report = Report {
            created: vec!["#welcome".into()],
            drift: vec![(
                "#issues".into(),
                vec!["role @everyone: should deny Send Messages".into()],
            )],
            missing_permissions: Some("Manage Channels".into()),
            ..Report::default()
        };
        let summary = report.summary();
        assert!(summary.contains("missing permissions the layout needs: Manage Channels"));
        assert!(summary.contains("**Created:** #welcome"));
        assert!(
            summary.contains("**#issues** differs:\n• role @everyone: should deny Send Messages")
        );
        assert!(!report.is_clean());
    }

    #[test]
    fn drift_descriptions() {
        let names: BTreeMap<u64, String> = std::iter::once((1, "@everyone".to_owned())).collect();
        let view = Permissions::VIEW_CHANNEL.bits();
        let send = Permissions::SEND_MESSAGES.bits();
        let d = Drift::Overwrite {
            target: Target::Role(1),
            have: Some((view | send, 0)),
            want: Some((view, send)),
        };
        assert_eq!(
            describe(&d, &names),
            "role @everyone: should not allow Send Messages; should deny Send Messages"
        );
        let extra = Drift::Overwrite {
            target: Target::Member(9),
            have: Some((view, 0)),
            want: None,
        };
        assert_eq!(describe(&extra, &names), "extra overwrite for member <@9>");
        assert_eq!(describe(&Drift::Parent, &names), "in the wrong category");
    }

    #[test]
    fn overwrites_round_trip_into_serenity_with_newer_bits() {
        let want: Overwrites = std::iter::once((Target::Role(5), (1 << 51, 0))).collect();
        let converted = to_serenity(&want);
        assert_eq!(converted[0].allow.bits(), 1 << 51);
        assert_eq!(
            converted[0].kind,
            PermissionOverwriteType::Role(RoleId::new(5))
        );
    }
}
