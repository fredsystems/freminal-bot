//! GitHub REST access, authenticated as the GitHub App's installation on the
//! followed repository.

use std::time::Duration;

use octocrab::{
    Octocrab,
    models::AppId,
    secrecy::{ExposeSecret, SecretString},
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{sync::Mutex, time::Instant};

use super::{
    device::{self, DeviceCodes, DeviceFlowError, PollResponse},
    model::{Issue, PullRequest, Release, SearchCount, User},
};
use crate::{config::RepoName, roles::ContributionStats};

/// GitHub allows 30 search requests a minute; one every 2.1 s stays under it.
const SEARCH_SPACING: Duration = Duration::from_millis(2100);
const PAGE_SIZE: usize = 100;
/// Reconciliation only needs the newest releases on each track.
const RELEASE_WINDOW: &str = "30";

#[derive(Debug, thiserror::Error)]
pub enum GitHubError {
    #[error("the GitHub App private key is not a valid RSA PEM key")]
    InvalidKey(#[source] octocrab::jsonwebtoken::errors::Error),
    #[error("GitHub API request failed")]
    Api(#[from] octocrab::Error),
}

impl GitHubError {
    /// The item is gone (deleted or transferred) rather than unreachable.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        match self {
            Self::Api(octocrab::Error::GitHub { source, .. }) => {
                matches!(source.status_code.as_u16(), 404 | 410)
            }
            _ => false,
        }
    }
}

#[derive(Debug)]
pub struct GitHub {
    api: Octocrab,
    web: Octocrab,
    repo: RepoName,
    client_id: SecretString,
    last_search: Mutex<Option<Instant>>,
}

#[derive(Serialize)]
struct DeviceCodeRequest<'a> {
    client_id: &'a str,
}

#[derive(Serialize)]
struct DevicePollRequest<'a> {
    client_id: &'a str,
    device_code: &'a str,
    grant_type: &'static str,
}

impl GitHub {
    /// Authenticates as the App and then as its installation on `repo`.
    ///
    /// # Errors
    ///
    /// Fails when the key is invalid, or the App is not installed on `repo`.
    pub async fn connect(
        app_id: u64,
        private_key: &SecretString,
        repo: RepoName,
        client_id: String,
    ) -> Result<Self, GitHubError> {
        let key = octocrab::EncodingKey::from_rsa_pem(private_key.expose_secret().as_bytes())
            .map_err(GitHubError::InvalidKey)?;
        let app = Octocrab::builder().app(AppId(app_id), key).build()?;
        let installation = app
            .apps()
            .get_repository_installation(&repo.owner, &repo.name)
            .await?;
        let api = app.installation(installation.id)?;
        let web = Octocrab::builder()
            .base_uri("https://github.com")?
            // The OAuth endpoints answer form-encoded unless JSON is asked for.
            .add_header(http::header::ACCEPT, "application/json".to_owned())
            .build()?;
        Ok(Self {
            api,
            web,
            repo,
            client_id: SecretString::from(client_id),
            last_search: Mutex::new(None),
        })
    }

    #[must_use]
    pub const fn repo(&self) -> &RepoName {
        &self.repo
    }

    async fn get<R: DeserializeOwned, P: Serialize + Sync + ?Sized>(
        &self,
        route: &str,
        params: Option<&P>,
    ) -> Result<R, GitHubError> {
        Ok(self.api.get(route, params).await?)
    }

    async fn get_all<R: DeserializeOwned>(
        &self,
        route: &str,
        params: &[(&str, &str)],
    ) -> Result<Vec<R>, GitHubError> {
        let per_page = PAGE_SIZE.to_string();
        let mut out = Vec::new();
        for page in 1usize.. {
            let page_str = page.to_string();
            let mut query: Vec<(&str, &str)> = params.to_vec();
            query.push(("per_page", &per_page));
            query.push(("page", &page_str));
            let batch: Vec<R> = self.get(route, Some(&query)).await?;
            let done = batch.len() < PAGE_SIZE;
            out.extend(batch);
            if done {
                break;
            }
        }
        Ok(out)
    }

    /// Every open issue, excluding pull requests.
    ///
    /// # Errors
    ///
    /// Fails on any API error.
    pub async fn open_issues(&self) -> Result<Vec<Issue>, GitHubError> {
        let route = format!("/repos/{}/issues", self.repo);
        let issues: Vec<Issue> = self.get_all(&route, &[("state", "open")]).await?;
        Ok(issues
            .into_iter()
            .filter(|i| !i.is_pull_request())
            .collect())
    }

    /// Every open pull request.
    ///
    /// # Errors
    ///
    /// Fails on any API error.
    pub async fn open_pulls(&self) -> Result<Vec<PullRequest>, GitHubError> {
        let route = format!("/repos/{}/pulls", self.repo);
        self.get_all(&route, &[("state", "open")]).await
    }

