//! The server layout the bot manages: categories, channels and their complete
//! permission overwrites, read from a TOML file.
//!
//! This module is pure. It parses and validates the file, matches it against
//! the server's existing channels, and works out what differs. The Discord
//! side lives in `discord::server_layout`.

use std::collections::{BTreeMap, BTreeSet};

use poise::serenity_prelude::Permissions;
use serde::Deserialize;

/// The layout shipped with the bot; `LAYOUT_FILE` replaces it.
pub const DEFAULT_LAYOUT: &str = include_str!("../layout.toml");

/// Permissions newer than serenity 0.12, by Discord's name. serenity drops
/// these bits when it reads permissions from Discord, so they can be set but
/// not compared (see [`comparable`]).
const EXTRA_PERMISSIONS: &[(&str, u64)] =
    &[("PIN_MESSAGES", 1 << 51), ("BYPASS_SLOWMODE", 1 << 52)];

/// The bits serenity can read back from Discord. Drift checks only look at
/// these, or every overwrite carrying a newer permission would look drifted.
#[must_use]
pub const fn comparable(bits: u64) -> u64 {
    bits & Permissions::all().bits()
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum LayoutError {
    #[error("layout file is not valid TOML: {0}")]
    Syntax(String),
    #[error("unknown permission {name:?} in {place}")]
    UnknownPermission { name: String, place: String },
    #[error("{place} both allows and denies {permissions}")]
    Contradiction { place: String, permissions: String },
    #[error("{place} lists role {role:?} twice")]
    DuplicateRole { place: String, role: String },
    #[error("channel {0:?} appears twice")]
    DuplicateChannel(String),
    #[error("category {0:?} appears twice")]
    DuplicateCategory(String),
    #[error("more than one channel has purpose {0:?}")]
    DuplicatePurpose(&'static str),
    #[error(
        "role {0:?} is neither @everyone, @bot, a configured role key, nor a role on the server"
    )]
    UnknownRole(String),
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    #[default]
    Text,
    Forum,
}

/// A channel the bot itself uses.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// Bot welcomes for new members.
    Welcome,
    /// Where members run commands; holds the pinned help message.
    BotCommands,
    /// The bot's live status message, alone so it stays in view.
    Status,
    /// The bot's event notes: starts, applies, failures.
    Log,
}

