//! Contribution roles: which ones a user has earned, and what to change.

use std::collections::BTreeSet;

use crate::config::Settings;

/// Counts for one GitHub user in the followed repository.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContributionStats {
    /// Issues opened and not closed as "not planned".
    pub reported: u32,
    /// Issues closed as completed.
    pub completed: u32,
    /// Merged pull requests.
    pub merged: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RoleKind {
    BugReporter,
    BugHunter,
    Contributor,
    Core,
}

impl RoleKind {
    pub const ALL: [Self; 4] = [
        Self::BugReporter,
        Self::BugHunter,
        Self::Contributor,
        Self::Core,
    ];

    /// Stable key used in the database.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::BugReporter => "bug_reporter",
            Self::BugHunter => "bug_hunter",
            Self::Contributor => "contributor",
            Self::Core => "core",
        }
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.key() == key)
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::BugReporter => "Bug Reporter",
            Self::BugHunter => "Bug Hunter",
            Self::Contributor => "Contributor",
            Self::Core => "Core",
        }
    }

    /// What the stat behind the role counts, for progress messages.
    #[must_use]
    pub const fn measure(self) -> &'static str {
        match self {
            Self::BugReporter => "issues reported",
            Self::BugHunter => "issues resolved",
            Self::Contributor | Self::Core => "pull requests merged",
        }
    }

    #[must_use]
    pub const fn stat(self, stats: ContributionStats) -> u32 {
        match self {
            Self::BugReporter => stats.reported,
            Self::BugHunter => stats.completed,
            Self::Contributor | Self::Core => stats.merged,
        }
    }
}

/// The count each role requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    pub bug_reporter: u32,
    pub bug_hunter: u32,
    pub contributor: u32,
    pub core: u32,
}

impl Thresholds {
    #[must_use]
    pub const fn from_settings(settings: &Settings) -> Self {
        Self {
            bug_reporter: settings.threshold_bug_reporter,
            bug_hunter: settings.threshold_bug_hunter,
            contributor: settings.threshold_contributor,
            core: settings.threshold_core,
        }
    }

    #[must_use]
    pub const fn for_role(self, role: RoleKind) -> u32 {
        match role {
            RoleKind::BugReporter => self.bug_reporter,
            RoleKind::BugHunter => self.bug_hunter,
            RoleKind::Contributor => self.contributor,
            RoleKind::Core => self.core,
        }
    }

    /// Every role whose threshold is met. A threshold of zero would hand the
    /// role to anyone who links, so zero is treated as "never".
    #[must_use]
    pub fn earned(self, stats: ContributionStats) -> BTreeSet<RoleKind> {
        RoleKind::ALL
            .into_iter()
            .filter(|&role| {
                let needed = self.for_role(role);
                needed > 0 && role.stat(stats) >= needed
            })
            .collect()
    }
}

/// The changes needed to bring a member's roles in line with their stats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RolePlan {
    /// Earned and not held: add, record as bot-granted, and announce.
    pub grant: BTreeSet<RoleKind>,
    /// Bot-granted, still held, no longer earned: remove.
    pub revoke: BTreeSet<RoleKind>,
    /// Recorded as bot-granted but no longer held (removed by hand): drop the
    /// record. If still earned it also appears in `grant`.
    pub forget: BTreeSet<RoleKind>,
}

impl RolePlan {
    /// Only roles the bot itself granted are ever removed, so a role given by
    /// hand (for example Core for a maintainer) is left alone.
    #[must_use]
    pub fn compute(
        earned: &BTreeSet<RoleKind>,
        granted: &BTreeSet<RoleKind>,
        held: &BTreeSet<RoleKind>,
    ) -> Self {
        Self {
            grant: earned.difference(held).copied().collect(),
            revoke: granted
                .intersection(held)
                .filter(|role| !earned.contains(role))
                .copied()
                .collect(),
            forget: granted.difference(held).copied().collect(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.grant.is_empty() && self.revoke.is_empty() && self.forget.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULTS: Thresholds = Thresholds {
        bug_reporter: 1,
        bug_hunter: 3,
        contributor: 1,
        core: 10,
    };

    fn set(roles: &[RoleKind]) -> BTreeSet<RoleKind> {
        roles.iter().copied().collect()
    }

    #[test]
    fn keys_round_trip() {
        for role in RoleKind::ALL {
            assert_eq!(RoleKind::from_key(role.key()), Some(role));
        }
        assert_eq!(RoleKind::from_key("nope"), None);
    }

    #[test]
    fn nothing_earned_without_contributions() {
        assert!(DEFAULTS.earned(ContributionStats::default()).is_empty());
    }

    #[test]
    fn thresholds_are_inclusive() {
        let stats = ContributionStats {
            reported: 1,
            completed: 3,
            merged: 10,
        };
        assert_eq!(DEFAULTS.earned(stats), set(&RoleKind::ALL));
        let stats = ContributionStats {
            reported: 5,
            completed: 2,
            merged: 9,
        };
        assert_eq!(
            DEFAULTS.earned(stats),
            set(&[RoleKind::BugReporter, RoleKind::Contributor])
        );
    }

    #[test]
    fn zero_threshold_disables_a_role() {
        let thresholds = Thresholds {
            bug_reporter: 0,
            ..DEFAULTS
        };
        let stats = ContributionStats {
            reported: 50,
            ..ContributionStats::default()
        };
        assert!(thresholds.earned(stats).is_empty());
    }

    #[test]
    fn grants_what_is_earned_and_missing() {
        let plan = RolePlan::compute(
            &set(&[RoleKind::BugReporter, RoleKind::Contributor]),
            &set(&[]),
            &set(&[RoleKind::Contributor]),
        );
        assert_eq!(plan.grant, set(&[RoleKind::BugReporter]));
        assert!(plan.revoke.is_empty());
        assert!(plan.forget.is_empty());
    }

    #[test]
    fn never_revokes_hand_granted_roles() {
        let plan = RolePlan::compute(&set(&[]), &set(&[]), &set(&[RoleKind::Core]));
        assert!(plan.is_empty());
    }

    #[test]
    fn revokes_bot_granted_roles_no_longer_earned() {
        let plan = RolePlan::compute(
            &set(&[]),
            &set(&[RoleKind::BugReporter]),
            &set(&[RoleKind::BugReporter]),
        );
        assert_eq!(plan.revoke, set(&[RoleKind::BugReporter]));
    }

    #[test]
    fn forgets_grants_removed_by_hand() {
        let plan = RolePlan::compute(
            &set(&[RoleKind::Contributor]),
            &set(&[RoleKind::Contributor, RoleKind::BugReporter]),
            &set(&[]),
        );
        assert_eq!(
            plan.forget,
            set(&[RoleKind::Contributor, RoleKind::BugReporter])
        );
        assert_eq!(plan.grant, set(&[RoleKind::Contributor]));
        assert!(plan.revoke.is_empty());
    }
}
