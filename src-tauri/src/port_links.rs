//! Port Links managed via `bruny host`. Never probes or fetches Port Link URLs (visiting one
//! can wake a Paused machine and start billing).

use crate::bruny::BrunyCli;
use crate::process;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;
use thiserror::Error;
use url::Url;

const HOST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortLink {
    pub id: Option<String>,
    pub vm_name: String,
    pub port: u16,
    pub url: String,
    pub public: bool,
    pub subdomain: Option<String>,
    pub visits: Option<u64>,
    pub created_at: Option<String>,
}

// Redact `_token=` query secrets so debug logs can never leak a link token.
impl fmt::Debug for PortLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortLink")
            .field("id", &self.id)
            .field("vm_name", &self.vm_name)
            .field("port", &self.port)
            .field("url", &process::redact(&self.url))
            .field("public", &self.public)
            .field("subdomain", &self.subdomain)
            .field("visits", &self.visits)
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Debug, Error)]
pub enum PortLinkError {
    #[error("explicit confirmation is required before making a Port Link public")]
    ConfirmationRequired,
    #[error("{0}")]
    InvalidInput(String),
    #[error("no Port Link found matching \"{0}\"")]
    NotFound(String),
    #[error("{}", process::redact(.0))]
    Cli(String),
    #[error("could not parse Bruny host response: {}", process::redact(.0))]
    Parse(String),
}

#[derive(Deserialize)]
struct RawPortLink {
    #[serde(default)]
    id: Option<String>,
    #[serde(default, alias = "vm", alias = "machine", alias = "machine_name")]
    vm_name: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(alias = "address", alias = "link")]
    url: String,
    #[serde(default, alias = "is_public")]
    public: Option<bool>,
    #[serde(default, alias = "name", alias = "host")]
    subdomain: Option<String>,
    #[serde(default, alias = "visit_count")]
    visits: Option<u64>,
    #[serde(default)]
    created_at: Option<String>,
}

impl RawPortLink {
    fn into_port_link(
        self,
        fallback_vm: &str,
        fallback_port: Option<u16>,
    ) -> Result<PortLink, PortLinkError> {
        let port = self.port.or(fallback_port).ok_or_else(|| {
            PortLinkError::Parse("missing port field in bruny host response".into())
        })?;
        if port == 0 {
            return Err(PortLinkError::Parse("invalid port 0".into()));
        }
        let public = self.public.unwrap_or_else(|| !self.url.contains("_token="));
        let subdomain = self.subdomain.or_else(|| subdomain_from_url(&self.url));
        Ok(PortLink {
            id: self.id,
            vm_name: self.vm_name.unwrap_or_else(|| fallback_vm.to_owned()),
            port,
            url: self.url,
            public,
            subdomain,
            visits: self.visits,
            created_at: self.created_at,
        })
    }
}

/// Lists Port Links for `vm_name` via `bruny host list <MACHINE> --json`.
pub async fn list_port_links(
    cli: &BrunyCli,
    vm_name: &str,
) -> Result<Vec<PortLink>, PortLinkError> {
    let vm = validate_vm_name(vm_name)?;
    let stdout = run_host(cli, ["list", vm, "--json"]).await?;
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let raw: Vec<RawPortLink> = serde_json::from_str(trimmed)
        .map_err(|e| PortLinkError::Parse(format!("{e}: {trimmed}")))?;
    raw.into_iter()
        .map(|entry| entry.into_port_link(vm, None))
        .collect()
}

/// Creates (or returns the existing) token-protected Port Link via `bruny host <MACHINE> <PORT> --json`.
pub async fn create_port_link(
    cli: &BrunyCli,
    vm_name: &str,
    port: u16,
) -> Result<PortLink, PortLinkError> {
    let vm = validate_vm_name(vm_name)?;
    validate_port(port)?;
    let port_str = port.to_string();
    let stdout = run_host(cli, [vm, port_str.as_str(), "--json"]).await?;
    parse_single_link(vm, port, &stdout)
}

/// Removes a Port Link via `bruny host rm <MACHINE> <PORT>`.
pub async fn delete_port_link(
    cli: &BrunyCli,
    vm_name: &str,
    port_or_id: &str,
) -> Result<(), PortLinkError> {
    let vm = validate_vm_name(vm_name)?;
    let port = resolve_port(cli, vm, port_or_id).await?;
    let port_str = port.to_string();
    run_host(cli, ["rm", vm, port_str.as_str()]).await?;
    Ok(())
}

/// Switches a Port Link between public and token-protected.
/// Making a link public requires `confirmed == true`.
pub async fn set_port_link_public(
    cli: &BrunyCli,
    vm_name: &str,
    port_or_id: &str,
    public: bool,
    confirmed: bool,
) -> Result<PortLink, PortLinkError> {
    if public && !confirmed {
        tracing::warn!(
            vm = %process::redact(vm_name),
            target = %process::redact(port_or_id),
            "rejected unconfirmed request to make Port Link public"
        );
        return Err(PortLinkError::ConfirmationRequired);
    }
    let vm = validate_vm_name(vm_name)?;
    let port = resolve_port(cli, vm, port_or_id).await?;
    let port_str = port.to_string();
    let subcommand = if public { "public" } else { "protect" };
    let stdout = run_host(cli, [subcommand, vm, port_str.as_str(), "--json"]).await?;
    let mut link = parse_single_link(vm, port, &stdout)?;
    link.public = public;
    Ok(link)
}

