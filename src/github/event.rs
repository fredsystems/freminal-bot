//! Webhook event decoding.

use serde::Deserialize;

use super::model::{Comment, Issue, PullRequest, Release, Repository, Review, User};

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IssueAction {
    Opened,
    Edited,
    Closed,
    Reopened,
    Labeled,
    Unlabeled,
    Deleted,
    Transferred,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PullAction {
    Opened,
    Edited,
    Closed,
    Reopened,
    Labeled,
    Unlabeled,
    ReadyForReview,
    ConvertedToDraft,
    Synchronize,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CommentAction {
    Created,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    Submitted,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseAction {
    Published,
    Edited,
    Deleted,
    #[serde(other)]
    Other,
}

/// A decoded webhook delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// `owner/name` of the repository the event is about, when it has one.
    pub repository: Option<String>,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    Ping,
    Issue {
        action: IssueAction,
        issue: Box<Issue>,
        sender: User,
    },
    IssueComment {
        action: CommentAction,
        issue: Box<Issue>,
        comment: Box<Comment>,
    },
    PullRequest {
        action: PullAction,
        pull: Box<PullRequest>,
        sender: User,
    },
    Review {
        action: ReviewAction,
        pull: Box<PullRequest>,
        review: Box<Review>,
    },
    Release {
        action: ReleaseAction,
        release: Box<Release>,
    },
    /// An event type the bot does not act on.
    Ignored(String),
}

impl EventKind {
    /// The `X-GitHub-Event` name, for logs.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Ping => "ping",
            Self::Issue { .. } => "issues",
            Self::IssueComment { .. } => "issue_comment",
            Self::PullRequest { .. } => "pull_request",
            Self::Review { .. } => "pull_request_review",
            Self::Release { .. } => "release",
            Self::Ignored(_) => "ignored",
        }
    }
}

#[derive(Deserialize)]
struct IssuePayload {
    action: IssueAction,
    issue: Box<Issue>,
    sender: User,
    repository: Option<Repository>,
}

#[derive(Deserialize)]
struct CommentPayload {
    action: CommentAction,
    issue: Box<Issue>,
    comment: Box<Comment>,
    repository: Option<Repository>,
}

#[derive(Deserialize)]
struct PullPayload {
    action: PullAction,
    pull_request: Box<PullRequest>,
    sender: User,
    repository: Option<Repository>,
}

#[derive(Deserialize)]
struct ReviewPayload {
    action: ReviewAction,
    pull_request: Box<PullRequest>,
    review: Box<Review>,
    repository: Option<Repository>,
}

#[derive(Deserialize)]
struct ReleasePayload {
    action: ReleaseAction,
    release: Box<Release>,
    repository: Option<Repository>,
}

#[derive(Deserialize)]
struct BarePayload {
    repository: Option<Repository>,
}

fn repo_name(repo: Repository) -> String {
    repo.full_name
}

impl Event {
    /// Decodes a delivery from its `X-GitHub-Event` name and JSON body.
    ///
    /// # Errors
    ///
    /// Fails when the body does not match the shape GitHub documents for that
    /// event.
    pub fn parse(event_name: &str, body: &[u8]) -> Result<Self, serde_json::Error> {
        Ok(match event_name {
            "ping" => Self {
                repository: serde_json::from_slice::<BarePayload>(body)?
                    .repository
                    .map(repo_name),
                kind: EventKind::Ping,
            },
            "issues" => {
                let p: IssuePayload = serde_json::from_slice(body)?;
                Self {
                    repository: p.repository.map(repo_name),
                    kind: EventKind::Issue {
                        action: p.action,
                        issue: p.issue,
                        sender: p.sender,
                    },
                }
            }
            "issue_comment" => {
                let p: CommentPayload = serde_json::from_slice(body)?;
                Self {
                    repository: p.repository.map(repo_name),
                    kind: EventKind::IssueComment {
                        action: p.action,
                        issue: p.issue,
                        comment: p.comment,
                    },
                }
            }
            "pull_request" => {
                let p: PullPayload = serde_json::from_slice(body)?;
                Self {
                    repository: p.repository.map(repo_name),
                    kind: EventKind::PullRequest {
                        action: p.action,
                        pull: p.pull_request,
                        sender: p.sender,
                    },
                }
            }
            "pull_request_review" => {
                let p: ReviewPayload = serde_json::from_slice(body)?;
                Self {
                    repository: p.repository.map(repo_name),
                    kind: EventKind::Review {
                        action: p.action,
                        pull: p.pull_request,
                        review: p.review,
                    },
                }
            }
            "release" => {
                let p: ReleasePayload = serde_json::from_slice(body)?;
                Self {
                    repository: p.repository.map(repo_name),
                    kind: EventKind::Release {
                        action: p.action,
                        release: p.release,
                    },
                }
            }
            other => Self {
                repository: None,
                kind: EventKind::Ignored(other.to_owned()),
            },
        })
    }
}

#[cfg(test)]
pub mod fixtures {
    use serde_json::{Value, json};

