//! Git-backed Add Project for T3-Managed Machines (ADR-0002, ADR-0006):
//! inspects a local Git repo, strips credentials and normalizes SSH remotes to HTTPS, verifies
//! the active branch is pushed to `origin`, drives T3's `projectClone.start` +
//! `subscribeProjectClones`, checks that branch out with `vcs.switchRef`, and optionally transfers `.env` files via `projects.writeFile`
//! after scrubbing `BRUNY_API_KEY` and `abx_*` strictly in memory.

use crate::app::App;
use crate::bruny::PowerState;
use crate::contracts::{Transport, TransportError};
use crate::process;
use crate::proxy::upstream;
use crate::sync::{full_local_path, scrub_env_content};
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;
use url::Url;
use uuid::Uuid;

/// Default clone parent directory inside a T3-Managed Machine.
pub const DEFAULT_WORK_DIR: &str = "~/work";

/// Maximum byte size of a single `.env` file eligible for optional transfer.
const MAX_ENV_BYTES: u64 = 1024 * 1024;

/// Timeout for each local `git` inspection command.
const GIT_TIMEOUT: Duration = Duration::from_secs(15);

/// Long enough for a large repository on a slow link.
const CLONE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Literal Bruny API key prefix blocked from non-`.env` outgoing files.
const SECRET_PREFIX: &[u8] = b"abx_";

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("Not a Git repository: {0}")]
    NotGitRepo(String),
    #[error(
        "No 'origin' remote found. Add an origin remote and push your branch before adding this project to a Machine."
    )]
    MissingOrigin,
    #[error("Git could not read this folder: {}", process::redact(.0))]
    Git(String),
    #[error("{0}")]
    InvalidRemote(String),
    #[error(
        "HEAD is detached. Check out a branch and push it to origin before adding this project."
    )]
    DetachedHead,
    #[error(
        "Branch '{branch}' has not been pushed to origin. Run `git push -u origin {branch}` first, then try again."
    )]
    UnpushedBranch { branch: String },
    #[error("Transfer blocked: found Bruny API key prefix in \"{relative_path}\"")]
    SecretBlocked { relative_path: String },
    #[error(
        "{detail}\nRun `gh auth login` inside {vm_name} (or connect GitHub in the Bruny dashboard) so the Machine can clone private repositories. t3bruny never copies host ~/.ssh keys or GITHUB_TOKEN into a Machine."
    )]
    AuthRequired { vm_name: String, detail: String },
    #[error("This Machine does not have T3 Code enabled. Enable T3 Code first.")]
    NotT3Managed,
    #[error("T3 Code is not paired on this Machine yet.")]
    NotPaired,
    #[error("{}", process::redact(.0))]
    CloneFailed(String),
    #[error(
        "The project was cloned, but it is on its default branch: '{branch}' could not be checked out. Check it out on the Machine, then copy any .env files yourself.\n{}",
        process::redact(.detail)
    )]
    BranchNotCheckedOut { branch: String, detail: String },
    #[error("could not read project files: {0}")]
    Io(#[from] std::io::Error),
    #[error("{}", process::redact(.0))]
    Transport(String),
    #[error("{}", process::redact(.0))]
    App(String),
}

/// Sanitized metadata returned when inspecting a local Git repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProject {
    pub project_name: String,
    /// Credential-free HTTPS/HTTP clone URL safe to display and send to the VM.
    pub remote_url: String,
    pub branch: String,
    pub pushed: bool,
    /// Commits of `branch` that `origin` does not have, so a clone will not either.
    pub unpushed_commits: usize,
    pub destination_path: String,
    /// `.env` and `.env.*` filenames discovered in the local repository root.
    pub env_files: Vec<String>,
}

/// Result of registering and cloning a project onto a T3-Managed Machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddProjectResult {
    pub project_id: String,
    pub project_name: String,
    pub remote_url: String,
    pub branch: String,
    pub unpushed_commits: usize,
    pub cwd: String,
    pub env_files_written: Vec<String>,
    pub env_lines_scrubbed: usize,
    pub failed_env_files: Vec<String>,
}

