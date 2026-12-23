//! Finds the `bruny` CLI and the credentials its user already has.

use super::cli::BrunyCli;
use crate::paths::AppPaths;
use crate::process;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fmt;
use std::path::Path;
use std::time::Duration;

const DEFAULT_URL: &str = "https://app.bruny.dev";
const WSL_TIMEOUT: Duration = Duration::from_secs(20);

/// What the process environment says about Bruny; the same variables the CLI honors.
#[derive(Clone, Default)]
pub struct AuthEnv {
    pub api_key: Option<String>,
    pub url: Option<String>,
    pub path: Option<OsString>,
}

impl AuthEnv {
    pub fn from_process() -> Self {
        let var = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
        Self {
            api_key: var("BRUNY_API_KEY"),
            url: var("BRUNY_URL"),
            path: std::env::var_os("PATH"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AuthSource {
    Environment,
    CliConfig,
}

/// An account-wide API key. Never leaves this computer except to Bruny itself.
#[derive(Clone, PartialEq)]
pub struct Credentials {
    pub api_key: String,
    pub base_url: String,
    pub source: AuthSource,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("base_url", &self.base_url)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CliConfig {
    url: Option<String>,
    api_key: Option<String>,
}

/// `BRUNY_API_KEY`, else the key `bruny login` saved.
pub async fn discover(
    env: &AuthEnv,
    paths: &AppPaths,
    cli: Option<&BrunyCli>,
) -> Option<Credentials> {
    let config = read_config(paths, cli).await;
    let (api_key, source) = match &env.api_key {
        Some(key) => (key.clone(), AuthSource::Environment),
        None => (
            config.api_key.filter(|k| !k.is_empty())?,
            AuthSource::CliConfig,
        ),
    };
    let base_url = env.url.clone().or(config.url.filter(|u| !u.is_empty()));
    Some(Credentials {
        api_key,
        base_url: base_url.unwrap_or_else(|| DEFAULT_URL.to_owned()),
        source,
    })
}

async fn read_config(paths: &AppPaths, cli: Option<&BrunyCli>) -> CliConfig {
    let json = match cli {
        Some(BrunyCli::Wsl { wsl, distro, .. }) => {
            let script = r#"cat "${XDG_CONFIG_HOME:-$HOME/.config}/bruny/config.json""#;
            let mut cmd = process::command(wsl);
            cmd.args(["-d", distro, "--exec", "sh", "-c", script]);
            process::run(cmd, "", WSL_TIMEOUT).await.ok()
        }
        _ => std::fs::read_to_string(paths.bruny_cli_config()).ok(),
    };
    let Some(json) = json else {
        return CliConfig::default();
    };
    serde_json::from_str(&json).unwrap_or_else(|_| {
        // Without the parser's message: it can quote the file.
        tracing::warn!("the bruny CLI's config is not valid JSON");
        CliConfig::default()
    })
}

/// The `bruny` CLI on `PATH` or where its installer puts it; on Windows also the one inside WSL.
pub async fn locate_cli(env: &AuthEnv, paths: &AppPaths) -> Option<BrunyCli> {
    let path = env.path.clone().unwrap_or_default();
    let dirs = std::env::split_paths(&path).chain(paths.cli_dirs().iter().cloned());
    let dirs = std::env::join_paths(dirs.filter(|d| d.is_absolute())).ok()?;
    if let Ok(found) = which::which_in("bruny", Some(&dirs), "/") {
        return Some(BrunyCli::Native(found));
    }
    if cfg!(windows) {
        let wsl = which::which_in("wsl.exe", Some(&dirs), "/").ok()?;
        return locate_in_wsl(&wsl).await;
    }
    None
}

/// Asks the default WSL distribution for its name and its `bruny`.
pub async fn locate_in_wsl(wsl: &Path) -> Option<BrunyCli> {
    let script = r#"PATH="$PATH:$HOME/.local/bin:/usr/local/bin"
        program=$(command -v bruny) && printf '%s\n%s\n' "$WSL_DISTRO_NAME" "$program""#;
    let mut cmd = process::command(wsl);
    cmd.args(["--exec", "sh", "-c", script]);
    let found = process::run(cmd, "", WSL_TIMEOUT).await.ok()?;
    let (distro, program) = found.trim_end().split_once('\n')?;
    Some(BrunyCli::Wsl {
        wsl: wsl.to_owned(),
        distro: distro.to_owned(),
        program: program.to_owned(),
    })
}