impl Purpose {
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Welcome => "welcome",
            Self::BotCommands => "bot_commands",
            Self::Status => "status",
            Self::Log => "log",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLayout {
    welcome_message: Option<String>,
    #[serde(default, rename = "category")]
    categories: Vec<RawCategory>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCategory {
    name: String,
    /// Absent: the category's own overwrites are not managed.
    permissions: Option<Vec<RawOverwrite>>,
    #[serde(default, rename = "channel")]
    channels: Vec<RawChannel>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChannel {
    name: String,
    #[serde(default)]
    kind: ChannelKind,
    /// Absent: the topic is not managed.
    topic: Option<String>,
    purpose: Option<Purpose>,
    #[serde(default)]
    renamed_from: Vec<String>,
    /// The complete overwrite list. Empty means none.
    #[serde(default)]
    permissions: Vec<RawOverwrite>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOverwrite {
    role: String,
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
}

/// Who an overwrite applies to, before roles are looked up.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RoleRef {
    Everyone,
    /// The bot's own managed role.
    Bot,
    /// A configured role key (`contributor`, `admin`, ...) or a role name.
    Named(String),
}

impl RoleRef {
    fn parse(s: &str) -> Self {
        match s {
            "@everyone" => Self::Everyone,
            "@bot" => Self::Bot,
            other => Self::Named(other.to_owned()),
        }
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Everyone => "@everyone".to_owned(),
            Self::Bot => "@bot".to_owned(),
            Self::Named(name) => name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverwriteSpec {
    pub role: RoleRef,
    pub allow: u64,
    pub deny: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSpec {
    pub name: String,
    pub kind: ChannelKind,
    pub topic: Option<String>,
    pub purpose: Option<Purpose>,
    pub renamed_from: Vec<String>,
    pub permissions: Vec<OverwriteSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategorySpec {
    pub name: String,
    pub permissions: Option<Vec<OverwriteSpec>>,
    pub channels: Vec<ChannelSpec>,
}

/// A validated layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub welcome_message: Option<String>,
    pub categories: Vec<CategorySpec>,
}

fn permission_bits(name: &str) -> Option<u64> {
    Permissions::from_name(name).map(|p| p.bits()).or_else(|| {
        EXTRA_PERMISSIONS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, bits)| *bits)
    })
}

/// Human-readable permission names for messages.
#[must_use]
pub fn permission_names(bits: u64) -> String {
    let mut names: Vec<String> = Permissions::from_bits_truncate(bits)
        .get_permission_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    for (name, extra) in EXTRA_PERMISSIONS {
        if bits & extra != 0 {
            names.push((*name).to_owned());
        }
    }
    if names.is_empty() {
        "nothing".to_owned()
    } else {
        names.join(", ")
    }
}

fn parse_overwrites(
    raw: Vec<RawOverwrite>,
    place: &str,
) -> Result<Vec<OverwriteSpec>, LayoutError> {
    let mut seen = BTreeSet::new();
    raw.into_iter()
        .map(|o| {
            if !seen.insert(o.role.clone()) {
                return Err(LayoutError::DuplicateRole {
                    place: place.to_owned(),
                    role: o.role,
                });
            }
            let bits = |names: &[String]| -> Result<u64, LayoutError> {
                names.iter().try_fold(0u64, |acc, name| {
                    permission_bits(name).map(|b| acc | b).ok_or_else(|| {
                        LayoutError::UnknownPermission {
                            name: name.clone(),
                            place: place.to_owned(),
                        }
                    })
                })
            };
            let allow = bits(&o.allow)?;
            let deny = bits(&o.deny)?;
            if allow & deny != 0 {
                return Err(LayoutError::Contradiction {
                    place: place.to_owned(),
                    permissions: permission_names(allow & deny),
                });
            }
            Ok(OverwriteSpec {
                role: RoleRef::parse(&o.role),
                allow,
                deny,
            })
        })
        .collect()
}

impl Layout {
    /// Parses and validates a layout file.
    ///
    /// # Errors
    ///
    /// Fails on invalid TOML, unknown permissions, contradictions, and
    /// duplicate categories, channels, roles or purposes.
    pub fn parse(text: &str) -> Result<Self, LayoutError> {
        let raw: RawLayout =
            toml::from_str(text).map_err(|e| LayoutError::Syntax(e.to_string()))?;
        let mut category_names = BTreeSet::new();
        let mut channel_names = BTreeSet::new();
        let mut purposes = BTreeSet::new();
        let mut categories = Vec::new();
        for category in raw.categories {
            if !category_names.insert(category.name.to_lowercase()) {
                return Err(LayoutError::DuplicateCategory(category.name));
            }
            let permissions = category
                .permissions
                .map(|p| parse_overwrites(p, &format!("category {:?}", category.name)))
                .transpose()?;
            let mut channels = Vec::new();
            for channel in category.channels {
                if !channel_names.insert(channel.name.to_lowercase()) {
                    return Err(LayoutError::DuplicateChannel(channel.name));
                }
                if let Some(purpose) = channel.purpose
                    && !purposes.insert(purpose)
                {
                    return Err(LayoutError::DuplicatePurpose(purpose.key()));
                }
                let place = format!("channel {:?}", channel.name);
                channels.push(ChannelSpec {
                    permissions: parse_overwrites(channel.permissions, &place)?,
                    name: channel.name,
                    kind: channel.kind,
                    topic: channel.topic,
                    purpose: channel.purpose,
                    renamed_from: channel.renamed_from,
                });
            }
            categories.push(CategorySpec {
                name: category.name,
                permissions,
                channels,
            });
        }
        Ok(Self {
            welcome_message: raw.welcome_message,
            categories,
        })
    }

    /// Every permission bit the layout grants or denies. Discord only lets a
    /// bot set overwrites for permissions it holds itself.
    #[must_use]
    pub fn referenced_permissions(&self) -> u64 {
        let overwrites = self.categories.iter().flat_map(|c| {
            c.permissions
                .iter()
                .flatten()
                .chain(c.channels.iter().flat_map(|ch| ch.permissions.iter()))
        });
        overwrites.fold(0, |acc, o| acc | o.allow | o.deny)
    }
}

/// Fills `$user` and `$bot_commands` in the welcome template.
#[must_use]
pub fn render_welcome(template: &str, user_id: u64, bot_commands: Option<u64>) -> String {
    let commands = bot_commands.map_or_else(
        || "the bot commands channel".to_owned(),
        |id| format!("<#{id}>"),
    );
    template
        .replace("$user", &format!("<@{user_id}>"))
        .replace("$bot_commands", &commands)
}

// ── Matching against the server ──────────────────────────────────────────

/// Who an existing overwrite applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    Role(u64),
    Member(u64),
}

/// `(allow, deny)` per target.
pub type Overwrites = BTreeMap<Target, (u64, u64)>;

/// Roles the layout can refer to.
#[derive(Debug, Clone, Default)]
pub struct RoleDirectory {
    /// The `@everyone` role, whose ID is the guild ID.
    pub everyone: u64,
    pub bot: Option<u64>,
    /// Configured role keys (`contributor`, `admin`, ...).
    pub keys: BTreeMap<&'static str, u64>,
    /// Every role on the server, by name.
    pub names: Vec<(String, u64)>,
}

impl RoleDirectory {
    /// # Errors
    ///
    /// Fails when the reference matches nothing.
    pub fn resolve(&self, role: &RoleRef) -> Result<u64, LayoutError> {
        match role {
            RoleRef::Everyone => Ok(self.everyone),
            RoleRef::Bot => self
                .bot
                .ok_or_else(|| LayoutError::UnknownRole(role.label())),
            RoleRef::Named(name) => self
                .keys
                .get(name.as_str())
                .copied()
                .or_else(|| {
                    self.names
                        .iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case(name))
                        .map(|(_, id)| *id)
                })
                .ok_or_else(|| LayoutError::UnknownRole(name.clone())),
        }
    }

    /// # Errors
    ///
    /// Fails when any role cannot be resolved.
    pub fn overwrites(&self, specs: &[OverwriteSpec]) -> Result<Overwrites, LayoutError> {
        specs
            .iter()
            .map(|o| Ok((Target::Role(self.resolve(&o.role)?), (o.allow, o.deny))))
            .collect()
    }
}

/// An existing channel or category, reduced to what the layout manages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Existing {
    pub id: u64,
    pub name: String,
    /// `None` for categories and channel types the layout does not manage.
    pub kind: Option<ChannelKind>,
    pub is_category: bool,
    pub parent: Option<u64>,
    pub topic: Option<String>,
    pub overwrites: Overwrites,
}

/// Where each layout entry lives on the server, if anywhere yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Matches {
    /// Category index -> existing category ID.
    pub categories: BTreeMap<usize, u64>,
    /// (category index, channel index) -> existing channel ID.
    pub channels: BTreeMap<(usize, usize), u64>,
}