/// Strips embedded credentials from HTTP/HTTPS remotes and normalizes SSH remotes to HTTPS.
/// Never echoes the raw input in error messages so embedded tokens cannot leak into logs or UI.
pub fn sanitize_remote_url(raw: &str) -> Result<String, ProjectError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProjectError::InvalidRemote(
            "Origin remote URL is empty.".into(),
        ));
    }

    if trimmed.starts_with("ssh://") || trimmed.starts_with("git+ssh://") {
        let normalized = trimmed.strip_prefix("git+").unwrap_or(trimmed);
        let parsed = Url::parse(normalized).map_err(|_| {
            ProjectError::InvalidRemote("Origin SSH remote URL could not be parsed.".into())
        })?;
        let host = parsed.host_str().filter(|h| !h.is_empty()).ok_or_else(|| {
            ProjectError::InvalidRemote("Origin SSH remote URL is missing a host.".into())
        })?;
        let path = parsed.path().trim_start_matches('/');
        if path.is_empty() {
            return Err(ProjectError::InvalidRemote(
                "Origin SSH remote URL is missing a repository path.".into(),
            ));
        }
        return Ok(format!("https://{host}/{path}"));
    }

    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        let mut parsed = Url::parse(trimmed).map_err(|_| {
            ProjectError::InvalidRemote("Origin HTTP(S) remote URL could not be parsed.".into())
        })?;
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        if parsed.host_str().is_none_or(str::is_empty) {
            return Err(ProjectError::InvalidRemote(
                "Origin remote URL is missing a host.".into(),
            ));
        }
        if parsed.path().trim_matches('/').is_empty() {
            return Err(ProjectError::InvalidRemote(
                "Origin remote URL is missing a repository path.".into(),
            ));
        }
        return Ok(parsed.to_string());
    }

    if !trimmed.contains("://")
        && let Some((host, path)) = trimmed
            .rsplit_once('@')
            .map_or(trimmed, |(_, rest)| rest)
            .split_once(':')
    {
        let windows_drive = host.len() == 1 && host.as_bytes()[0].is_ascii_alphabetic();
        let path = path.trim_start_matches('/');
        if !windows_drive
            && !host.is_empty()
            && !host.contains('/')
            && !host.contains(char::is_whitespace)
            && !path.is_empty()
            && !path.contains(char::is_whitespace)
        {
            return Ok(format!("https://{host}/{path}"));
        }
    }

    Err(ProjectError::InvalidRemote(
        "Unsupported origin remote URL. Use an HTTPS or SSH Git remote.".into(),
    ))
}

/// Derives the local clone directory name from a sanitized remote URL.
pub fn project_name_from_url(
    sanitized_url: &str,
    fallback_dir: &Path,
) -> Result<String, ProjectError> {
    let without_query = sanitized_url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    let candidate = without_query
        .rsplit(['/', '\\', ':'])
        .find(|s| !s.trim().is_empty())
        .map(|s| s.strip_suffix(".git").unwrap_or(s))
        .filter(|s| !s.is_empty() && *s != "." && *s != "..");
    let name = candidate
        .map(str::to_owned)
        .or_else(|| {
            fallback_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty() && s != "." && s != "..")
        })
        .ok_or_else(|| {
            ProjectError::InvalidInput("Could not determine project name from remote URL.".into())
        })?;
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(ProjectError::InvalidInput(format!(
            "Invalid project name derived from remote URL: {name}"
        )));
    }
    Ok(name)
}

fn is_env_filename(name: &str) -> bool {
    name == ".env"
        || name
            .strip_prefix(".env.")
            .is_some_and(|rest| !rest.is_empty())
}

/// Discovers regular `.env` and `.env.*` files directly inside `local_path` (non-recursive).
pub fn discover_env_files(local_path: &Path) -> Result<Vec<String>, ProjectError> {
    let mut files = Vec::new();
    for entry in fs::read_dir(local_path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !file_type.is_file() || file_type.is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_env_filename(&name) {
            continue;
        }
        let len = entry.metadata()?.len();
        if len <= MAX_ENV_BYTES {
            files.push(name);
        }
    }
    files.sort();
    Ok(files)
}

