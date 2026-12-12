//! The queue worker: turns jobs into Discord changes.

use std::{collections::HashSet, sync::Arc};

use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

use crate::{
    app::App,
    db::DbError,
    discord::{
        DiscordError,
        embeds::{Activity, issue_embed, pull_embed},
        forum::{Forums, ItemView},
        releases::Releases,
    },
    github::{
        GitHubError,
        event::{
            CommentAction, Event, EventKind, IssueAction, PullAction, ReleaseAction, ReviewAction,
        },
        model::{Comment, Issue, PullRequest, Review, ReviewState, User},
    },
    jobs::{Job, SEARCH_INDEX_LAG},
    status::{ItemKind, ItemStatus},
    text::thread_name,
};

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error(transparent)]
    Discord(#[from] DiscordError),
    #[error(transparent)]
    GitHub(#[from] Box<GitHubError>),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<GitHubError> for WorkerError {
    fn from(error: GitHubError) -> Self {
        Self::GitHub(Box::new(error))
    }
}

/// The reply posted when an issue changes state, if any.
#[must_use]
pub fn issue_activity(action: IssueAction, issue: &Issue, sender: &User) -> Option<Activity> {
    match action {
        IssueAction::Closed => Some(Activity::Closed {
            status: ItemStatus::of_issue(issue),
            by: sender.login.clone(),
        }),
        IssueAction::Reopened => Some(Activity::Reopened {
            by: sender.login.clone(),
        }),
        _ => None,
    }
}

/// The reply posted when a pull request changes state, if any.
#[must_use]
pub fn pull_activity(action: PullAction, pull: &PullRequest, sender: &User) -> Option<Activity> {
    let by = sender.login.clone();
    match action {
        PullAction::Closed => Some(Activity::Closed {
            status: ItemStatus::of_pull(pull),
            by,
        }),
        PullAction::Reopened => Some(Activity::Reopened { by }),
        PullAction::ReadyForReview => Some(Activity::ReadyForReview { by }),
        PullAction::ConvertedToDraft => Some(Activity::ConvertedToDraft { by }),
        _ => None,
    }
}

/// Comments from people, not bots.
#[must_use]
pub fn comment_activity(action: CommentAction, comment: &Comment) -> Option<Activity> {
    (action == CommentAction::Created && !comment.user.is_bot()).then(|| Activity::Comment {
        author: comment.user.login.clone(),
        body: comment.body.clone(),
        url: comment.html_url.clone(),
    })
}

/// Approvals and change requests always; plain review comments only when
/// they say something.
#[must_use]
pub fn review_activity(action: ReviewAction, review: &Review) -> Option<Activity> {
    if action != ReviewAction::Submitted || review.user.is_bot() {
        return None;
    }
    let has_body = review.body.as_deref().is_some_and(|b| !b.trim().is_empty());
    let worth_posting = match review.state {
        ReviewState::Approved | ReviewState::ChangesRequested => true,
        ReviewState::Commented => has_body,
        ReviewState::Dismissed | ReviewState::Other => false,
    };
    worth_posting.then(|| Activity::Review {
        author: review.user.login.clone(),
        state: review.state,
        body: review.body.clone(),
        url: review.html_url.clone(),
    })
}

/// Whether an issue gets a forum post. Issues opened by bots (Renovate's
/// dependency dashboard, for one) are tracking pages, not work to discuss.
#[must_use]
pub fn issue_gets_post(issue: &Issue) -> bool {
    !issue.user.is_bot()
}

/// The GitHub user whose contribution counts an event may have changed.
#[must_use]
pub fn recount_target(kind: &EventKind) -> Option<u64> {
    match kind {
        EventKind::Issue { action, issue, .. }
            if !issue.is_pull_request()
                && matches!(
                    action,
                    IssueAction::Opened
                        | IssueAction::Closed
                        | IssueAction::Reopened
                        | IssueAction::Deleted
                        | IssueAction::Transferred
                ) =>
        {
            Some(issue.user.id)
        }
        EventKind::PullRequest {
            action: PullAction::Closed | PullAction::Reopened,
            pull,
            ..
        } => Some(pull.user.id),
        _ => None,
    }
}

#[derive(Debug)]
pub struct Worker {
    app: Arc<App>,
    forums: Forums,
    releases: Releases,
}

impl Worker {
    #[must_use]
    pub const fn new(app: Arc<App>, forums: Forums, releases: Releases) -> Self {
        Self {
            app,
            forums,
            releases,
        }
    }

    /// Drains the queue until every sender is gone. One failed job is logged
    /// and does not stop the worker; the periodic reconcile repairs it.
    pub async fn run(self, mut rx: mpsc::Receiver<Job>) {
        while let Some(job) = rx.recv().await {
            let label = match &job {
                Job::Event(e) => format!("event {}", e.kind.name()),
                Job::Reconcile => "reconcile".to_owned(),
                Job::Recount { github_user_id } => format!("recount {github_user_id}"),
                Job::RecountAll => "recount all".to_owned(),
            };
            let now = jiff::Timestamp::now;
            match self.handle(job).await {
                Ok(()) => self.app.health.record_job(Ok(()), now()),
                Err(e) => {
                    let chain = error_chain(&e);
                    error!(job = %label, error = %chain, "job failed");
                    self.app.health.note(format!("❌ {label} failed: {chain}"));
                    self.app.health.record_job(Err(chain), now());
                }
            }
        }
        info!("work queue closed; worker stopping");
    }

    async fn handle(&self, job: Job) -> Result<(), WorkerError> {
        match job {
            Job::Event(event) => self.event(*event).await,
            Job::Reconcile => {
                let result = self.reconcile().await;
                self.app.health.record_reconcile(
                    match &result {
                        Ok(summary) => Ok(summary.clone()),
                        Err(e) => Err(error_chain(e)),
                    },
                    jiff::Timestamp::now(),
                );
                result.map(|_| ())
            }
            Job::Recount { github_user_id } => self.recount(github_user_id).await,
            Job::RecountAll => {
                for link in self.app.db.all_links().await? {
                    if let Err(e) = self.recount(link.github_user_id).await {
                        warn!(github = %link.github_login, error = %error_chain(&e), "recount failed");
                    }
                }
                Ok(())
            }
        }
    }

    async fn discord_id_for(&self, github_user_id: u64) -> Result<Option<u64>, DbError> {
        Ok(self
            .app
            .db
            .link_for_github(github_user_id)
            .await?
            .map(|l| l.discord_user_id))
    }

    async fn issue_view(&self, issue: &Issue) -> Result<ItemView, DbError> {
        let discord = self.discord_id_for(issue.user.id).await?;
        Ok(ItemView {
            kind: ItemKind::Issue,
            number: issue.number,
            name: thread_name(issue.number, &issue.title),
            status: ItemStatus::of_issue(issue),
            embed: issue_embed(issue, discord),
        })
    }

    async fn pull_view(&self, pull: &PullRequest) -> Result<ItemView, DbError> {
        let discord = self.discord_id_for(pull.user.id).await?;
        Ok(ItemView {
            kind: ItemKind::Pull,
            number: pull.number,
            name: thread_name(pull.number, &pull.title),
            status: ItemStatus::of_pull(pull),
            embed: pull_embed(pull, discord),
        })
    }

    async fn event(&self, event: Event) -> Result<(), WorkerError> {
        if let Some(repo) = &event.repository
            && !self.app.github.repo().matches(repo)
        {
            debug!(repo = %repo, "ignoring event for another repository");
            return Ok(());
        }
        if let Some(author) = recount_target(&event.kind)
            && self.app.db.link_for_github(author).await?.is_some()
        {
            self.app.jobs.send_later(
                Job::Recount {
                    github_user_id: author,
                },
                SEARCH_INDEX_LAG,
            );
        }
        match event.kind {
            EventKind::Issue {
                action,
                issue,
                sender,
            } => {
                if issue.is_pull_request() {
                    return Ok(());
                }
                if !issue_gets_post(&issue)
                    || matches!(action, IssueAction::Deleted | IssueAction::Transferred)
                {
                    self.forums.remove(ItemKind::Issue, issue.number).await?;
                } else {
                    let view = self.issue_view(&issue).await?;
                    self.forums
                        .sync(view, issue_activity(action, &issue, &sender))
                        .await?;
                }
            }
            EventKind::IssueComment {
                action,
                issue,
                comment,
            } => {
                if let Some(activity) = comment_activity(action, &comment) {
                    let kind = if issue.is_pull_request() {
                        ItemKind::Pull
                    } else {
                        ItemKind::Issue
                    };
                    self.forums
                        .post_activity(kind, issue.number, &activity)
                        .await?;
                }
            }
            EventKind::PullRequest {
                action,
                pull,
                sender,
            } => {
                let view = self.pull_view(&pull).await?;
                self.forums
                    .sync(view, pull_activity(action, &pull, &sender))
                    .await?;
            }
            EventKind::Review {
                action,
                pull,
                review,
            } => {
                if let Some(activity) = review_activity(action, &review) {
                    self.forums
                        .post_activity(ItemKind::Pull, pull.number, &activity)
                        .await?;
                }
            }
            EventKind::Release { action, release } => match action {
                ReleaseAction::Published => self.releases.publish(&release).await?,
                ReleaseAction::Edited => self.releases.edit(&release).await?,
                ReleaseAction::Deleted => self.releases.remove(release.id).await?,
                ReleaseAction::Other => {}
            },
            EventKind::Ping | EventKind::Ignored(_) => {}
        }
        Ok(())
    }

    /// Repairs anything missed while the bot was down: posts every open item,
    /// updates posts for items closed meanwhile, and announces the latest
    /// releases. Individual failures are logged and skipped.
    async fn reconcile(&self) -> Result<String, WorkerError> {
        info!("reconciling with GitHub");
        let github = &self.app.github;

        let open_issues = github.open_issues().await?;
        let open_numbers: HashSet<u64> = open_issues.iter().map(|i| i.number).collect();
        for issue in &open_issues {
            if !issue_gets_post(issue) {
                // Also clears a post made before bot issues were skipped.
                if let Err(e) = self.forums.remove(ItemKind::Issue, issue.number).await {
                    warn!(issue = issue.number, error = %error_chain(&e), "could not remove bot issue post");
                }
                continue;
            }
            let view = self.issue_view(issue).await?;
            let result = match self.forums.sync(view, None).await {
                Ok(()) => self.forums.keep_active(ItemKind::Issue, issue.number).await,
                err => err,
            };
            if let Err(e) = result {
                warn!(issue = issue.number, error = %error_chain(&e), "issue sync failed");
            }
        }
        for number in self.app.db.open_tracked_numbers(ItemKind::Issue).await? {
            if open_numbers.contains(&number) {
                continue;
            }
            let result = match github.issue(number).await {
                Ok(issue) if issue.is_pull_request() => Ok(()),
                Ok(issue) => {
                    let view = self.issue_view(&issue).await?;
                    self.forums
                        .sync(view, None)
                        .await
                        .map_err(WorkerError::from)
                }
                Err(e) if e.is_not_found() => self
                    .forums
                    .remove(ItemKind::Issue, number)
                    .await
                    .map_err(WorkerError::from),
                Err(e) => Err(e.into()),
            };
            if let Err(e) = result {
                warn!(issue = number, error = %error_chain(&e), "closed issue sync failed");
            }
        }

        let open_pulls = github.open_pulls().await?;
        let open_numbers: HashSet<u64> = open_pulls.iter().map(|p| p.number).collect();
        for pull in &open_pulls {
            let view = self.pull_view(pull).await?;
            let result = match self.forums.sync(view, None).await {
                Ok(()) => self.forums.keep_active(ItemKind::Pull, pull.number).await,
                err => err,
            };
            if let Err(e) = result {
                warn!(pull = pull.number, error = %error_chain(&e), "pull sync failed");
            }
        }
        for number in self.app.db.open_tracked_numbers(ItemKind::Pull).await? {
            if open_numbers.contains(&number) {
                continue;
            }
            let result = match github.pull(number).await {
                Ok(pull) => {
                    let view = self.pull_view(&pull).await?;
                    self.forums
                        .sync(view, None)
                        .await
                        .map_err(WorkerError::from)
                }
                Err(e) if e.is_not_found() => self
                    .forums
                    .remove(ItemKind::Pull, number)
                    .await
                    .map_err(WorkerError::from),
                Err(e) => Err(e.into()),
            };
            if let Err(e) = result {
                warn!(pull = number, error = %error_chain(&e), "closed pull sync failed");
            }
        }

        self.releases
            .reconcile(&github.recent_releases().await?)
            .await?;
        info!(
            issues = open_issues.len(),
            pulls = open_pulls.len(),
            "reconcile finished"
        );
        Ok(format!(
            "{} open issues, {} open pull requests",
            open_issues.len(),
            open_pulls.len()
        ))
    }

    async fn recount(&self, github_user_id: u64) -> Result<(), WorkerError> {
        let db = &self.app.db;
        let Some(mut link) = db.link_for_github(github_user_id).await? else {
            return Ok(());
        };
        let user = self.app.github.user_by_id(github_user_id).await?;
        if user.is_bot() {
            return Ok(());
        }
        if user.login != link.github_login {
            info!(old = %link.github_login, new = %user.login, "GitHub login changed");
            db.update_login(github_user_id, user.login.clone()).await?;
            link.github_login = user.login;
        }
        let stats = self
            .app
            .github
            .contribution_stats(&link.github_login)
            .await?;
        db.save_stats(github_user_id, stats).await?;
        self.app.members.apply(&link, stats).await?;
        Ok(())
    }
}

/// An error with its causes, `a: b: c`, for one-line logs.
#[must_use]
pub fn error_chain(error: &dyn std::error::Error) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::event::fixtures;

    fn user(login: &str) -> User {
        serde_json::from_value(fixtures::user(1, login)).unwrap()
    }

    fn issue(state: &str, reason: Option<&str>) -> Issue {
        serde_json::from_value(fixtures::issue(3, state, reason)).unwrap()
    }

    fn pull(state: &str, merged: bool) -> PullRequest {
        serde_json::from_value(fixtures::pull(4, state, false, merged)).unwrap()
    }

    fn review(state: ReviewState, body: Option<&str>, login: &str) -> Review {
        Review {
            id: 1,
            html_url: "u".into(),
            body: body.map(str::to_owned),
            state,
            user: user(login),
        }
    }

    #[test]
    fn issue_activities() {
        let fred = user("fred");
        assert_eq!(
            issue_activity(
                IssueAction::Closed,
                &issue("closed", Some("completed")),
                &fred
            ),
            Some(Activity::Closed {
                status: ItemStatus::Completed,
                by: "fred".into()
            })
        );
        assert_eq!(
            issue_activity(IssueAction::Reopened, &issue("open", None), &fred),
            Some(Activity::Reopened { by: "fred".into() })
        );
        assert_eq!(
            issue_activity(IssueAction::Labeled, &issue("open", None), &fred),
            None
        );
        assert_eq!(
            issue_activity(IssueAction::Opened, &issue("open", None), &fred),
            None
        );
    }

    #[test]
    fn pull_activities() {
        let fred = user("fred");
        assert_eq!(
            pull_activity(PullAction::Closed, &pull("closed", true), &fred),
            Some(Activity::Closed {
                status: ItemStatus::Merged,
                by: "fred".into()
            })
        );
        assert_eq!(
            pull_activity(PullAction::Closed, &pull("closed", false), &fred),
            Some(Activity::Closed {
                status: ItemStatus::Closed,
                by: "fred".into()
            })
        );
        assert_eq!(
            pull_activity(PullAction::ConvertedToDraft, &pull("open", false), &fred),
            Some(Activity::ConvertedToDraft { by: "fred".into() })
        );
        assert_eq!(
            pull_activity(PullAction::Synchronize, &pull("open", false), &fred),
            None
        );
    }

    #[test]
    fn bot_comments_are_dropped() {
        let comment = |login: &str| Comment {
            id: 1,
            html_url: "u".into(),
            body: Some("hi".into()),
            user: user(login),
        };
        assert!(comment_activity(CommentAction::Created, &comment("ann")).is_some());
        assert!(comment_activity(CommentAction::Created, &comment("codecov[bot]")).is_none());
        assert!(comment_activity(CommentAction::Other, &comment("ann")).is_none());
    }

    #[test]
    fn review_filtering() {
        let submitted = ReviewAction::Submitted;
        assert!(review_activity(submitted, &review(ReviewState::Approved, None, "ann")).is_some());
        assert!(
            review_activity(
                submitted,
                &review(ReviewState::ChangesRequested, None, "ann")
            )
            .is_some()
        );
        assert!(review_activity(submitted, &review(ReviewState::Commented, None, "ann")).is_none());
        assert!(
            review_activity(
                submitted,
                &review(ReviewState::Commented, Some("  "), "ann")
            )
            .is_none()
        );
        assert!(
            review_activity(
                submitted,
                &review(ReviewState::Commented, Some("nit"), "ann")
            )
            .is_some()
        );
        assert!(
            review_activity(
                submitted,
                &review(ReviewState::Approved, None, "coderabbitai[bot]")
            )
            .is_none()
        );
        assert!(
            review_activity(
                ReviewAction::Other,
                &review(ReviewState::Approved, None, "ann")
            )
            .is_none()
        );
    }

    #[test]
    fn bot_issues_get_no_post() {
        let mut issue = issue("open", None);
        assert!(issue_gets_post(&issue));
        issue.user = user("renovate[bot]");
        assert!(!issue_gets_post(&issue));
    }

    #[test]
    fn recount_targets() {
        let sender = user("fred");
        let issue_event = |action| EventKind::Issue {
            action,
            issue: Box::new(issue("open", None)),
            sender: sender.clone(),
        };
        assert_eq!(recount_target(&issue_event(IssueAction::Opened)), Some(7));
        assert_eq!(recount_target(&issue_event(IssueAction::Closed)), Some(7));
        assert_eq!(recount_target(&issue_event(IssueAction::Labeled)), None);

        let pull_event = |action| EventKind::PullRequest {
            action,
            pull: Box::new(pull("closed", true)),
            sender: sender.clone(),
        };
        assert_eq!(recount_target(&pull_event(PullAction::Closed)), Some(8));
        assert_eq!(recount_target(&pull_event(PullAction::Opened)), None);
        assert_eq!(recount_target(&EventKind::Ping), None);
    }

    #[test]
    fn error_chain_joins_sources() {
        let inner = std::io::Error::other("disk on fire");
        let outer = crate::config::SecretError::Unreadable {
            name: "X",
            path: "/p".into(),
            source: inner,
        };
        assert_eq!(
            error_chain(&outer),
            "X_FILE points at /p, which could not be read: disk on fire"
        );
    }
}
