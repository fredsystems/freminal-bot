//! The HTTP endpoint GitHub delivers webhooks to.
//!
//! The handler only authenticates, decodes and queues. GitHub abandons a
//! delivery after ten seconds, and Discord calls can take longer than that.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use secrecy::{ExposeSecret, SecretString};
use tracing::{debug, info, warn};

use crate::{
    db::Db,
    github::{
        event::{Event, EventKind},
        signature,
    },
    health::Health,
    jobs::{Job, Jobs},
};

/// GitHub caps payloads at 25 MB, but nothing the bot handles is close to it.
const BODY_LIMIT: usize = 5 * 1024 * 1024;

pub const WEBHOOK_PATH: &str = "/github/webhook";

#[derive(Debug, Clone)]
pub struct WebhookState {
    pub secret: Arc<SecretString>,
    pub jobs: Jobs,
    pub db: Db,
    pub health: Arc<Health>,
}

pub fn router(state: WebhookState) -> Router {
    Router::new()
        .route(WEBHOOK_PATH, post(receive))
        .route("/healthz", get(healthz))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(state)
}

/// `ok`, or 503 once the Discord connection has been down too long; probed by
/// the fleet's blackbox exporter.
async fn healthz(State(state): State<WebhookState>) -> (StatusCode, &'static str) {
    if state.health.is_healthy(jiff::Timestamp::now()) {
        (StatusCode::OK, "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "disconnected from Discord")
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

async fn receive(State(state): State<WebhookState>, headers: HeaderMap, body: Bytes) -> StatusCode {
    if let Err(e) = signature::verify(
        state.secret.expose_secret().as_bytes(),
        &body,
        header(&headers, "x-hub-signature-256"),
    ) {
        warn!(reason = %e, "rejected webhook delivery");
        return StatusCode::UNAUTHORIZED;
    }
    let Some(event_name) = header(&headers, "x-github-event") else {
        return StatusCode::BAD_REQUEST;
    };
    let delivery = header(&headers, "x-github-delivery")
        .unwrap_or_default()
        .to_owned();

    let event = match Event::parse(event_name, &body) {
        Ok(event) => event,
        Err(e) => {
            warn!(event = event_name, delivery = %delivery, error = %e, "undecodable webhook payload");
            return StatusCode::BAD_REQUEST;
        }
    };
    match &event.kind {
        EventKind::Ping => {
            info!("GitHub webhook ping received");
            return StatusCode::OK;
        }
        EventKind::Ignored(name) => {
            debug!(event = %name, "ignoring event type");
            return StatusCode::NO_CONTENT;
        }
        _ => {}
    }

    if !delivery.is_empty() {
        match state
            .db
            .record_delivery(delivery.clone(), jiff::Timestamp::now().as_second())
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                debug!(delivery = %delivery, "duplicate delivery");
                return StatusCode::OK;
            }
            Err(e) => warn!(error = %e, "could not record delivery; processing anyway"),
        }
    }

    state
        .health
        .record_webhook(event_name, jiff::Timestamp::now());
    debug!(event = event_name, delivery = %delivery, "queued webhook event");
    match state.jobs.send(Job::Event(Box::new(event))).await {
        Ok(()) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use serde_json::json;
    use tokio::sync::mpsc;
    use tower::ServiceExt;

    use super::*;
    use crate::github::event::fixtures;

    const SECRET: &str = "topsecret";

    fn setup() -> (Router, mpsc::Receiver<Job>) {
        let (jobs, rx) = Jobs::channel(8);
        let state = WebhookState {
            secret: Arc::new(SecretString::from(SECRET)),
            jobs,
            db: Db::open_in_memory().unwrap(),
            health: Arc::new(Health::new(jiff::Timestamp::now()).0),
        };
        (router(state), rx)
    }

    fn delivery(event: &str, id: &str, body: &str, signature: Option<String>) -> Request<Body> {
        let mut request = Request::post(WEBHOOK_PATH)
            .header("x-github-event", event)
            .header("x-github-delivery", id);
        if let Some(signature) = signature {
            request = request.header("x-hub-signature-256", signature);
        }
        request.body(Body::from(body.to_owned())).unwrap()
    }

    fn signed(event: &str, id: &str, body: &str) -> Request<Body> {
        let sig = signature::sign(SECRET.as_bytes(), body.as_bytes());
        delivery(event, id, body, Some(sig))
    }

    fn issue_opened() -> String {
        json!({
            "action": "opened",
            "issue": fixtures::issue(1, "open", None),
            "sender": fixtures::user(1, "a"),
            "repository": fixtures::repository(),
        })
        .to_string()
    }

    #[tokio::test]
    async fn queues_signed_events() {
        let (app, mut rx) = setup();
        let response = app
            .oneshot(signed("issues", "d1", &issue_opened()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let Some(Job::Event(event)) = rx.recv().await else {
            panic!("expected a queued event");
        };
        assert!(matches!(event.kind, EventKind::Issue { .. }));
    }

    #[tokio::test]
    async fn rejects_unsigned_and_forged_deliveries() {
        let (app, mut rx) = setup();
        let body = issue_opened();
        let unsigned = app
            .clone()
            .oneshot(delivery("issues", "d1", &body, None))
            .await
            .unwrap();
        assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
        let forged = delivery(
            "issues",
            "d2",
            &body,
            Some(signature::sign(b"wrong", body.as_bytes())),
        );
        assert_eq!(
            app.oneshot(forged).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn ignores_redeliveries() {
        let (app, mut rx) = setup();
        let body = issue_opened();
        let first = app
            .clone()
            .oneshot(signed("issues", "same", &body))
            .await
            .unwrap();
        let second = app.oneshot(signed("issues", "same", &body)).await.unwrap();
        assert_eq!(first.status(), StatusCode::ACCEPTED);
        assert_eq!(second.status(), StatusCode::OK);
        assert!(rx.recv().await.is_some());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn answers_ping_and_skips_other_events() {
        let (app, mut rx) = setup();
        let ping = app
            .clone()
            .oneshot(signed(
                "ping",
                "p",
                r#"{"zen":"Keep it logically awesome."}"#,
            ))
            .await
            .unwrap();
        assert_eq!(ping.status(), StatusCode::OK);
        let star = app.oneshot(signed("star", "s", "{}")).await.unwrap();
        assert_eq!(star.status(), StatusCode::NO_CONTENT);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn rejects_malformed_payloads() {
        let (app, _rx) = setup();
        let response = app
            .oneshot(signed("issues", "m", r#"{"action":"opened"}"#))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn health_check() {
        let (app, _rx) = setup();
        let response = app
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
}