/// Matches layout entries to existing categories and channels.
///
/// Channels are looked for first in their own category, by name and then by
/// `renamed_from`; only after every entry had that chance are unmatched ones
/// looked for by name anywhere on the server. That order stops one entry from
/// claiming a channel another entry names explicitly.
#[must_use]
pub fn match_layout(layout: &Layout, existing: &[Existing]) -> Matches {
    let mut matches = Matches::default();
    let mut claimed = BTreeSet::new();
    for (ci, category) in layout.categories.iter().enumerate() {
        if let Some(found) = existing
            .iter()
            .find(|e| e.is_category && e.name.eq_ignore_ascii_case(&category.name))
        {
            matches.categories.insert(ci, found.id);
        }
    }
    let candidates = |kind: ChannelKind| existing.iter().filter(move |e| e.kind == Some(kind));

    for (ci, category) in layout.categories.iter().enumerate() {
        let parent = matches.categories.get(&ci).copied();
        for (hi, channel) in category.channels.iter().enumerate() {
            let names = std::iter::once(&channel.name).chain(&channel.renamed_from);
            let found = parent.and_then(|parent| {
                names.into_iter().find_map(|name| {
                    candidates(channel.kind).find(|e| {
                        e.parent == Some(parent)
                            && e.name.eq_ignore_ascii_case(name)
                            && !claimed.contains(&e.id)
                    })
                })
            });
            if let Some(found) = found {
                claimed.insert(found.id);
                matches.channels.insert((ci, hi), found.id);
            }
        }
    }
    for (ci, category) in layout.categories.iter().enumerate() {
        for (hi, channel) in category.channels.iter().enumerate() {
            if matches.channels.contains_key(&(ci, hi)) {
                continue;
            }
            if let Some(found) = candidates(channel.kind)
                .find(|e| e.name.eq_ignore_ascii_case(&channel.name) && !claimed.contains(&e.id))
            {
                claimed.insert(found.id);
                matches.channels.insert((ci, hi), found.id);
            }
        }
    }
    matches
}

