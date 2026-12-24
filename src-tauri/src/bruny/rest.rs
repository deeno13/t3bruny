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

/// One timestamped utilization sample (percentage `0..=100` when available).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricPoint {
    pub timestamp: Option<DateTime<Utc>>,
    pub value: f64,
}

/// 15-minute VM utilization telemetry from `GET /v1/vms/{id}/metrics`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VmMetrics {
    pub cpu: Vec<MetricPoint>,
    pub ram: Vec<MetricPoint>,
    pub disk: Vec<MetricPoint>,
}

/// A place machines run in. Like `Plan` and `Image`, only `catalog::CatalogCache` asks for it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Region {
    pub id: String,
    pub name: String,
    pub available: bool,
}

/// A machine size.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub id: String,
    pub name: String,
    pub vcpus: Option<u32>,
    #[serde(alias = "memory_mb")]
    pub memory_mb: u64,
    #[serde(alias = "disk_gb")]
    pub disk_gb: u64,
    pub available: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Image {
    pub id: String,
    pub name: String,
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

    /// 15-minute CPU, RAM, and Disk telemetry for one machine. Never wakes it.
    pub async fn get_vm_metrics(&self, vm_id: &str) -> Result<VmMetrics, BrunyApiError> {
        let encoded = urlencoding::encode(vm_id);
        let value: serde_json::Value = self
            .send(self.get(&format!("vms/{encoded}/metrics")))
            .await?;
        Ok(parse_vm_metrics(&value))
    }

    pub async fn regions(&self) -> Result<Vec<Region>, BrunyApiError> {
        Ok(self.page("regions", None).await?.items)
    }

    /// Machine sizes.
    pub async fn plans(&self) -> Result<Vec<Plan>, BrunyApiError> {
        Ok(self.page("plans", None).await?.items)
    }

    pub async fn images(&self) -> Result<Vec<Image>, BrunyApiError> {
        Ok(self.page("images", None).await?.items)
    }

    /// The signed-in account, as `bruny whoami` reads it.
    pub async fn me(&self) -> Result<serde_json::Value, BrunyApiError> {
        self.send(self.get("me")).await
    }

    /// Sets the machine's own idle time: `null` is the account's default and 0 is never.
    pub async fn patch_idle_pause(
        &self,
        vm_id: &str,
        idle_pause_minutes: Option<u32>,
    ) -> Result<(), BrunyApiError> {
        let path = format!("vms/{}", urlencoding::encode(vm_id));
        let request = self
            .request(Method::PATCH, &path)
            .json(&serde_json::json!({ "idle_pause_minutes": idle_pause_minutes }));
        self.send::<serde::de::IgnoredAny>(request).await.map(drop)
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

/// Parses `GET /v1/vms/{id}/metrics` resiliently across series-map and sample-array shapes.
fn parse_vm_metrics(value: &serde_json::Value) -> VmMetrics {
    let root = value
        .get("metrics")
        .or_else(|| value.get("series"))
        .unwrap_or(value);

    // Shape 1: `{ "cpu": [...], "memory"|"ram": [...], "disk": [...] }`
    if let Some(obj) = root.as_object() {
        let cpu = parse_series(obj.get("cpu").or_else(|| obj.get("cpu_percent")));
        let ram = parse_series(
            obj.get("ram")
                .or_else(|| obj.get("memory"))
                .or_else(|| obj.get("mem"))
                .or_else(|| obj.get("memory_percent")),
        );
        let disk = parse_series(obj.get("disk").or_else(|| obj.get("disk_percent")));
        if !cpu.is_empty() || !ram.is_empty() || !disk.is_empty() {
            return VmMetrics { cpu, ram, disk };
        }
    }

    // Shape 2: array of combined samples (top-level or under `points`/`samples`/`items`/`data`).
    let samples = root.as_array().or_else(|| {
        ["points", "samples", "items", "data"]
            .iter()
            .find_map(|key| root.get(*key).and_then(serde_json::Value::as_array))
    });
    let mut metrics = VmMetrics::default();
    let Some(samples) = samples else {
        return metrics;
    };
    for sample in samples {
        let Some(obj) = sample.as_object() else {
            continue;
        };
        let timestamp = parse_timestamp(obj);
        if let Some(v) = extract_percent(
            obj.get("cpu")
                .or_else(|| obj.get("cpu_pct"))
                .or_else(|| obj.get("cpu_percent"))
                .or_else(|| obj.get("cpuPercent")),
        ) {
            metrics.cpu.push(MetricPoint {
                timestamp,
                value: v,
            });
        }
        if let Some(v) = extract_percent(
            obj.get("ram")
                .or_else(|| obj.get("ram_pct"))
                .or_else(|| obj.get("ram_percent"))
                .or_else(|| obj.get("memory"))
                .or_else(|| obj.get("memory_pct"))
                .or_else(|| obj.get("memory_percent"))
                .or_else(|| obj.get("mem"))
                .or_else(|| obj.get("mem_pct")),
        )
        .or_else(|| percent_of_bytes(obj, "mem"))
        {
            metrics.ram.push(MetricPoint {
                timestamp,
                value: v,
            });
        }
        if let Some(v) = extract_percent(
            obj.get("disk")
                .or_else(|| obj.get("disk_pct"))
                .or_else(|| obj.get("disk_percent"))
                .or_else(|| obj.get("diskPercent")),
        )
        .or_else(|| percent_of_bytes(obj, "disk"))
        {
            metrics.disk.push(MetricPoint {
                timestamp,
                value: v,
            });
        }
    }
    metrics
}

fn parse_series(value: Option<&serde_json::Value>) -> Vec<MetricPoint> {
    let Some(items) = value.and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            if let Some(n) = item.as_f64().filter(|n| n.is_finite()) {
                return Some(MetricPoint {
                    timestamp: None,
                    value: n,
                });
            }
            let obj = item.as_object()?;
            let val = extract_percent(
                obj.get("value")
                    .or_else(|| obj.get("v"))
                    .or_else(|| obj.get("pct"))
                    .or_else(|| obj.get("percent"))
                    .or_else(|| obj.get("usage"))
                    .or(Some(item)),
            )?;
            Some(MetricPoint {
                timestamp: parse_timestamp(obj),
                value: val,
            })
        })
        .collect()
}

