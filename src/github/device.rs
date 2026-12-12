//! GitHub's OAuth device flow, used by `/link` to prove a Discord user owns a
//! GitHub account without the bot needing a web page or redirect URL.
//!
//! octocrab ships a poller, but it cannot decode the `expired_token` and
//! `access_denied` replies, so the poll response is decoded here.

use std::time::Duration;

use serde::Deserialize;

/// Codes returned when a device flow starts.
#[derive(Debug, Clone, Deserialize)]
pub struct DeviceCodes {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// One poll of `POST /login/oauth/access_token`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum PollResponse {
    Token { access_token: String },
    Error { error: String },
}

/// What a poll result means for the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    Authorized(String),
    Pending,
    /// GitHub asked the caller to poll less often.
    SlowDown,
    Expired,
    Denied,
    Failed(String),
}

impl From<PollResponse> for PollOutcome {
    fn from(response: PollResponse) -> Self {
        match response {
            PollResponse::Token { access_token } => Self::Authorized(access_token),
            PollResponse::Error { error } => match error.as_str() {
                "authorization_pending" => Self::Pending,
                "slow_down" => Self::SlowDown,
                "expired_token" => Self::Expired,
                "access_denied" => Self::Denied,
                _ => Self::Failed(error),
            },
        }
    }
}

/// Why a device flow ended without a token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeviceFlowError {
    #[error("the code expired before it was entered")]
    Expired,
    #[error("the request was declined on GitHub")]
    Denied,
    #[error("GitHub rejected the device flow: {0}")]
    Rejected(String),
    #[error("could not reach GitHub: {0}")]
    Transport(String),
}

/// Polling cadence: GitHub's interval, plus five seconds per `slow_down`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollSchedule {
    interval: Duration,
    remaining: Duration,
}

impl PollSchedule {
    #[must_use]
    pub fn new(codes: &DeviceCodes) -> Self {
        Self {
            interval: Duration::from_secs(codes.interval.max(1)),
            remaining: Duration::from_secs(codes.expires_in),
        }
    }

    /// Consumes one wait. Returns `None` once the codes have expired.
    pub fn next_wait(&mut self) -> Option<Duration> {
        if self.remaining < self.interval {
            return None;
        }
        self.remaining -= self.interval;
        Some(self.interval)
    }

    pub fn slow_down(&mut self) {
        self.interval += Duration::from_secs(5);
    }
}

/// Polls until the user authorizes, declines, or the codes expire.
///
/// `poll` performs one request; it is a parameter so the loop is testable.
///
/// # Errors
///
/// Fails when the user declines, the codes expire, or GitHub rejects the flow.
pub async fn wait_for_token<F, Fut>(
    codes: &DeviceCodes,
    mut poll: F,
) -> Result<String, DeviceFlowError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<PollResponse, DeviceFlowError>>,
{
    let mut schedule = PollSchedule::new(codes);
    while let Some(wait) = schedule.next_wait() {
        tokio::time::sleep(wait).await;
        match PollOutcome::from(poll().await?) {
            PollOutcome::Authorized(token) => return Ok(token),
            PollOutcome::Pending => {}
            PollOutcome::SlowDown => schedule.slow_down(),
            PollOutcome::Expired => return Err(DeviceFlowError::Expired),
            PollOutcome::Denied => return Err(DeviceFlowError::Denied),
            PollOutcome::Failed(reason) => return Err(DeviceFlowError::Rejected(reason)),
        }
    }
    Err(DeviceFlowError::Expired)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    use super::*;

    fn codes(interval: u64, expires_in: u64) -> DeviceCodes {
        DeviceCodes {
            device_code: "dc".into(),
            user_code: "ABCD-1234".into(),
            verification_uri: "https://github.com/login/device".into(),
            expires_in,
            interval,
        }
    }

    fn scripted(
        replies: Vec<&str>,
    ) -> impl FnMut() -> std::future::Ready<Result<PollResponse, DeviceFlowError>> {
        let queue: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(replies.into_iter().map(str::to_owned).collect()));
        move || {
            let next = queue.lock().unwrap().pop_front().unwrap();
            std::future::ready(Ok(serde_json::from_str(&next).unwrap()))
        }
    }

    #[test]
    fn decodes_every_documented_reply() {
        let cases = [
            (
                r#"{"access_token":"t","token_type":"bearer","scope":""}"#,
                PollOutcome::Authorized("t".into()),
            ),
            (r#"{"error":"authorization_pending"}"#, PollOutcome::Pending),
            (
                r#"{"error":"slow_down","interval":10}"#,
                PollOutcome::SlowDown,
            ),
            (r#"{"error":"expired_token"}"#, PollOutcome::Expired),
            (r#"{"error":"access_denied"}"#, PollOutcome::Denied),
            (
                r#"{"error":"incorrect_client_credentials"}"#,
                PollOutcome::Failed("incorrect_client_credentials".into()),
            ),
        ];
        for (json, expected) in cases {
            let response: PollResponse = serde_json::from_str(json).unwrap();
            assert_eq!(PollOutcome::from(response), expected, "{json}");
        }
    }

    #[test]
    fn schedule_stops_at_expiry_and_backs_off() {
        let mut schedule = PollSchedule::new(&codes(5, 12));
        assert_eq!(schedule.next_wait(), Some(Duration::from_secs(5)));
        schedule.slow_down();
        assert_eq!(schedule.next_wait(), None, "10s wait exceeds the 7s left");
    }

    #[tokio::test(start_paused = true)]
    async fn waits_through_pending_and_slow_down() {
        let poll = scripted(vec![
            r#"{"error":"authorization_pending"}"#,
            r#"{"error":"slow_down"}"#,
            r#"{"access_token":"tok"}"#,
        ]);
        assert_eq!(wait_for_token(&codes(5, 900), poll).await, Ok("tok".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn reports_denial_and_expiry() {
        let denied = scripted(vec![r#"{"error":"access_denied"}"#]);
        assert_eq!(
            wait_for_token(&codes(5, 900), denied).await,
            Err(DeviceFlowError::Denied)
        );
        let pending_forever = scripted(vec![r#"{"error":"authorization_pending"}"#; 3]);
        assert_eq!(
            wait_for_token(&codes(5, 15), pending_forever).await,
            Err(DeviceFlowError::Expired)
        );
    }
}
