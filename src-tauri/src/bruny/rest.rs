//! Bruny's REST API. Nothing here wakes a machine.

use super::auth::Credentials;
use chrono::{DateTime, Utc};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use thiserror::Error;

/// Longer than the 20s Bruny holds an answer for `?wait=20`.
const TIMEOUT: Duration = Duration::from_secs(40);

#[derive(Debug, Error)]
pub enum BrunyApiError {
    #[error("Bruny did not accept the API key")]
    Unauthorized,
    #[error("Bruny asked to slow down")]
    RateLimited { retry_after: Option<Duration> },
    #[error("Bruny answered {status}")]
    Status { status: StatusCode, body: String },
    #[error("could not reach Bruny")]
    Http(#[from] reqwest::Error),
    #[error("Bruny sent an answer t3bruny does not understand")]
    Decode(#[from] serde_json::Error),
}

/// A machine as `GET /v1/vms` and `bruny list --json` give it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Vm {
    pub id: String,
    pub name: String,
    pub region: String,
    pub plan: String,
    pub image: String,
    /// What it is heading for; differs from `status` while it changes.
    pub desired_state: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub locked: bool,
    /// Its own idle time: `None` is the account's default, 0 is never.
    pub idle_pause_minutes: Option<u32>,
    pub auto_wake: Option<bool>,
    #[serde(default)]
    pub effective_idle_pause_minutes: u32,
    #[serde(default)]
    pub effective_auto_wake: bool,
    pub paused_reason: Option<String>,
    pub deep_sleep_until: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PowerState {
    Running,
    /// `stopped/stopped`: memory and disk kept, nothing billed.
    Paused,
    Waking,
    Pausing,
    /// Anything else, such as being created, deleted or failed; `status` has the word for it.
    Other,
}

impl BrunyApiError {
    /// How long Bruny asked to be left alone.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimited { retry_after } => *retry_after,
            _ => None,
        }
    }

    /// Whether asking again may well succeed.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::RateLimited { .. } | Self::Http(_) => true,
            Self::Status { status, .. } => status.is_server_error(),
            _ => false,
        }
    }

    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// What Bruny wrote for a person to read, such as why it refused.
    pub fn message(&self) -> Option<String> {
        let Self::Status { body, .. } = self else {
            return None;
        };
        let body: serde_json::Value = serde_json::from_str(body).ok()?;
        Some(body["error"]["message"].as_str()?.to_owned())
    }
}

impl Vm {
    pub fn power_state(&self) -> PowerState {
        match (self.desired_state.as_str(), self.status.as_str()) {
            ("running", "running") => PowerState::Running,
            ("stopped", "stopped") => PowerState::Paused,
            ("running", "stopped" | "starting" | "resuming") => PowerState::Waking,
            ("stopped", "running" | "stopping" | "pausing") => PowerState::Pausing,
            _ => PowerState::Other,
        }
    }
}

/// One entry of the account's activity.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BrunyEvent {
    pub id: String,
    /// Such as `vm.start`, `vm.stop.succeeded` or `snapshot.create`.
    pub action: String,
    pub actor_type: String,
    pub target_type: String,
    pub target_id: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Depends on the action. Holds whole command lines for `vm.exec`, so it is never logged.
    #[serde(default)]
    pub metadata: serde_json::Value,
}

/// A page of a list; `next_cursor` asks for the one after it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

pub struct BrunyRestClient {
    http: reqwest::Client,
    credentials: Credentials,
}

impl BrunyRestClient {
    pub fn new(credentials: Credentials) -> Result<Self, BrunyApiError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("t3bruny/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            .build()?;
        Ok(Self { http, credentials })
    }

    pub fn credentials(&self) -> &Credentials {
        &self.credentials
    }

    /// Every machine on the account.
    pub async fn list_vms(&self) -> Result<Vec<Vm>, BrunyApiError> {
        let mut vms = Vec::new();
        let mut cursor = None;
        loop {
            let page = self.page("vms", cursor.as_deref()).await?;
            vms.extend(page.items);
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(vms);
            }
        }
    }

    pub async fn get_vm(&self, id: &str) -> Result<Vm, BrunyApiError> {
        self.send(self.get(&format!("vms/{}", urlencoding::encode(id))))
            .await
    }

    /// A page of the account's activity, newest first. `events::EventsHub` is what polls it.
    pub async fn events(&self, cursor: Option<&str>) -> Result<Page<BrunyEvent>, BrunyApiError> {
        self.page("events", cursor).await
    }

    async fn page<T: DeserializeOwned>(
        &self,
        path: &str,
        cursor: Option<&str>,
    ) -> Result<Page<T>, BrunyApiError> {
        self.send(self.get(path).query(&cursor.map(|c| [("cursor", c)])))
            .await
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    pub(super) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let base = self.credentials.base_url.trim_end_matches('/');
        self.http.request(method, format!("{base}/v1/{path}"))
    }

    pub(super) async fn send<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
    ) -> Result<T, BrunyApiError> {
        let response = request
            .bearer_auth(&self.credentials.api_key)
            .send()
            .await?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .map(Duration::from_secs);
        let body = response.text().await?;
        match status {
            // Some actions answer with no body at all.
            _ if status.is_success() && body.is_empty() => Ok(serde_json::from_str("null")?),
            _ if status.is_success() => Ok(serde_json::from_str(&body)?),
            StatusCode::UNAUTHORIZED => Err(BrunyApiError::Unauthorized),
            StatusCode::TOO_MANY_REQUESTS => Err(BrunyApiError::RateLimited { retry_after }),
            _ => Err(BrunyApiError::Status { status, body }),
        }
    }
}