/// Blocks any non-`.env` outgoing payload containing the literal Bruny API key prefix `abx_`.
pub fn ensure_no_secret_bytes(relative_path: &str, bytes: &[u8]) -> Result<(), ProjectError> {
    if bytes
        .windows(SECRET_PREFIX.len())
        .any(|window| window == SECRET_PREFIX)
    {
        return Err(ProjectError::SecretBlocked {
            relative_path: relative_path.to_owned(),
        });
    }
    Ok(())
}

/// Reads opted-in `.env` files strictly into memory and scrubs `BRUNY_API_KEY` / `abx_*` lines.
/// Never modifies local `.env` files on disk.
pub fn prepare_env_files(
    local_path: &Path,
    filenames: &[String],
) -> Result<(Vec<(String, String)>, usize), ProjectError> {
    let mut prepared = Vec::with_capacity(filenames.len());
    let mut total_scrubbed = 0usize;
    for name in filenames {
        if !is_env_filename(name)
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
        {
            return Err(ProjectError::InvalidInput(format!(
                "Invalid .env filename: {name}"
            )));
        }
        let path = local_path.join(name);
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_ENV_BYTES {
            continue;
        }
        let raw = fs::read_to_string(&path)?;
        let (scrubbed, removed) = scrub_env_content(&raw);
        ensure_no_secret_bytes(name, scrubbed.as_bytes())?;
        total_scrubbed += removed;
        prepared.push((name.clone(), scrubbed));
    }
    Ok((prepared, total_scrubbed))
}

async fn run_git(repo: &Path, args: &[&str]) -> Result<String, process::ProcessError> {
    let mut cmd = process::command("git");
    // The errors that are told apart are in English.
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .arg("-C")
        .arg(repo)
        .args(args);
    process::run(cmd, "", GIT_TIMEOUT).await
}

/// Under its own name: a new branch made from `origin/main` may track that instead.
async fn is_branch_pushed_to_origin(repo: &Path, branch: &str) -> bool {
    let remote_ref = format!("refs/remotes/origin/{branch}");
    run_git(repo, &["rev-parse", "--verify", "--quiet", &remote_ref])
        .await
        .is_ok()
}

/// As of the last fetch or push. Only shown, so a failed count is no reason to stop.
async fn count_unpushed_commits(repo: &Path, branch: &str) -> usize {
    let range = format!("refs/remotes/origin/{branch}..HEAD");
    let counted = run_git(repo, &["rev-list", "--count", &range]).await;
    counted
        .ok()
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

/// Inspects a local Git repository, returning its sanitized HTTPS remote, active branch,
/// destination path (`~/work/<project>`), and discovered `.env` filenames.
/// Returns a clear actionable error if `origin` is missing, HEAD is detached, or the active
/// branch has not been pushed to `origin`.
pub async fn inspect_local_repo(local_path: &Path) -> Result<LocalProject, ProjectError> {
    if local_path.as_os_str().is_empty() {
        return Err(ProjectError::InvalidInput(
            "Local repository path is required.".into(),
        ));
    }
    let local_path = &*full_local_path(local_path).map_err(ProjectError::InvalidInput)?;
    let meta = fs::metadata(local_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ProjectError::InvalidInput(format!(
                "Local path does not exist: {}",
                local_path.display()
            ))
        } else {
            ProjectError::Io(e)
        }
    })?;
    if !meta.is_dir() {
        return Err(ProjectError::InvalidInput(format!(
            "Local path is not a directory: {}",
            local_path.display()
        )));
    }

    let inside = run_git(local_path, &["rev-parse", "--is-inside-work-tree"])
        .await
        .map_err(|e| match e.to_string() {
            e if e.contains("not a git repository") => {
                ProjectError::NotGitRepo(local_path.display().to_string())
            }
            e => ProjectError::Git(e),
        })?;
    if inside.trim() != "true" {
        return Err(ProjectError::NotGitRepo(local_path.display().to_string()));
    }

    let raw_origin = run_git(local_path, &["remote", "get-url", "origin"])
        .await
        .map_err(|e| match e.to_string() {
            e if e.contains("No such remote") => ProjectError::MissingOrigin,
            e => ProjectError::Git(e),
        })?;
    let remote_url = sanitize_remote_url(&raw_origin)?;
    let project_name = project_name_from_url(&remote_url, local_path)?;

    let branch = run_git(local_path, &["symbolic-ref", "--short", "HEAD"])
        .await
        .map_err(|_| ProjectError::DetachedHead)?
        .trim()
        .to_owned();
    if branch.is_empty() {
        return Err(ProjectError::DetachedHead);
    }

    if !is_branch_pushed_to_origin(local_path, &branch).await {
        return Err(ProjectError::UnpushedBranch { branch });
    }
    let unpushed_commits = count_unpushed_commits(local_path, &branch).await;

    let dir_owned = local_path.to_owned();
    let env_files = tokio::task::spawn_blocking(move || discover_env_files(&dir_owned))
        .await
        .map_err(|e| ProjectError::App(format!("env discovery task failed: {e}")))??;

    Ok(LocalProject {
        destination_path: format!("{DEFAULT_WORK_DIR}/{project_name}"),
        project_name,
        remote_url,
        branch,
        pushed: true,
        unpushed_commits,
        env_files,
    })
}

