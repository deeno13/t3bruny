//! Registering the server in each coding agent's user config, leaving the rest of the file as it
//! was.

use crate::paths::AppPaths;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, InlineTable, Item, Table, TomlError};

/// What the server is called, in every config.
pub const NAME: &str = "t3bruny";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Client {
    ClaudeCode,
    Codex,
    Antigravity,
}

const CLIENTS: [Client; 3] = [Client::ClaudeCode, Client::Codex, Client::Antigravity];

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientStatus {
    pub client: Client,
    /// Whether its config points at the endpoint served now and has its token.
    pub registered: bool,
    /// Why its config cannot be read.
    pub error: Option<String>,
}

pub struct ClientConfigs {
    home: PathBuf,
    /// The `Authorization` header the server asks for.
    authorization: String,
}

impl ClientConfigs {
    pub fn new(paths: &AppPaths, token: String) -> Self {
        Self {
            home: paths.home_dir().to_owned(),
            authorization: format!("Bearer {token}"),
        }
    }

    pub fn path(&self, client: Client) -> PathBuf {
        match client {
            Client::ClaudeCode => self.home.join(".claude.json"),
            Client::Codex => self.home.join(".codex/config.toml"),
            Client::Antigravity => {
                let gemini = self.home.join(".gemini");
                let current = gemini.join("config/mcp_config.json");
                // Where Antigravity kept it before moving to `config`.
                let former = gemini.join("antigravity/mcp_config.json");
                if former.exists() && !current.exists() {
                    former
                } else {
                    current
                }
            }
        }
    }

    pub fn status(&self, endpoint: &str) -> Vec<ClientStatus> {
        let status = |client| match self.registered(client, endpoint) {
            Ok(registered) => ClientStatus {
                client,
                registered,
                error: None,
            },
            Err(e) => ClientStatus {
                client,
                registered: false,
                error: Some(format!("{e:#}")),
            },
        };
        CLIENTS.into_iter().map(status).collect()
    }

    pub fn registered(&self, client: Client, endpoint: &str) -> Result<bool> {
        let path = self.path(client);
        let text = read(&path)?;
        if client == Client::Codex {
            let config = parse_toml(&path, &text)?;
            let server = config
                .get("mcp_servers")
                .and_then(|servers| servers.get(NAME));
            let url = server.and_then(|server| server.get("url"));
            let authorization = server
                .and_then(|server| server.get("http_headers"))
                .and_then(|headers| headers.get("Authorization"));
            return Ok(url.and_then(Item::as_str) == Some(endpoint)
                && authorization.and_then(Item::as_str) == Some(&self.authorization));
        }
        let config = parse_json(&path, &text)?;
        let server = &config["mcpServers"][NAME];
        Ok(entry(client, endpoint)
            .iter()
            .all(|(key, value)| server.get(key) == Some(value))
            && server["headers"]["Authorization"] == self.authorization)
    }

    /// Writes nothing when the client is registered already, and never over a file it cannot
    /// make sense of.
    pub fn register(&self, client: Client, endpoint: &str) -> Result<()> {
        if self.registered(client, endpoint)? {
            return Ok(());
        }
        let path = self.path(client);
        let text = read(&path)?;
        let next = if client == Client::Codex {
            with_toml_server(parse_toml(&path, &text)?, endpoint, &self.authorization)
        } else {
            let config = parse_json(&path, &text)?;
            with_json_server(config, client, endpoint, &self.authorization).map(|mut next| {
                if text.ends_with('\n') {
                    next.push('\n');
                }
                next
            })
        };
        let next = next.with_context(|| format!("could not change {}", path.display()))?;
        replace(&path, next.as_bytes())
            .with_context(|| format!("could not write {}", path.display()))
    }
}

/// What a JSON config says of this server, besides its headers.
fn entry(client: Client, endpoint: &str) -> Map<String, Value> {
    let entry = match client {
        Client::Antigravity => json!({ "serverUrl": endpoint }),
        _ => json!({ "type": "http", "url": endpoint }),
    };
    entry.as_object().cloned().unwrap_or_default()
}

/// The file's text, empty if there is none yet.
fn read(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
    }
}

fn parse_json(path: &Path, text: &str) -> Result<Value> {
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(text).with_context(|| format!("{} is not valid JSON", path.display()))
}

fn parse_toml(path: &Path, text: &str) -> Result<DocumentMut> {
    // Only the message: the whole error quotes the line, which may have the token.
    text.parse().map_err(|e: TomlError| {
        let why = e.message();
        anyhow!("{} is not valid TOML: {why}", path.display())
    })
}

fn with_json_server(
    mut config: Value,
    client: Client,
    endpoint: &str,
    authorization: &str,
) -> Result<String> {
    let servers = config
        .as_object_mut()
        .context("it is not a JSON object")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("`mcpServers` is not an object")?;
    let server = servers
        .entry(NAME)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("`mcpServers.t3bruny` is not an object")?;
    // What would make the client start or reach something else instead.
    server.retain(|key, _| {
        !matches!(
            key.as_str(),
            "command" | "args" | "env" | "url" | "httpUrl" | "serverUrl" | "headersHelper"
        )
    });
    server.extend(entry(client, endpoint));
    server
        .entry("headers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("`mcpServers.t3bruny.headers` is not an object")?
        .insert("Authorization".into(), authorization.into());
    Ok(serde_json::to_string_pretty(&config)?)
}

fn with_toml_server(
    mut config: DocumentMut,
    endpoint: &str,
    authorization: &str,
) -> Result<String> {
    let servers = config.entry("mcp_servers").or_insert_with(|| {
        let mut table = Table::new();
        // So there is no empty `[mcp_servers]` header of its own.
        table.set_implicit(true);
        Item::Table(table)
    });
    let inline = servers.is_inline_table();
    let server = servers
        .as_table_like_mut()
        .context("`mcp_servers` is not a table")?
        .entry(NAME)
        .or_insert_with(|| match inline {
            true => toml_edit::value(InlineTable::new()),
            false => Item::Table(Table::new()),
        })
        .as_table_like_mut()
        .context("`mcp_servers.t3bruny` is not a table")?;
    // Codex refuses a server that has both a command and a URL.
    for key in ["command", "args", "env", "env_vars", "cwd"] {
        server.remove(key);
    }
    // Codex would send this instead of the header.
    server.remove("bearer_token_env_var");
    server.insert("url", toml_edit::value(endpoint));
    server
        .entry("http_headers")
        .or_insert_with(|| toml_edit::value(InlineTable::new()))
        .as_table_like_mut()
        .context("`mcp_servers.t3bruny.http_headers` is not a table")?
        .insert("Authorization", toml_edit::value(authorization));
    Ok(config.to_string())
}

/// Replaces the file in one step, readable only by its owner now that it has the token. A
/// symlink, say into a dotfiles repository, is written through rather than replaced.
fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    fs::create_dir_all(path.parent().context("path has no parent")?)?;
    let mut tmp = path.clone().into_os_string();
    tmp.push(".t3bruny.tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    // One left behind may be readable by others.
    let _ = fs::remove_file(&tmp);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)?;
    Ok(())
}