/// One difference between the layout and the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    Name {
        have: String,
    },
    Topic {
        have: Option<String>,
    },
    /// The channel sits in another category (or none).
    Parent,
    /// An overwrite is missing, extra, or has different permissions.
    Overwrite {
        target: Target,
        have: Option<(u64, u64)>,
        want: Option<(u64, u64)>,
    },
}

/// Differences in the overwrite lists, comparing only bits serenity can read.
#[must_use]
pub fn overwrite_drift(have: &Overwrites, want: &Overwrites) -> Vec<Drift> {
    let targets: BTreeSet<Target> = have.keys().chain(want.keys()).copied().collect();
    targets
        .into_iter()
        .filter_map(|target| {
            let h = have.get(&target).copied();
            let w = want.get(&target).copied();
            let same = match (h, w) {
                (Some((ha, hd)), Some((wa, wd))) => {
                    comparable(ha) == comparable(wa) && comparable(hd) == comparable(wd)
                }
                (None, None) => true,
                _ => false,
            };
            (!same).then_some(Drift::Overwrite {
                target,
                have: h,
                want: w,
            })
        })
        .collect()
}

/// The overwrites the bot can actually write: `want` for every permission in
/// `manageable` (the bits the bot holds), and whatever `have` already says for
/// the rest. Discord rejects any change, including removing a deny, to a
/// permission the bot does not hold, so those bits are carried over as they
/// are. An overwrite the layout does not list survives only as far as it
/// carries such bits.
#[must_use]
pub fn merge_overwrites(have: &Overwrites, want: &Overwrites, manageable: u64) -> Overwrites {
    let targets: BTreeSet<Target> = have.keys().chain(want.keys()).copied().collect();
    targets
        .into_iter()
        .filter_map(|target| {
            let (ha, hd) = have.get(&target).copied().unwrap_or_default();
            let kept = (ha & !manageable, hd & !manageable);
            match want.get(&target) {
                Some((wa, wd)) => Some((
                    target,
                    ((wa & manageable) | kept.0, (wd & manageable) | kept.1),
                )),
                None => (kept != (0, 0)).then_some((target, kept)),
            }
        })
        .collect()
}

/// Adds Manage Permissions (`MANAGE_ROLES`) to the bot's role overwrite in a
/// non-empty overwrite list. Discord limits which bits a bot may change to
/// those it holds in the channel, unless it has exactly this overwrite there;
/// carrying it on every managed channel keeps later edits from getting stuck.
#[must_use]
pub fn with_bot_manage(mut want: Overwrites, bot_role: Option<u64>) -> Overwrites {
    if let Some(bot) = bot_role
        && !want.is_empty()
    {
        want.entry(Target::Role(bot)).or_default().0 |= Permissions::MANAGE_ROLES.bits();
    }
    want
}

/// Whether the bot's role already has the Manage Permissions overwrite that
/// lifts Discord's per-channel limit on what it may change.
#[must_use]
pub fn has_bot_manage(have: &Overwrites, bot_role: Option<u64>) -> bool {
    bot_role
        .and_then(|bot| have.get(&Target::Role(bot)))
        .is_some_and(|(allow, _)| allow & Permissions::MANAGE_ROLES.bits() != 0)
}

/// A member's permissions under a set of overwrites, following Discord's
/// order: base, then `@everyone`, then the member's roles (denies before
/// allows), then the member's own overwrite.
#[must_use]
pub fn effective_permissions(
    base: u64,
    overwrites: &Overwrites,
    everyone: u64,
    roles: &[u64],
    member: u64,
) -> u64 {
    if base & Permissions::ADMINISTRATOR.bits() != 0 {
        return u64::MAX;
    }
    let mut perms = base;
    if let Some((allow, deny)) = overwrites.get(&Target::Role(everyone)) {
        perms = (perms & !deny) | allow;
    }
    let (allow, deny) = roles
        .iter()
        .filter_map(|role| overwrites.get(&Target::Role(*role)))
        .fold((0, 0), |(a, d), (ra, rd)| (a | ra, d | rd));
    perms = (perms & !deny) | allow;
    if let Some((allow, deny)) = overwrites.get(&Target::Member(member)) {
        perms = (perms & !deny) | allow;
    }
    perms
}

