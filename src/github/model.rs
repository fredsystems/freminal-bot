//! The subset of GitHub's REST and webhook objects the bot reads.
//!
//! The same types serve both the webhook payloads and the REST responses used
//! by reconciliation, so they only contain fields present in both, or
//! `Option`/`default` fields where one side omits them.

use jiff::Timestamp;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct User {
    pub id: u64,
    pub login: String,
    pub html_url: String,
    #[serde(rename = "type", default)]
    pub account_type: String,
}

impl User {
    /// Bot accounts (Renovate, Dependabot, CI reporters). Their comments are
    /// noise in the forum threads, and they never earn roles.
    #[must_use]
    pub fn is_bot(&self) -> bool {
        self.account_type == "Bot" || self.login.ends_with("[bot]")
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Label {
    pub name: String,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Open,
    Closed,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StateReason {
    Completed,
    NotPlanned,
    Duplicate,
    Reopened,
    #[serde(other)]
    Other,
}

/// Marker present on issue objects that are really pull requests.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct PullRequestMarker {}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub html_url: String,
    pub body: Option<String>,
    pub state: State,
    pub state_reason: Option<StateReason>,
    pub user: User,
    #[serde(default)]
    pub labels: Vec<Label>,
    pub created_at: Timestamp,
    pub pull_request: Option<PullRequestMarker>,
}

impl Issue {
    #[must_use]
    pub const fn is_pull_request(&self) -> bool {
        self.pull_request.is_some()
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Branch {
    #[serde(rename = "ref")]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub html_url: String,
    pub body: Option<String>,
    pub state: State,
    #[serde(default)]
    pub draft: bool,
    /// Present in webhook payloads and single-PR responses, absent from lists.
    pub merged: Option<bool>,
    pub merged_at: Option<Timestamp>,
    pub user: User,
    #[serde(default)]
    pub labels: Vec<Label>,
    pub created_at: Timestamp,
    pub head: Branch,
    pub base: Branch,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
}

impl PullRequest {
    #[must_use]
    pub const fn is_merged(&self) -> bool {
        matches!(self.merged, Some(true)) || self.merged_at.is_some()
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Release {
    pub id: u64,
    pub tag_name: String,
    pub name: Option<String>,
    pub html_url: String,
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    pub published_at: Option<Timestamp>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

impl Release {
    /// The display name, falling back to the tag.
    #[must_use]
    pub fn display_name(&self) -> &str {
        match self.name.as_deref() {
            Some(name) if !name.trim().is_empty() => name,
            _ => &self.tag_name,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Comment {
    pub id: u64,
    pub html_url: String,
    pub body: Option<String>,
    pub user: User,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Review {
    pub id: u64,
    pub html_url: String,
    pub body: Option<String>,
    pub state: ReviewState,
    pub user: User,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Repository {
    pub full_name: String,
}

/// Response of `GET /search/issues`; only the count is used.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchCount {
    pub total_count: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_detection() {
        let mut user = User {
            id: 1,
            login: "renovate[bot]".into(),
            html_url: String::new(),
            account_type: "User".into(),
        };
        assert!(user.is_bot());
        user.login = "someone".into();
        assert!(!user.is_bot());
        user.account_type = "Bot".into();
        assert!(user.is_bot());
    }

    #[test]
    fn issue_list_entry_for_a_pull_request_is_recognised() {
        let issue: Issue = serde_json::from_value(serde_json::json!({
            "number": 5,
            "title": "t",
            "html_url": "u",
            "body": null,
            "state": "open",
            "state_reason": null,
            "user": {"id": 1, "login": "a", "html_url": "h", "type": "User"},
            "created_at": "2026-12-01T00:00:00Z",
            "pull_request": {"url": "x", "merged_at": null}
        }))
        .unwrap();
        assert!(issue.is_pull_request());
    }

    #[test]
    fn unknown_state_reason_does_not_fail_parsing() {
        let reason: StateReason = serde_json::from_str("\"something_new\"").unwrap();
        assert_eq!(reason, StateReason::Other);
    }

    #[test]
    fn release_display_name_falls_back_to_tag() {
        let mut release = Release {
            id: 1,
            tag_name: "v1.0.0".into(),
            name: Some("  ".into()),
            html_url: String::new(),
            body: None,
            draft: false,
            prerelease: false,
            published_at: None,
            assets: vec![],
        };
        assert_eq!(release.display_name(), "v1.0.0");
        release.name = Some("Freminal 1.0".into());
        assert_eq!(release.display_name(), "Freminal 1.0");
    }
}
