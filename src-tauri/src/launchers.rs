//! User-clicked developer launchers: Bruny Desktop, Attach Terminal, Cursor, and VS Code
//! Remote-SSH. Every launcher explicitly resumes a non-running Machine via REST before invoking
//! any CLI/IDE/URL launch, and Cursor/VS Code gate `bruny ssh-config` behind persisted one-time
//! user consent.

use crate::app::App;
use crate::bruny::{BrunyCli, BrunyRestClient, PowerState, Vm};
use crate::process::{self, ProcessError};
use crate::store::PreferredTerminal;
use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use thiserror::Error;

const SSH_CONFIG_TIMEOUT: Duration = Duration::from_secs(60);
/// Long enough to answer macOS when it asks whether t3bruny may control the terminal.
const HAND_OVER_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Ide {
    Cursor,
    Vscode,
}

impl Ide {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Cursor => "Cursor",
            Self::Vscode => "VS Code",
        }
    }

    fn cli_name(self) -> &'static str {
        match self {
            Self::Cursor => "cursor",
            Self::Vscode => "code",
        }
    }

    fn app_bundles(self) -> &'static [&'static str] {
        match self {
            Self::Cursor => &["Cursor.app"],
            Self::Vscode => &["Visual Studio Code.app"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedLaunchers {
    /// Concrete terminals available on this host, ordered by auto-detection precedence.
    pub terminals: Vec<PreferredTerminal>,
    /// The terminal that will be used for the current preference.
    pub resolved_terminal: Option<PreferredTerminal>,
    pub cursor: bool,
    pub vscode: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LauncherError {
    #[error(
        "consent required before running `bruny ssh-config` to update ~/.ssh/config for {ide}",
        ide = .ide.display_name()
    )]
    SshConfigConsentRequired { ide: Ide, vm_name: String },
    #[error("no supported terminal found ({0:?})")]
    TerminalNotFound(PreferredTerminal),
    #[error("{} CLI was not found on this computer", .0.display_name())]
    IdeNotFound(Ide),
    #[error("invalid Machine name: {0}")]
    InvalidVmName(String),
    #[error("{0}")]
    Other(String),
}

/// Structured error sent over Tauri IPC for IDE launches so the UI can distinguish the one-time
/// `ssh-config` consent gate from ordinary launch failures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "camelCase")]
pub enum LauncherCommandError {
    #[serde(rename_all = "camelCase")]
    SshConfigConsentRequired {
        ide: Ide,
        vm_name: String,
        message: String,
    },
    Failed {
        message: String,
    },
}

impl From<LauncherError> for LauncherCommandError {
    fn from(error: LauncherError) -> Self {
        let message = process::redact(&error.to_string());
        match error {
            LauncherError::SshConfigConsentRequired { ide, vm_name } => {
                Self::SshConfigConsentRequired {
                    ide,
                    vm_name,
                    message,
                }
            }
            _ => Self::Failed { message },
        }
    }
}

/// Host environment inspected when detecting terminals and IDE CLIs.
#[derive(Clone, Debug)]
pub struct LauncherProbe {
    pub path_dirs: Vec<PathBuf>,
    pub app_dirs: Vec<PathBuf>,
    pub is_macos: bool,
}

impl LauncherProbe {
    pub fn for_host(extra_dirs: &[PathBuf]) -> Self {
        let mut path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        for dir in extra_dirs {
            if !path_dirs.contains(dir) {
                path_dirs.push(dir.clone());
            }
        }
        let mut app_dirs = vec![
            PathBuf::from("/Applications"),
            PathBuf::from("/System/Applications/Utilities"),
        ];
        if let Some(home) = dirs::home_dir() {
            app_dirs.push(home.join("Applications"));
        }
        Self {
            path_dirs,
            app_dirs,
            is_macos: cfg!(target_os = "macos"),
        }
    }

    fn find_app_bundle(&self, names: &[&str]) -> Option<PathBuf> {
        for dir in &self.app_dirs {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn find_binary(&self, name: &str) -> Option<PathBuf> {
        let search =
            std::env::join_paths(self.path_dirs.iter().filter(|d| d.is_absolute())).ok()?;
        which::which_in(name, Some(&search), "/").ok()
    }

    pub fn detect_terminal_path(&self, terminal: PreferredTerminal) -> Option<PathBuf> {
        match terminal {
            PreferredTerminal::Auto => None,
            PreferredTerminal::Ghostty => {
                if self.is_macos
                    && let Some(app) = self.find_app_bundle(&["Ghostty.app"])
                {
                    return Some(app);
                }
                self.find_binary("ghostty")
            }
            PreferredTerminal::ITerm2 => {
                if self.is_macos {
                    self.find_app_bundle(&["iTerm.app", "iTerm2.app"])
                } else {
                    None
                }
            }
            PreferredTerminal::TerminalApp => {
                if self.is_macos {
                    self.find_app_bundle(&["Terminal.app"])
                } else {
                    None
                }
            }
        }
    }

    pub fn available_terminals(&self) -> Vec<PreferredTerminal> {
        [
            PreferredTerminal::Ghostty,
            PreferredTerminal::ITerm2,
            PreferredTerminal::TerminalApp,
        ]
        .into_iter()
        .filter(|t| self.detect_terminal_path(*t).is_some())
        .collect()
    }

    pub fn resolve_terminal(
        &self,
        preferred: PreferredTerminal,
    ) -> Option<(PreferredTerminal, PathBuf)> {
        if preferred == PreferredTerminal::Auto {
            for candidate in [
                PreferredTerminal::Ghostty,
                PreferredTerminal::ITerm2,
                PreferredTerminal::TerminalApp,
            ] {
                if let Some(path) = self.detect_terminal_path(candidate) {
                    return Some((candidate, path));
                }
            }
            return None;
        }
        self.detect_terminal_path(preferred)
            .map(|path| (preferred, path))
    }

    pub fn find_ide_cli(&self, ide: Ide) -> Option<PathBuf> {
        if let Some(found) = self.find_binary(ide.cli_name()) {
            return Some(found);
        }
        if self.is_macos {
            for bundle in ide.app_bundles() {
                if let Some(app) = self.find_app_bundle(&[bundle]) {
                    let cli = app
                        .join("Contents")
                        .join("Resources")
                        .join("app")
                        .join("bin")
                        .join(ide.cli_name());
                    if cli.is_file() {
                        return Some(cli);
                    }
                }
            }
        }
        None
    }

    pub fn detect(&self, preferred: PreferredTerminal) -> DetectedLaunchers {
        let terminals = self.available_terminals();
        let resolved_terminal = self.resolve_terminal(preferred).map(|(t, _)| t);
        DetectedLaunchers {
            terminals,
            resolved_terminal,
            cursor: self.find_ide_cli(Ide::Cursor).is_some(),
            vscode: self.find_ide_cli(Ide::Vscode).is_some(),
        }
    }
}

/// Runs side-effectful desktop launches (detached processes and browser URLs).
#[async_trait]
pub trait LauncherRunner: Send + Sync {
    async fn spawn(&self, spec: LaunchSpec) -> Result<(), LauncherError>;
    async fn open_url(&self, url: &str) -> Result<(), LauncherError>;
}

/// Production runner that launches detached host apps/CLIs and opens URLs with the OS opener.
pub struct SystemLauncherRunner;

#[async_trait]
impl LauncherRunner for SystemLauncherRunner {
    async fn spawn(&self, spec: LaunchSpec) -> Result<(), LauncherError> {
        let failed = |e: ProcessError| {
            LauncherError::Other(format!("could not launch {}: {e}", spec.program.display()))
        };
        let mut cmd = process::command(&spec.program);
        cmd.args(&spec.args);
        // These end once another app has taken over, and say whether one did.
        let hands_over = ["open", "osascript"].map(Path::new);
        if cfg!(target_os = "macos") && hands_over.contains(&spec.program.as_path()) {
            let done = process::run(cmd, "", HAND_OVER_TIMEOUT).await;
            return done.map(drop).map_err(failed);
        }
        // A terminal or editor may stay open, even after t3bruny quits.
        cmd.stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(false);
        let mut child = cmd.spawn().map_err(|e| failed(e.into()))?;
        // Not left as a zombie when it ends.
        tokio::spawn(async move { child.wait().await });
        Ok(())
    }

    async fn open_url(&self, url: &str) -> Result<(), LauncherError> {
        // `open` repeats the link, which may hold a pairing token.
        self.spawn(open_url_spec(url))
            .await
            .map_err(|e| LauncherError::Other(e.to_string().replace(url, "the link")))
    }
}

/// Injects custom probe/runner implementations in tests.
#[derive(Default)]
pub struct LauncherHost {
    probe: OnceLock<LauncherProbe>,
    runner: OnceLock<Arc<dyn LauncherRunner>>,
}

impl LauncherHost {
    pub fn set_probe(&self, probe: LauncherProbe) {
        let _ = self.probe.set(probe);
    }

    pub fn set_runner(&self, runner: Arc<dyn LauncherRunner>) {
        let _ = self.runner.set(runner);
    }

    fn probe(&self, extra_dirs: &[PathBuf]) -> LauncherProbe {
        self.probe
            .get()
            .cloned()
            .unwrap_or_else(|| LauncherProbe::for_host(extra_dirs))
    }

    pub(crate) fn runner(&self) -> Arc<dyn LauncherRunner> {
        self.runner
            .get()
            .cloned()
            .unwrap_or_else(|| Arc::new(SystemLauncherRunner))
    }
}

/// POSIX single-quoting safe for paths with spaces, quotes, `$`, and backticks.
pub fn shell_single_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Double-quoted AppleScript string literal escaping.
pub fn applescript_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\r' | '\n' => quoted.push(' '),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

pub fn validate_vm_name(vm_name: &str) -> Result<&str, LauncherError> {
    if vm_name.is_empty()
        || vm_name.starts_with('-')
        || !vm_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(LauncherError::InvalidVmName(vm_name.to_owned()));
    }
    Ok(vm_name)
}

/// Builds the exact shell command `<abs-bruny-path> attach <vm-name>` with safe quoting.
pub fn attach_shell_command(cli: &BrunyCli, vm_name: &str) -> Result<String, LauncherError> {
    let name = validate_vm_name(vm_name)?;
    let argv: Vec<OsString> = cli.background_argv("attach", [name]);
    Ok(argv
        .iter()
        .map(|arg| shell_single_quote(&arg.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" "))
}

/// Constructs the host launch command for the chosen terminal emulator.
pub fn terminal_launch_spec(
    terminal: PreferredTerminal,
    terminal_path: &Path,
    attach_command: &str,
) -> Result<LaunchSpec, LauncherError> {
    match terminal {
        PreferredTerminal::Ghostty => {
            if terminal_path.extension().and_then(OsStr::to_str) == Some("app") {
                Ok(LaunchSpec {
                    program: PathBuf::from("open"),
                    args: vec![
                        "-na".into(),
                        terminal_path.as_os_str().to_owned(),
                        "--args".into(),
                        "-e".into(),
                        "sh".into(),
                        "-lc".into(),
                        attach_command.into(),
                    ],
                })
            } else {
                Ok(LaunchSpec {
                    program: terminal_path.to_owned(),
                    args: vec![
                        "-e".into(),
                        "sh".into(),
                        "-lc".into(),
                        attach_command.into(),
                    ],
                })
            }
        }
        PreferredTerminal::ITerm2 => {
            let escaped = applescript_quote(attach_command);
            let script = format!(
                "tell application id \"com.googlecode.iterm2\"\nactivate\ncreate window with default profile\ntell current session of current window\nwrite text {escaped}\nend tell\nend tell"
            );
            Ok(LaunchSpec {
                program: PathBuf::from("osascript"),
                args: vec!["-e".into(), script.into()],
            })
        }
        PreferredTerminal::TerminalApp => {
            let escaped = applescript_quote(attach_command);
            let script =
                format!("tell application \"Terminal\"\nactivate\ndo script {escaped}\nend tell");
            Ok(LaunchSpec {
                program: PathBuf::from("osascript"),
                args: vec!["-e".into(), script.into()],
            })
        }
        PreferredTerminal::Auto => Err(LauncherError::TerminalNotFound(PreferredTerminal::Auto)),
    }
}

/// Constructs the Remote-SSH launch command for Cursor or VS Code.
pub fn ide_launch_spec(ide_cli: &Path, vm_name: &str) -> Result<LaunchSpec, LauncherError> {
    let name = validate_vm_name(vm_name)?;
    Ok(LaunchSpec {
        program: ide_cli.to_owned(),
        // Without `--new-window`, nothing opens if the IDE already has a window.
        args: vec![
            "--new-window".into(),
            "--remote".into(),
            format!("ssh-remote+{name}").into(),
        ],
    })
}

/// Constructs the Bruny dashboard Desktop URL for a Machine.
///
/// Note: `bruny 0.6.8` has no `desktop` CLI subcommand, so Open Bruny Desktop opens the
/// Machine's desktop in the browser (using the configured `base_url`, defaulting to
/// `https://app.bruny.dev`).
pub fn desktop_url(base_url: &str, vm_id: &str) -> String {
    let base = base_url.trim_end_matches('/');
    format!("{base}/machines/{}/workspace", urlencoding::encode(vm_id))
}

fn open_url_spec(url: &str) -> LaunchSpec {
    #[cfg(target_os = "macos")]
    {
        LaunchSpec {
            program: PathBuf::from("open"),
            args: vec![url.into()],
        }
    }
    #[cfg(target_os = "windows")]
    {
        // Invoke rundll32 directly rather than `cmd /C start`, where `&` in query strings
        // would start another shell command.
        LaunchSpec {
            program: PathBuf::from("rundll32"),
            args: vec!["url.dll,FileProtocolHandler".into(), url.into()],
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        LaunchSpec {
            program: PathBuf::from("xdg-open"),
            args: vec![url.into()],
        }
    }
}

impl App {
    pub fn detect_launchers(&self) -> DetectedLaunchers {
        let probe = self.launchers.probe(self.paths.cli_dirs());
        probe.detect(self.settings().launchers.preferred_terminal)
    }

    /// Ensures the Machine is running via explicit REST `resume` before returning its info.
    /// Skips `resume` when Bruny already reports `PowerState::Running`.
    async fn ensure_running_for_launch(
        self: &Arc<Self>,
        vm_id: &str,
    ) -> Result<(Arc<BrunyRestClient>, Vm), LauncherError> {
        let client = self
            .signed_in()
            .await
            .map_err(|e| LauncherError::Other(format!("{e:#}")))?;
        let vm = client
            .vm(vm_id)
            .await
            .map_err(|e| LauncherError::Other(format!("{e:#}")))?;
        self.update_vm(vm_id, |known| *known = vm.clone());
        if vm.power_state() != PowerState::Running {
            self.wake_without_t3(vm_id)
                .await
                .map_err(|e| LauncherError::Other(format!("{e:#}")))?;
        }
        Ok((client, vm))
    }

    /// Opens the Machine's Bruny Desktop dashboard page after explicitly waking it if needed.
    pub async fn launch_bruny_desktop(
        self: &Arc<Self>,
        vm_id: &str,
    ) -> Result<String, LauncherError> {
        let (client, vm) = self.ensure_running_for_launch(vm_id).await?;
        let url = desktop_url(&client.credentials().base_url, &vm.id);
        self.launchers.runner().open_url(&url).await?;
        Ok(url)
    }

    /// Opens the user's configured (or auto-detected) terminal running `bruny attach <machine>`
    /// after explicitly waking the Machine if needed.
    pub async fn launch_terminal(self: &Arc<Self>, vm_id: &str) -> Result<(), LauncherError> {
        let cli = self
            .cli()
            .await
            .ok_or_else(|| LauncherError::Other("The bruny CLI is not installed".into()))?;
        let preferred = self.settings().launchers.preferred_terminal;
        let probe = self.launchers.probe(self.paths.cli_dirs());
        let (terminal, terminal_path) = probe
            .resolve_terminal(preferred)
            .ok_or(LauncherError::TerminalNotFound(preferred))?;

        let (_, vm) = self.ensure_running_for_launch(vm_id).await?;
        let attach_cmd = attach_shell_command(&cli, &vm.name)?;
        let spec = terminal_launch_spec(terminal, &terminal_path, &attach_cmd)?;
        self.launchers.runner().spawn(spec).await
    }

    /// Runs `bruny ssh-config <machine>` (gated behind explicit one-time consent) and opens the
    /// Machine in Cursor or VS Code Remote-SSH after explicitly waking it if needed.
    pub async fn launch_ide(
        self: &Arc<Self>,
        vm_id: &str,
        ide: Ide,
        grant_ssh_config_consent: bool,
    ) -> Result<(), LauncherError> {
        let settings = self.settings();
        if !settings.launchers.ssh_config_consent_granted && !grant_ssh_config_consent {
            let vm_name = self
                .cached_vms()
                .into_iter()
                .find(|vm| vm.id == vm_id)
                .map(|vm| vm.name)
                .unwrap_or_else(|| vm_id.to_owned());
            return Err(LauncherError::SshConfigConsentRequired { ide, vm_name });
        }

        let cli = self
            .cli()
            .await
            .ok_or_else(|| LauncherError::Other("The bruny CLI is not installed".into()))?;
        let probe = self.launchers.probe(self.paths.cli_dirs());
        let ide_cli = probe
            .find_ide_cli(ide)
            .ok_or(LauncherError::IdeNotFound(ide))?;

        // Persist explicit consent once granted so future IDE launches skip the prompt.
        if !settings.launchers.ssh_config_consent_granted && grant_ssh_config_consent {
            let mut next = settings;
            next.launchers.ssh_config_consent_granted = true;
            self.save_settings(next)
                .map_err(|e| LauncherError::Other(format!("{e:#}")))?;
        }

        let (_, vm) = self.ensure_running_for_launch(vm_id).await?;
        let name = validate_vm_name(&vm.name)?;

        let ssh_config_cmd = cli.background_command("ssh-config", [name]);
        process::run(ssh_config_cmd, "", SSH_CONFIG_TIMEOUT)
            .await
            .map_err(|e| LauncherError::Other(format!("bruny ssh-config failed: {e}")))?;

        let spec = ide_launch_spec(&ide_cli, name)?;
        self.launchers.runner().spawn(spec).await
    }
}