impl CategorySpec {
    /// Every permission bit this category's channels grant or deny. Discord
    /// requires the bot to hold each of them in the category itself.
    #[must_use]
    pub fn channel_permissions(&self) -> u64 {
        self.channels
            .iter()
            .flat_map(|c| c.permissions.iter())
            .fold(0, |acc, o| acc | o.allow | o.deny)
    }
}

/// Everything about one existing channel that differs from its spec.
#[must_use]
pub fn channel_drift(
    spec: &ChannelSpec,
    want_overwrites: &Overwrites,
    want_parent: Option<u64>,
    existing: &Existing,
) -> Vec<Drift> {
    let mut drift = Vec::new();
    if existing.name != spec.name {
        drift.push(Drift::Name {
            have: existing.name.clone(),
        });
    }
    if let Some(topic) = &spec.topic
        && existing.topic.as_deref().unwrap_or_default() != topic
    {
        drift.push(Drift::Topic {
            have: existing.topic.clone(),
        });
    }
    if want_parent.is_some() && existing.parent != want_parent {
        drift.push(Drift::Parent);
    }
    drift.extend(overwrite_drift(&existing.overwrites, want_overwrites));
    drift
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
welcome_message = "Hi $user, see $bot_commands"

[[category]]
name = "Community"

[[category.channel]]
name = "welcome"
purpose = "welcome"
topic = "Say hello"
permissions = [
  { role = "@everyone", allow = ["VIEW_CHANNEL"], deny = ["SEND_MESSAGES"] },
  { role = "@bot", allow = ["VIEW_CHANNEL", "SEND_MESSAGES", "PIN_MESSAGES"] },
]

[[category]]
name = "Admin"
permissions = [{ role = "@everyone", deny = ["VIEW_CHANNEL"] }]

[[category.channel]]
name = "admin-commands"
renamed_from = ["bot-commands"]
permissions = [{ role = "admin", allow = ["VIEW_CHANNEL"] }]
"#;

    fn view() -> u64 {
        Permissions::VIEW_CHANNEL.bits()
    }

    fn send() -> u64 {
        Permissions::SEND_MESSAGES.bits()
    }

    #[test]
    fn parses_the_sample() {
        let layout = Layout::parse(SAMPLE).unwrap();
        assert_eq!(layout.categories.len(), 2);
        let welcome = &layout.categories[0].channels[0];
        assert_eq!(welcome.purpose, Some(Purpose::Welcome));
        assert_eq!(welcome.permissions[0].role, RoleRef::Everyone);
        assert_eq!(welcome.permissions[0].allow, view());
        assert_eq!(welcome.permissions[0].deny, send());
        assert_eq!(
            welcome.permissions[1].allow & (1 << 51),
            1 << 51,
            "PIN_MESSAGES"
        );
        assert!(layout.categories[0].permissions.is_none());
        assert!(layout.categories[1].permissions.is_some());
    }

    #[test]
    fn the_shipped_layout_is_valid() {
        let layout = Layout::parse(DEFAULT_LAYOUT).unwrap();
        assert!(layout.welcome_message.is_some());
        let purposes: BTreeSet<Purpose> = layout
            .categories
            .iter()
            .flat_map(|c| c.channels.iter().filter_map(|ch| ch.purpose))
            .collect();
        assert_eq!(
            purposes,
            [
                Purpose::Welcome,
                Purpose::BotCommands,
                Purpose::Status,
                Purpose::Log
            ]
            .into_iter()
            .collect()
        );
    }

    #[test]
    fn rejects_bad_layouts() {
        let cases = [
            (
                "[[category]]\nname = \"A\"\n[[category.channel]]\nname = \"x\"\npermissions = [{ role = \"@everyone\", allow = [\"FLY\"] }]",
                "unknown permission",
            ),
            (
                "[[category]]\nname = \"A\"\n[[category.channel]]\nname = \"x\"\npermissions = [{ role = \"@everyone\", allow = [\"VIEW_CHANNEL\"], deny = [\"VIEW_CHANNEL\"] }]",
                "both allows and denies",
            ),
            (
                "[[category]]\nname = \"A\"\n[[category.channel]]\nname = \"x\"\npermissions = [{ role = \"@bot\" }, { role = \"@bot\" }]",
                "twice",
            ),
            (
                "[[category]]\nname = \"A\"\n[[category.channel]]\nname = \"x\"\n[[category.channel]]\nname = \"X\"",
                "appears twice",
            ),
            (
                "[[category]]\nname = \"A\"\n[[category]]\nname = \"a\"",
                "appears twice",
            ),
            (
                "[[category]]\nname = \"A\"\n[[category.channel]]\nname = \"x\"\npurpose = \"status\"\n[[category.channel]]\nname = \"y\"\npurpose = \"status\"",
                "purpose",
            ),
            ("[[category]]\nname = \"A\"\nbogus = 1", "not valid TOML"),
        ];
        for (text, expected) in cases {
            let err = Layout::parse(text).unwrap_err().to_string();
            assert!(
                err.contains(expected),
                "{err:?} should mention {expected:?}"
            );
        }
    }

    #[test]
    fn referenced_permissions_cover_categories_and_channels() {
        let layout = Layout::parse(SAMPLE).unwrap();
        let bits = layout.referenced_permissions();
        assert_eq!(bits & view(), view());
        assert_eq!(bits & send(), send());
        assert_eq!(bits & (1 << 51), 1 << 51);
    }

    #[test]
    fn permission_names_include_newer_permissions() {
        assert_eq!(
            permission_names(view() | (1 << 51)),
            "View Channel, PIN_MESSAGES"
        );
        assert_eq!(permission_names(0), "nothing");
    }

    #[test]
    fn welcome_rendering() {
        assert_eq!(
            render_welcome("Hi $user, see $bot_commands", 5, Some(9)),
            "Hi <@5>, see <#9>"
        );
        assert_eq!(
            render_welcome("$bot_commands", 5, None),
            "the bot commands channel"
        );
    }

    fn directory() -> RoleDirectory {
        RoleDirectory {
            everyone: 1,
            bot: Some(2),
            keys: std::iter::once(("admin", 3)).collect(),
            names: vec![("Moderators".into(), 4)],
        }
    }

    #[test]
    fn roles_resolve_by_key_name_and_special() {
        let dir = directory();
        assert_eq!(dir.resolve(&RoleRef::Everyone), Ok(1));
        assert_eq!(dir.resolve(&RoleRef::Bot), Ok(2));
        assert_eq!(dir.resolve(&RoleRef::Named("admin".into())), Ok(3));
        assert_eq!(dir.resolve(&RoleRef::Named("moderators".into())), Ok(4));
        assert!(dir.resolve(&RoleRef::Named("nobody".into())).is_err());
        let no_bot = RoleDirectory {
            bot: None,
            ..directory()
        };
        assert!(no_bot.resolve(&RoleRef::Bot).is_err());
    }

    fn existing(id: u64, name: &str, parent: Option<u64>, category: bool) -> Existing {
        Existing {
            id,
            name: name.into(),
            kind: (!category).then_some(ChannelKind::Text),
            is_category: category,
            parent,
            topic: None,
            overwrites: Overwrites::new(),
        }
    }

    #[test]
    fn matching_prefers_own_category_then_renames_then_anywhere() {
        let layout = Layout::parse(
            r#"
[[category]]
name = "Community"
[[category.channel]]
name = "bot-commands"

[[category]]
name = "Admin"
[[category.channel]]
name = "admin-commands"
renamed_from = ["bot-commands"]
[[category.channel]]
name = "stray"
"#,
        )
        .unwrap();
        let server = vec![
            existing(100, "Admin", None, true),
            existing(200, "bot-commands", Some(100), false),
            existing(300, "stray", None, false),
        ];
        let m = match_layout(&layout, &server);
        assert_eq!(m.categories.get(&1), Some(&100));
        assert_eq!(m.categories.get(&0), None, "Community does not exist yet");
        assert_eq!(m.channels.get(&(1, 0)), Some(&200), "renamed admin channel");
        assert_eq!(
            m.channels.get(&(0, 0)),
            None,
            "Community's bot-commands must not steal the admin channel"
        );
        assert_eq!(
            m.channels.get(&(1, 1)),
            Some(&300),
            "found outside its category"
        );
    }

    #[test]
    fn matching_respects_channel_kind() {
        let layout = Layout::parse(
            "[[category]]\nname = \"G\"\n[[category.channel]]\nname = \"issues\"\nkind = \"forum\"",
        )
        .unwrap();
        let server = vec![existing(1, "issues", None, false)];
        assert!(match_layout(&layout, &server).channels.is_empty());
    }

    #[test]
    fn drift_detection() {
        let spec = ChannelSpec {
            name: "admin-commands".into(),
            kind: ChannelKind::Text,
            topic: Some("Admins only".into()),
            purpose: None,
            renamed_from: vec![],
            permissions: vec![],
        };
        let mut have = existing(1, "bot-commands", Some(10), false);
        have.overwrites.insert(Target::Member(50), (view(), 0));
        have.overwrites.insert(Target::Role(1), (0, view()));
        let want: Overwrites = [
            (Target::Role(1), (0, view())),
            (Target::Role(3), (view(), 0)),
        ]
        .into_iter()
        .collect();
        let drift = channel_drift(&spec, &want, Some(10), &have);
        assert_eq!(
            drift,
            vec![
                Drift::Name {
                    have: "bot-commands".into()
                },
                Drift::Topic { have: None },
                Drift::Overwrite {
                    target: Target::Role(3),
                    have: None,
                    want: Some((view(), 0))
                },
                Drift::Overwrite {
                    target: Target::Member(50),
                    have: Some((view(), 0)),
                    want: None
                },
            ]
        );
        assert_eq!(
            channel_drift(&spec, &want, Some(11), &have)
                .iter()
                .filter(|d| **d == Drift::Parent)
                .count(),
            1
        );
    }

    #[test]
    fn merging_keeps_bits_the_bot_cannot_change() {
        let webhooks = Permissions::MANAGE_WEBHOOKS.bits();
        let manageable = view() | send();
        let have: Overwrites = [
            (Target::Role(1), (0, send() | webhooks)),
            (Target::Role(2), (view(), 0)),
            (Target::Member(3), (0, webhooks)),
        ]
        .into_iter()
        .collect();
        let want: Overwrites = std::iter::once((Target::Role(1), (view(), 0))).collect();
        let merged = merge_overwrites(&have, &want, manageable);
        assert_eq!(
            merged.get(&Target::Role(1)),
            Some(&(view(), webhooks)),
            "deny of webhooks kept"
        );
        assert_eq!(
            merged.get(&Target::Role(2)),
            None,
            "unlisted, fully manageable: removed"
        );
        assert_eq!(
            merged.get(&Target::Member(3)),
            Some(&(0, webhooks)),
            "unlisted, unmanageable: kept"
        );
        assert_eq!(
            overwrite_drift(&have, &merge_overwrites(&have, &have, manageable)),
            Vec::<Drift>::new()
        );
    }

    #[test]
    fn bot_manage_is_added_only_to_non_empty_lists() {
        let manage = Permissions::MANAGE_ROLES.bits();
        assert_eq!(
            with_bot_manage(Overwrites::new(), Some(2)),
            Overwrites::new()
        );
        let want: Overwrites = std::iter::once((Target::Role(1), (0, view()))).collect();
        let with = with_bot_manage(want, Some(2));
        assert_eq!(with.get(&Target::Role(2)), Some(&(manage, 0)));
        assert!(has_bot_manage(&with, Some(2)));
        assert!(!has_bot_manage(&with, None));
        assert!(!has_bot_manage(&Overwrites::new(), Some(2)));
    }

    #[test]
    fn effective_permissions_follow_discords_order() {
        let base = view() | send();
        let everyone = 1;
        let mut ow = Overwrites::new();
        ow.insert(Target::Role(everyone), (0, send()));
        assert_eq!(effective_permissions(base, &ow, everyone, &[7], 9), view());
        ow.insert(Target::Role(7), (send(), 0));
        assert_eq!(
            effective_permissions(base, &ow, everyone, &[7], 9),
            base,
            "role allow beats @everyone deny"
        );
        ow.insert(Target::Member(9), (0, view()));
        assert_eq!(
            effective_permissions(base, &ow, everyone, &[7], 9),
            send(),
            "member overwrite last"
        );
        let admin = Permissions::ADMINISTRATOR.bits();
        assert_eq!(
            effective_permissions(admin, &ow, everyone, &[], 9),
            u64::MAX
        );
    }

    #[test]
    fn newer_permission_bits_never_count_as_drift() {
        let have: Overwrites = std::iter::once((Target::Role(2), (view(), 0))).collect();
        let want: Overwrites =
            std::iter::once((Target::Role(2), (view() | (1 << 51), 0))).collect();
        assert_eq!(overwrite_drift(&have, &want), Vec::<Drift>::new());
    }
}