    /// # Errors
    ///
    /// Fails on any API error; [`GitHubError::is_not_found`] identifies a
    /// deleted or transferred issue.
    pub async fn issue(&self, number: u64) -> Result<Issue, GitHubError> {
        self.get(
            &format!("/repos/{}/issues/{number}", self.repo),
            None::<&()>,
        )
        .await
    }

    /// # Errors
    ///
    /// Fails on any API error.
    pub async fn pull(&self, number: u64) -> Result<PullRequest, GitHubError> {
        self.get(&format!("/repos/{}/pulls/{number}", self.repo), None::<&()>)
            .await
    }

    /// The most recent releases, newest first.
    ///
    /// # Errors
    ///
    /// Fails on any API error.
    pub async fn recent_releases(&self) -> Result<Vec<Release>, GitHubError> {
        self.get(
            &format!("/repos/{}/releases", self.repo),
            Some(&[("per_page", RELEASE_WINDOW)]),
        )
        .await
    }

    /// Looks a user up by their immutable numeric ID (logins can change).
    ///
    /// # Errors
    ///
    /// Fails on any API error.
    pub async fn user_by_id(&self, id: u64) -> Result<User, GitHubError> {
        self.get(&format!("/user/{id}"), None::<&()>).await
    }

    async fn search_count(&self, query: &str) -> Result<u32, GitHubError> {
        {
            let mut last = self.last_search.lock().await;
            if let Some(previous) = *last {
                tokio::time::sleep_until(previous + SEARCH_SPACING).await;
            }
            *last = Some(Instant::now());
        }
        let result: SearchCount = self
            .get("/search/issues", Some(&[("q", query), ("per_page", "1")]))
            .await?;
        Ok(result.total_count)
    }

    /// Counts a user's contributions to the followed repository.
    ///
    /// # Errors
    ///
    /// Fails on any API error.
    pub async fn contribution_stats(&self, login: &str) -> Result<ContributionStats, GitHubError> {
        let queries = contribution_queries(&self.repo, login);
        Ok(ContributionStats {
            reported: self.search_count(&queries.reported).await?,
            completed: self.search_count(&queries.completed).await?,
            merged: self.search_count(&queries.merged).await?,
        })
    }

    /// Starts a device flow. The returned user code is shown to the user.
    ///
    /// # Errors
    ///
    /// Fails when GitHub rejects the client ID (for example, device flow is not
    /// enabled on the App).
    pub async fn start_device_flow(&self) -> Result<DeviceCodes, DeviceFlowError> {
        self.web
            .post(
                "/login/device/code",
                Some(&DeviceCodeRequest {
                    client_id: self.client_id.expose_secret(),
                }),
            )
            .await
            .map_err(|e| DeviceFlowError::Transport(e.to_string()))
    }

    /// Waits for the user to approve the device flow, then returns the GitHub
    /// account that approved it. The user token is used once and dropped.
    ///
    /// # Errors
    ///
    /// Fails when the user declines, the code expires, or GitHub errors.
    pub async fn complete_device_flow(&self, codes: &DeviceCodes) -> Result<User, DeviceFlowError> {
        let token = device::wait_for_token(codes, || async {
            self.web
                .post::<_, PollResponse>(
                    "/login/oauth/access_token",
                    Some(&DevicePollRequest {
                        client_id: self.client_id.expose_secret(),
                        device_code: &codes.device_code,
                        grant_type: "urn:ietf:params:oauth:grant-type:device_code",
                    }),
                )
                .await
                .map_err(|e| DeviceFlowError::Transport(e.to_string()))
        })
        .await?;
        let as_user = Octocrab::builder()
            .user_access_token(token)
            .build()
            .map_err(|e| DeviceFlowError::Transport(e.to_string()))?;
        as_user
            .get("/user", None::<&()>)
            .await
            .map_err(|e| DeviceFlowError::Transport(e.to_string()))
    }
}

/// The three search queries behind [`ContributionStats`].
#[derive(Debug, PartialEq, Eq)]
pub struct ContributionQueries {
    pub reported: String,
    pub completed: String,
    pub merged: String,
}

#[must_use]
pub fn contribution_queries(repo: &RepoName, login: &str) -> ContributionQueries {
    ContributionQueries {
        reported: format!("repo:{repo} is:issue author:{login} -reason:\"not planned\""),
        completed: format!("repo:{repo} is:issue author:{login} reason:completed"),
        merged: format!("repo:{repo} is:pr author:{login} is:merged"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_scope_to_repo_and_author() {
        let repo: RepoName = "fredsystems/freminal".parse().unwrap();
        let queries = contribution_queries(&repo, "octocat");
        assert_eq!(
            queries.reported,
            "repo:fredsystems/freminal is:issue author:octocat -reason:\"not planned\""
        );
        assert_eq!(
            queries.completed,
            "repo:fredsystems/freminal is:issue author:octocat reason:completed"
        );
        assert_eq!(
            queries.merged,
            "repo:fredsystems/freminal is:pr author:octocat is:merged"
        );
    }
}