    pub fn user(id: u64, login: &str) -> Value {
        json!({"id": id, "login": login, "html_url": format!("https://github.com/{login}"), "type": "User"})
    }

    pub fn issue(number: u64, state: &str, reason: Option<&str>) -> Value {
        json!({
            "number": number,
            "title": "Cursor trail is left behind",
            "html_url": format!("https://github.com/fredsystems/freminal/issues/{number}"),
            "body": "<!-- template -->\nSteps to reproduce",
            "state": state,
            "state_reason": reason,
            "user": user(7, "reporter"),
            "labels": [{"name": "bug"}],
            "created_at": "2026-12-01T10:00:00Z"
        })
    }

    pub fn pull(number: u64, state: &str, draft: bool, merged: bool) -> Value {
        json!({
            "number": number,
            "title": "Fix cursor trail",
            "html_url": format!("https://github.com/fredsystems/freminal/pull/{number}"),
            "body": "Fixes the thing",
            "state": state,
            "draft": draft,
            "merged": merged,
            "merged_at": if merged { json!("2026-12-02T10:00:00Z") } else { Value::Null },
            "user": user(8, "contributor"),
            "labels": [],
            "created_at": "2026-12-01T10:00:00Z",
            "head": {"ref": "fix/cursor"},
            "base": {"ref": "main"},
            "additions": 10,
            "deletions": 2,
            "changed_files": 3
        })
    }

    pub fn release(id: u64, tag: &str, prerelease: bool) -> Value {
        json!({
            "id": id,
            "tag_name": tag,
            "name": format!("Freminal {tag}"),
            "html_url": format!("https://github.com/fredsystems/freminal/releases/tag/{tag}"),
            "body": "Notes",
            "draft": false,
            "prerelease": prerelease,
            "published_at": "2026-12-10T15:22:03Z",
            "assets": [{"name": "freminal-linux-amd64", "browser_download_url": "https://example.invalid/a", "size": 1024}]
        })
    }

    pub fn repository() -> Value {
        json!({"full_name": "fredsystems/freminal"})
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{fixtures::*, *};
    use crate::github::model::{ReviewState, State, StateReason};

    fn parse(name: &str, value: &serde_json::Value) -> Event {
        Event::parse(name, value.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn parses_issue_closed_as_not_planned() {
        let event = parse(
            "issues",
            &json!({
                "action": "closed",
                "issue": issue(12, "closed", Some("not_planned")),
                "sender": user(1, "fred"),
                "repository": repository(),
            }),
        );
        assert_eq!(event.repository.as_deref(), Some("fredsystems/freminal"));
        let EventKind::Issue {
            action,
            issue,
            sender,
        } = event.kind
        else {
            panic!("wrong kind: {:?}", event.kind);
        };
        assert_eq!(action, IssueAction::Closed);
        assert_eq!(issue.state, State::Closed);
        assert_eq!(issue.state_reason, Some(StateReason::NotPlanned));
        assert_eq!(sender.login, "fred");
    }

    #[test]
    fn parses_merged_pull_request() {
        let event = parse(
            "pull_request",
            &json!({
                "action": "closed",
                "pull_request": pull(40, "closed", false, true),
                "sender": user(1, "fred"),
                "repository": repository(),
            }),
        );
        let EventKind::PullRequest { action, pull, .. } = event.kind else {
            panic!("wrong kind");
        };
        assert_eq!(action, PullAction::Closed);
        assert!(pull.is_merged());
        assert_eq!(pull.head.name, "fix/cursor");
    }

    #[test]
    fn parses_comment_and_review() {
        let event = parse(
            "issue_comment",
            &json!({
                "action": "created",
                "issue": issue(12, "open", None),
                "comment": {"id": 3, "html_url": "c", "body": "hi", "user": user(2, "x")},
                "repository": repository(),
            }),
        );
        assert!(matches!(
            event.kind,
            EventKind::IssueComment {
                action: CommentAction::Created,
                ..
            }
        ));

        let event = parse(
            "pull_request_review",
            &json!({
                "action": "submitted",
                "pull_request": pull(40, "open", false, false),
                "review": {"id": 4, "html_url": "r", "body": null, "state": "approved", "user": user(2, "x")},
                "repository": repository(),
            }),
        );
        let EventKind::Review { review, .. } = event.kind else {
            panic!("wrong kind");
        };
        assert_eq!(review.state, ReviewState::Approved);
    }

    #[test]
    fn parses_release_and_unknown_actions() {
        let event = parse(
            "release",
            &json!({"action": "prereleased", "release": release(9, "nightly-20261212", true), "repository": repository()}),
        );
        assert!(matches!(
            event.kind,
            EventKind::Release {
                action: ReleaseAction::Other,
                ..
            }
        ));
    }

    #[test]
    fn unknown_events_are_ignored_without_parsing() {
        let event = Event::parse("star", b"not even json").unwrap();
        assert_eq!(event.kind, EventKind::Ignored("star".into()));
    }

    #[test]
    fn malformed_known_event_is_an_error() {
        assert!(Event::parse("issues", br#"{"action": "opened"}"#).is_err());
    }
}