/// Renames a Port Link subdomain via `bruny host rename <MACHINE> <PORT> <NAME> --json` (paid plans).
pub async fn rename_port_link(
    cli: &BrunyCli,
    vm_name: &str,
    port_or_id: &str,
    subdomain: &str,
) -> Result<PortLink, PortLinkError> {
    let vm = validate_vm_name(vm_name)?;
    let name = validate_subdomain(subdomain)?;
    let port = resolve_port(cli, vm, port_or_id).await?;
    let port_str = port.to_string();
    let stdout = run_host(cli, ["rename", vm, port_str.as_str(), name, "--json"]).await?;
    parse_single_link(vm, port, &stdout)
}

async fn run_host<const N: usize>(
    cli: &BrunyCli,
    args: [&str; N],
) -> Result<String, PortLinkError> {
    tracing::debug!(args = ?args, "running bruny host");
    let cmd = cli.background_command("host", args);
    process::run(cmd, "", HOST_TIMEOUT).await.map_err(|e| {
        let msg = process::redact(&e.to_string());
        tracing::warn!(error = %msg, "bruny host failed");
        PortLinkError::Cli(msg)
    })
}

fn parse_single_link(vm_name: &str, port: u16, stdout: &str) -> Result<PortLink, PortLinkError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(PortLinkError::Parse(
            "empty response from bruny host".into(),
        ));
    }
    let raw: RawPortLink = serde_json::from_str(trimmed)
        .map_err(|e| PortLinkError::Parse(format!("{e}: {trimmed}")))?;
    raw.into_port_link(vm_name, Some(port))
}

async fn resolve_port(
    cli: &BrunyCli,
    vm_name: &str,
    port_or_id: &str,
) -> Result<u16, PortLinkError> {
    let target = port_or_id.trim();
    if target.is_empty() {
        return Err(PortLinkError::InvalidInput(
            "port or link ID is required".into(),
        ));
    }
    if let Ok(port) = target.parse::<u16>() {
        validate_port(port)?;
        return Ok(port);
    }
    let links = list_port_links(cli, vm_name).await?;
    links
        .into_iter()
        .find(|link| link.id.as_deref() == Some(target))
        .map(|link| link.port)
        .ok_or_else(|| PortLinkError::NotFound(process::redact(target)))
}

fn validate_vm_name(vm_name: &str) -> Result<&str, PortLinkError> {
    let vm = vm_name.trim();
    if vm.is_empty() || vm.starts_with('-') {
        return Err(PortLinkError::InvalidInput("invalid Machine name".into()));
    }
    Ok(vm)
}

fn validate_port(port: u16) -> Result<(), PortLinkError> {
    if port == 0 {
        return Err(PortLinkError::InvalidInput(
            "port must be between 1 and 65535".into(),
        ));
    }
    Ok(())
}

fn validate_subdomain(subdomain: &str) -> Result<&str, PortLinkError> {
    let name = subdomain.trim();
    let valid_len = (3..=40).contains(&name.len());
    let valid_chars = name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid_len || !valid_chars {
        return Err(PortLinkError::InvalidInput(
            "subdomain must be 3 to 40 lowercase letters, digits, or hyphens".into(),
        ));
    }
    Ok(name)
}

fn subdomain_from_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?;
    let sub = host.strip_suffix(".bruny.link")?;
    (!sub.is_empty()).then(|| sub.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_redacts_token() {
        let link = PortLink {
            id: Some("lnk-1".into()),
            vm_name: "calm-otter".into(),
            port: 3000,
            url: "https://calm-otter-7k2q.bruny.link?_token=super_secret".into(),
            public: false,
            subdomain: Some("calm-otter-7k2q".into()),
            visits: Some(3),
            created_at: None,
        };
        let rendered = format!("{link:?}");
        assert!(!rendered.contains("super_secret"));
        assert!(rendered.contains("_token=[REDACTED]"));
    }

    #[test]
    fn parse_error_redacts_token() {
        let err = parse_single_link(
            "calm-otter",
            3000,
            "not json https://calm-otter-7k2q.bruny.link?_token=leaked_tok",
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("leaked_tok"));
        assert!(msg.contains("_token=[REDACTED]"));
    }

    #[test]
    fn validates_subdomain_against_bruny_rules() {
        assert_eq!(validate_subdomain("my-app-1").unwrap(), "my-app-1");
        assert!(validate_subdomain("ab").is_err());
        assert!(validate_subdomain("UpperCase").is_err());
        assert!(validate_subdomain("bad_name").is_err());
        assert!(validate_subdomain(&"a".repeat(41)).is_err());
    }

    #[test]
    fn extracts_subdomain_from_bruny_link_url() {
        assert_eq!(
            subdomain_from_url("https://calm-otter-7k2q.bruny.link?_token=abc").as_deref(),
            Some("calm-otter-7k2q")
        );
        assert_eq!(subdomain_from_url("https://example.com"), None);
    }
}
