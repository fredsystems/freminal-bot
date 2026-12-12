//! Item and release classification: the state shown on a forum post, and the
//! track a release belongs to.

use crate::github::model::{Issue, PullRequest, Release, State, StateReason};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Issue,
    Pull,
}

impl ItemKind {
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::Pull => "pull",
        }
    }

    #[must_use]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Issue => "Issue",
            Self::Pull => "Pull request",
        }
    }
}

/// The state of an issue or pull request, as shown by its forum tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemStatus {
    Open,
    Draft,
    /// An issue closed as completed.
    Completed,
    /// An issue closed as not planned or as a duplicate.
    NotPlanned,
    Merged,
    /// A pull request closed without merging.
    Closed,
}

impl ItemStatus {
    pub const ISSUE_STATES: [Self; 3] = [Self::Open, Self::Completed, Self::NotPlanned];
    pub const PULL_STATES: [Self; 4] = [Self::Open, Self::Draft, Self::Merged, Self::Closed];

    #[must_use]
    pub const fn of_issue(issue: &Issue) -> Self {
        match (issue.state, issue.state_reason) {
            (State::Open, _) => Self::Open,
            (State::Closed, Some(StateReason::NotPlanned | StateReason::Duplicate)) => {
                Self::NotPlanned
            }
            (State::Closed, _) => Self::Completed,
        }
    }

    #[must_use]
    pub const fn of_pull(pull: &PullRequest) -> Self {
        match pull.state {
            State::Open if pull.draft => Self::Draft,
            State::Open => Self::Open,
            State::Closed if pull.is_merged() => Self::Merged,
            State::Closed => Self::Closed,
        }
    }

    /// Open items keep an active thread; closed ones are archived.
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Open | Self::Draft)
    }

    /// The forum tag name, which must exist on the forum channel.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Draft => "Draft",
            Self::Completed | Self::Closed => "Closed",
            Self::NotPlanned => "Not planned",
            Self::Merged => "Merged",
        }
    }

    /// Stable key used in the database.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Draft => "draft",
            Self::Completed => "completed",
            Self::NotPlanned => "not_planned",
            Self::Merged => "merged",
            Self::Closed => "closed",
        }
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        [
            Self::Open,
            Self::Draft,
            Self::Completed,
            Self::NotPlanned,
            Self::Merged,
            Self::Closed,
        ]
        .into_iter()
        .find(|s| s.key() == key)
    }

    /// Embed colour, following GitHub's own palette.
    #[must_use]
    pub const fn colour(self) -> u32 {
        match self {
            Self::Open => 0x002D_A44E,
            Self::Draft | Self::NotPlanned => 0x006E_7781,
            Self::Completed | Self::Merged => 0x0082_50DF,
            Self::Closed => 0x00CF_222E,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "🟢 Open",
            Self::Draft => "📝 Draft",
            Self::Completed => "✅ Closed as completed",
            Self::NotPlanned => "⚪ Closed as not planned",
            Self::Merged => "🟣 Merged",
            Self::Closed => "🔴 Closed without merging",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReleaseTrack {
    Stable,
    Nightly,
}

impl ReleaseTrack {
    /// Prereleases and tags with the nightly prefix are nightlies.
    #[must_use]
    pub fn of(release: &Release, nightly_prefix: &str) -> Self {
        if release.prerelease || release.tag_name.starts_with(nightly_prefix) {
            Self::Nightly
        } else {
            Self::Stable
        }
    }

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }

    #[must_use]
    pub const fn colour(self) -> u32 {
        match self {
            Self::Stable => 0x0009_69DA,
            Self::Nightly => 0x00BF_8700,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::event::fixtures;

    fn issue(state: &str, reason: Option<&str>) -> Issue {
        serde_json::from_value(fixtures::issue(1, state, reason)).unwrap()
    }

    fn pull(state: &str, draft: bool, merged: bool) -> PullRequest {
        serde_json::from_value(fixtures::pull(1, state, draft, merged)).unwrap()
    }

    fn release(tag: &str, prerelease: bool) -> Release {
        serde_json::from_value(fixtures::release(1, tag, prerelease)).unwrap()
    }

    #[test]
    fn issue_status() {
        assert_eq!(ItemStatus::of_issue(&issue("open", None)), ItemStatus::Open);
        assert_eq!(
            ItemStatus::of_issue(&issue("open", Some("reopened"))),
            ItemStatus::Open
        );
        assert_eq!(
            ItemStatus::of_issue(&issue("closed", Some("completed"))),
            ItemStatus::Completed
        );
        assert_eq!(
            ItemStatus::of_issue(&issue("closed", None)),
            ItemStatus::Completed
        );
        assert_eq!(
            ItemStatus::of_issue(&issue("closed", Some("not_planned"))),
            ItemStatus::NotPlanned
        );
        assert_eq!(
            ItemStatus::of_issue(&issue("closed", Some("duplicate"))),
            ItemStatus::NotPlanned
        );
    }

    #[test]
    fn pull_status() {
        assert_eq!(
            ItemStatus::of_pull(&pull("open", false, false)),
            ItemStatus::Open
        );
        assert_eq!(
            ItemStatus::of_pull(&pull("open", true, false)),
            ItemStatus::Draft
        );
        assert_eq!(
            ItemStatus::of_pull(&pull("closed", false, true)),
            ItemStatus::Merged
        );
        assert_eq!(
            ItemStatus::of_pull(&pull("closed", false, false)),
            ItemStatus::Closed
        );
    }

    #[test]
    fn pull_merge_detected_from_merged_at_alone() {
        let mut p = pull("closed", false, true);
        p.merged = None;
        assert_eq!(ItemStatus::of_pull(&p), ItemStatus::Merged);
    }

    #[test]
    fn status_keys_round_trip() {
        for status in ItemStatus::ISSUE_STATES
            .iter()
            .chain(&ItemStatus::PULL_STATES)
        {
            assert_eq!(ItemStatus::from_key(status.key()), Some(*status));
        }
        assert_eq!(ItemStatus::from_key("bogus"), None);
    }

    #[test]
    fn only_open_and_draft_are_open() {
        assert!(ItemStatus::Open.is_open());
        assert!(ItemStatus::Draft.is_open());
        assert!(!ItemStatus::Merged.is_open());
        assert!(!ItemStatus::NotPlanned.is_open());
    }

    #[test]
    fn release_track() {
        assert_eq!(
            ReleaseTrack::of(&release("v0.13.1", false), "nightly-"),
            ReleaseTrack::Stable
        );
        assert_eq!(
            ReleaseTrack::of(&release("nightly-20261212", false), "nightly-"),
            ReleaseTrack::Nightly
        );
        assert_eq!(
            ReleaseTrack::of(&release("v0.14.0-rc1", true), "nightly-"),
            ReleaseTrack::Nightly
        );
    }
}