fn extract_percent(value: Option<&serde_json::Value>) -> Option<f64> {
    let value = value?;
    if let Some(n) = value.as_f64().filter(|n| n.is_finite()) {
        return Some(n);
    }
    let obj = value.as_object()?;
    if let Some(pct) = obj
        .get("percent")
        .or_else(|| obj.get("pct"))
        .or_else(|| obj.get("usage"))
        .and_then(serde_json::Value::as_f64)
        .filter(|n| n.is_finite())
    {
        return Some(pct);
    }
    percent_of(obj.get("used"), obj.get("total"))
}

/// Bruny sends memory and disk as `<name>_used_bytes` and `<name>_total_bytes`.
fn percent_of_bytes(
    sample: &serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Option<f64> {
    percent_of(
        sample.get(&format!("{name}_used_bytes")),
        sample.get(&format!("{name}_total_bytes")),
    )
}

fn percent_of(used: Option<&serde_json::Value>, total: Option<&serde_json::Value>) -> Option<f64> {
    let (used, total) = (used?.as_f64()?, total?.as_f64()?);
    if used.is_finite() && total.is_finite() && total > 0.0 {
        Some((used / total) * 100.0)
    } else {
        None
    }
}

fn parse_timestamp(obj: &serde_json::Map<String, serde_json::Value>) -> Option<DateTime<Utc>> {
    let raw = obj
        .get("timestamp")
        .or_else(|| obj.get("ts"))
        .or_else(|| obj.get("t"))
        .or_else(|| obj.get("time"))?;
    if let Some(s) = raw.as_str() {
        return DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.with_timezone(&Utc));
    }
    let n = raw.as_i64()?;
    // Handle Unix milliseconds vs seconds.
    if n > 1_000_000_000_000 {
        DateTime::from_timestamp_millis(n)
    } else {
        DateTime::from_timestamp(n, 0)
    }
}