/// Drives T3's `projectClone.start` + `subscribeProjectClones`, checks out the project's branch and
/// optionally writes scrubbed `.env` files via `projects.writeFile`.
pub async fn clone_and_write_env(
    server: &upstream::Server,
    vm_name: &str,
    local_path: &Path,
    project: &LocalProject,
    include_env_files: bool,
) -> Result<AddProjectResult, ProjectError> {
    let requested_id = Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let started = server
        .call(
            "projectClone.start",
            json!({
                "projectId": requested_id,
                "title": project.project_name,
                "createdAt": created_at,
                "remoteUrl": project.remote_url,
                "destinationPath": project.destination_path,
            }),
        )
        .await
        .map_err(|e| explain_clone_failure(e, vm_name))?;

    // T3 reuses the existing project id/cwd if one already owns the destination path.
    let project_id = started["projectId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&requested_id)
        .to_owned();
    let cwd = started["cwd"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&project.destination_path)
        .to_owned();

    let (outcome, _) = server
        .subscribe_until(
            "subscribeProjectClones",
            json!({}),
            CLONE_TIMEOUT,
            |clones| {
                let clone = clones
                    .as_array()?
                    .iter()
                    .find(|c| c["projectId"] == project_id.as_str())?;
                match clone["phase"].as_str()? {
                    "done" => Some(Ok(())),
                    "failed" => Some(Err(clone["error"]
                        .as_str()
                        .unwrap_or("the clone failed")
                        .to_owned())),
                    "cancelled" => Some(Err("the clone was cancelled in T3 Code".to_owned())),
                    _ => None,
                }
            },
        )
        .await
        .map_err(|e| explain_clone_failure(e, vm_name))?;

    match outcome {
        Some(Ok(())) => {}
        Some(Err(err)) => return Err(explain_clone_failure(anyhow::anyhow!(err), vm_name)),
        None => {
            return Err(ProjectError::CloneFailed(
                "T3 Code stopped reporting the clone.".into(),
            ));
        }
    }

    // The clone is on the repository's default branch. T3 makes a local branch that tracks this one.
    let switch = json!({"cwd": cwd, "refName": format!("origin/{}", project.branch)});
    if let Err(e) = server.call("vcs.switchRef", switch).await {
        return Err(ProjectError::BranchNotCheckedOut {
            branch: project.branch.clone(),
            detail: format!("{e:#}"),
        });
    }

    let mut env_files_written = Vec::new();
    let mut env_lines_scrubbed = 0usize;
    let mut failed_env_files = Vec::new();

    if include_env_files && !project.env_files.is_empty() {
        let dir_owned = local_path.to_owned();
        let names_owned = project.env_files.clone();
        let (prepared, scrubbed_count) =
            tokio::task::spawn_blocking(move || prepare_env_files(&dir_owned, &names_owned))
                .await
                .map_err(|e| ProjectError::App(format!("env scrub task failed: {e}")))??;
        env_lines_scrubbed = scrubbed_count;

        for (filename, contents) in prepared {
            let written = server
                .call(
                    "projects.writeFile",
                    json!({
                        "cwd": cwd,
                        "relativePath": filename,
                        "contents": contents,
                    }),
                )
                .await;
            match written {
                Ok(_) => env_files_written.push(filename),
                Err(e) => {
                    failed_env_files.push(format!(
                        "{filename}: {}",
                        process::redact(&format!("{e:#}"))
                    ));
                }
            }
        }
    }

    Ok(AddProjectResult {
        project_id,
        project_name: project.project_name.clone(),
        remote_url: project.remote_url.clone(),
        branch: project.branch.clone(),
        unpushed_commits: project.unpushed_commits,
        cwd,
        env_files_written,
        env_lines_scrubbed,
        failed_env_files,
    })
}

fn explain_clone_failure(err: anyhow::Error, vm_name: &str) -> ProjectError {
    let text = process::redact(&format!("{err:#}"));
    let is_auth = [
        "Authentication failed",
        "could not read Username",
        "could not read Password",
        "HTTP Basic: Access denied",
        "Permission denied",
        "Repository not found",
        "terminal prompts disabled",
        "401",
        "403",
    ]
    .iter()
    .any(|needle| text.contains(needle));
    if is_auth {
        ProjectError::AuthRequired {
            vm_name: vm_name.to_owned(),
            detail: text,
        }
    } else {
        ProjectError::CloneFailed(text)
    }
}

impl App {
    /// Inspects `local_path`, wakes `vm_id` if Paused, opens its tunnel, clones via
    /// `projectClone.start`, checks out the local branch, and optionally copies scrubbed `.env` files via `projects.writeFile`.
    pub async fn add_project(
        &self,
        vm_id: &str,
        local_path: &Path,
        include_env_files: bool,
    ) -> Result<AddProjectResult, ProjectError> {
        let project = inspect_local_repo(local_path).await?;
        let local_path = &*full_local_path(local_path).map_err(ProjectError::InvalidInput)?;
        let upstream_token = || {
            let record = self
                .store
                .read(|state| state.machines.get(vm_id).cloned())
                .ok_or(ProjectError::NotT3Managed)?;
            record.proxy.upstream_token.ok_or(ProjectError::NotPaired)
        };
        upstream_token()?;

        let client = self
            .signed_in()
            .await
            .map_err(|e| ProjectError::App(format!("{e:#}")))?;
        let vm = self
            .vm(&client, vm_id)
            .await
            .map_err(|e| ProjectError::App(format!("{e:#}")))?;
        if vm.power_state() != PowerState::Running {
            self.wake_machine(vm_id)
                .await
                .map_err(|e| ProjectError::App(format!("{e:#}")))?;
        }

        // An update that a wake left in the background restarts T3 Code, which ends a clone.
        self.wait_for_t3_setup(vm_id).await;

        // The first wake after a restore issues a new one.
        let upstream_token = upstream_token()?;
        self.with_own_tunnel(vm_id, async {
            let transport: std::sync::Arc<dyn Transport> = self
                .lifecycle
                .transport()
                .unwrap_or_else(|| self.transport.clone());
            let endpoint = transport.ensure_tunnel(vm_id).await.map_err(|e| match e {
                TransportError::NotRunning => {
                    ProjectError::Transport("the Machine is not running".into())
                }
                TransportError::Failed(err) => ProjectError::Transport(format!("{err:#}")),
            })?;

            let server = upstream::Server::new(endpoint, upstream_token);
            clone_and_write_env(&server, &vm.name, local_path, &project, include_env_files).await
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn sanitize_strips_http_and_https_userinfo() {
        assert_eq!(
            sanitize_remote_url("https://user:ghp_secret123@github.com/org/repo.git").unwrap(),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            sanitize_remote_url("https://ghp_only_token@github.com/org/repo.git").unwrap(),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            sanitize_remote_url("http://alice:pw@localhost:8080/org/repo.git").unwrap(),
            "http://localhost:8080/org/repo.git"
        );
        assert_eq!(
            sanitize_remote_url("https://github.com/org/repo.git").unwrap(),
            "https://github.com/org/repo.git"
        );
    }

    #[test]
    fn sanitize_normalizes_ssh_remotes_to_https() {
        assert_eq!(
            sanitize_remote_url("git@github.com:org/repo.git").unwrap(),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            sanitize_remote_url("ssh://git@gitlab.com:2222/org/repo.git").unwrap(),
            "https://gitlab.com/org/repo.git"
        );
        assert_eq!(
            sanitize_remote_url("git+ssh://user:secret@gitlab.com:22/group/sub/repo.git").unwrap(),
            "https://gitlab.com/group/sub/repo.git"
        );
        assert_eq!(
            sanitize_remote_url("user:token@github.com:org/repo.git").unwrap(),
            "https://github.com/org/repo.git"
        );
    }

    #[test]
    fn sanitize_rejects_invalid_or_unsupported_remotes_without_leaking() {
        for bad in [
            "",
            "file:///tmp/secret_tok/repo.git",
            "git://secret_tok@host/repo.git",
            "C:\\Users\\me\\repo",
            "https://user:ghp_leak@github.com/",
        ] {
            let err = sanitize_remote_url(bad).unwrap_err();
            assert!(!err.to_string().contains("secret_tok"), "{bad}: {err}");
            assert!(!err.to_string().contains("ghp_leak"), "{bad}: {err}");
        }
    }

    #[test]
    fn project_name_handles_git_suffix_and_trailing_slash() {
        let dir = Path::new("/tmp/local-dir");
        assert_eq!(
            project_name_from_url("https://github.com/org/my-app.git", dir).unwrap(),
            "my-app"
        );
        assert_eq!(
            project_name_from_url("https://github.com/org/my-app/", dir).unwrap(),
            "my-app"
        );
    }

    #[test]
    fn discover_and_prepare_env_files_scrub_non_destructively() {
        let dir = TempDir::new().unwrap();
        let env_path = dir.path().join(".env");
        let env_local_path = dir.path().join(".env.local");
        let raw_env = "PORT=3000\nBRUNY_API_KEY=abx_secret_value\nAPP_NAME=demo\n";
        let raw_local = "CUSTOM=abx_other\nexport BRUNY_API_KEY=\"plain\"\nKEEP=yes\n";
        fs::write(&env_path, raw_env).unwrap();
        fs::write(&env_local_path, raw_local).unwrap();
        fs::write(dir.path().join("README.md"), "not an env file").unwrap();

        let discovered = discover_env_files(dir.path()).unwrap();
        assert_eq!(discovered, vec![".env", ".env.local"]);

        let (prepared, removed) = prepare_env_files(dir.path(), &discovered).unwrap();
        assert_eq!(removed, 3);
        assert_eq!(
            prepared,
            vec![
                (".env".into(), "PORT=3000\nAPP_NAME=demo\n".into()),
                (".env.local".into(), "KEEP=yes\n".into()),
            ]
        );
        // Local files on disk are completely untouched byte-for-byte.
        assert_eq!(fs::read_to_string(&env_path).unwrap(), raw_env);
        assert_eq!(fs::read_to_string(&env_local_path).unwrap(), raw_local);
    }

    #[test]
    fn non_env_content_with_abx_is_blocked() {
        let err = ensure_no_secret_bytes("config/app.toml", b"token = \"abx_leaked\"").unwrap_err();
        assert!(matches!(err, ProjectError::SecretBlocked { .. }));
        assert!(err.to_string().contains("config/app.toml"));
        assert!(!err.to_string().contains("abx_leaked"));
        assert!(ensure_no_secret_bytes("config/app.toml", b"token = \"safe\"").is_ok());
    }

    #[test]
    fn explain_clone_failure_guides_gh_auth_login() {
        let err = explain_clone_failure(
            anyhow::anyhow!("fatal: Authentication failed for 'https://github.com/o/r.git'"),
            "calm-otter",
        );
        match err {
            ProjectError::AuthRequired { ref vm_name, .. } => assert_eq!(vm_name, "calm-otter"),
            other => panic!("expected AuthRequired, got {other:?}"),
        }
        assert!(err.to_string().contains("gh auth login"));
        assert!(err.to_string().contains("calm-otter"));
        assert!(err.to_string().contains("never copies host ~/.ssh"));
    }
}
