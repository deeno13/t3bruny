//! Quick Folder Sync (`bruny push` / `bruny pull`) with staging-first default excludes and a
//! global `abx_` secret blocker (ADR-0002, ADR-0006).

use crate::app::App;
use crate::bruny::{BrunyCli, PowerState};
use crate::process;
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Serialize;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use thiserror::Error;

/// Timeout for a single `bruny push` or `bruny pull` invocation.
const SYNC_TIMEOUT: Duration = Duration::from_secs(300);

/// Literal Bruny API key prefix blocked from every outgoing staged file.
const SECRET_PREFIX: &[u8] = b"abx_";

/// Streaming buffer size used when scanning staged files for `b"abx_"`.
const SCAN_CHUNK_SIZE: usize = 64 * 1024;

/// ADR-0002 unified default exclude list applied in every push/sync flow.
pub const DEFAULT_EXCLUDES: &[&str] = &[
    ".git",
    "node_modules",
    ".env",
    ".env.*",
    ".envrc",
    "*.key",
    "*.pem",
    "credentials.yml.enc",
    "**/bruny/config.json",
    ".DS_Store",
];

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("Transfer blocked: found Bruny API key prefix in \"{relative_path}\"")]
    SecretBlocked { relative_path: String },
    #[error("{0}")]
    InvalidInput(String),
    #[error("invalid exclude pattern \"{pattern}\": {message}")]
    InvalidPattern { pattern: String, message: String },
    #[error("could not stage files for sync: {0}")]
    Io(#[from] std::io::Error),
    #[error("{}", process::redact(.0))]
    Cli(String),
    #[error("{}", process::redact(.0))]
    App(String),
}

/// Verified temporary staging directory ready for `bruny push`.
/// Dropping this value immediately deletes the temporary directory.
pub struct StagedSync {
    pub dir: TempDir,
    /// Exact path argument to pass to `bruny push` (strictly inside `dir`).
    pub push_source: PathBuf,
    pub file_count: usize,
    pub excluded_count: usize,
    pub skipped_symlinks: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushResult {
    pub vm_name: String,
    pub remote_path: String,
    pub file_count: usize,
    pub excluded_count: usize,
    pub skipped_symlinks: usize,
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullResult {
    pub vm_name: String,
    pub remote_path: String,
    pub local_path: String,
    pub output: String,
}

/// Matches ADR-0002's default exclude set plus optional caller-supplied globs.
#[derive(Clone, Debug)]
pub struct ExcludeMatcher {
    set: GlobSet,
}

impl ExcludeMatcher {
    pub fn new(extra_excludes: &[String]) -> Result<Self, SyncError> {
        let mut builder = GlobSetBuilder::new();
        for pattern in DEFAULT_EXCLUDES {
            add_pattern(&mut builder, pattern)?;
        }
        for raw in extra_excludes {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            add_pattern(&mut builder, trimmed)?;
        }
        let set = builder.build().map_err(|e| SyncError::InvalidPattern {
            pattern: "<combined>".into(),
            message: e.to_string(),
        })?;
        Ok(Self { set })
    }

    /// Returns true if `rel_path` (relative to the sync root) should be excluded.
    pub fn is_excluded(&self, rel_path: &Path) -> bool {
        let normalized = normalize_rel_path(rel_path);
        if normalized.is_empty() {
            return false;
        }
        self.set.is_match(&normalized)
    }
}

fn add_pattern(builder: &mut GlobSetBuilder, raw: &str) -> Result<(), SyncError> {
    let mut pat = raw.replace('\\', "/");
    while let Some(rest) = pat.strip_prefix("./") {
        pat = rest.to_owned();
    }
    let pat = pat.trim_end_matches('/');
    if pat.is_empty() {
        return Ok(());
    }

    if let Some(suffix) = pat.strip_prefix("**/") {
        add_glob(builder, pat)?;
        add_glob(builder, &format!("{pat}/**"))?;
        if !suffix.is_empty() {
            add_glob(builder, suffix)?;
            add_glob(builder, &format!("{suffix}/**"))?;
        }
        return Ok(());
    }

    if pat.contains('/') {
        let trimmed = pat.trim_start_matches('/');
        if !trimmed.is_empty() {
            add_glob(builder, trimmed)?;
            add_glob(builder, &format!("{trimmed}/**"))?;
        }
        return Ok(());
    }

    add_glob(builder, pat)?;
    add_glob(builder, &format!("**/{pat}"))?;
    add_glob(builder, &format!("{pat}/**"))?;
    add_glob(builder, &format!("**/{pat}/**"))?;
    Ok(())
}

fn add_glob(builder: &mut GlobSetBuilder, pattern: &str) -> Result<(), SyncError> {
    let glob = Glob::new(pattern).map_err(|e| SyncError::InvalidPattern {
        pattern: pattern.to_owned(),
        message: e.to_string(),
    })?;
    builder.add(glob);
    Ok(())
}

fn normalize_rel_path(rel_path: &Path) -> String {
    rel_path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Strips `BRUNY_API_KEY` assignments and any line containing `abx_` from `.env` file contents.
/// Operates strictly in memory so source `.env` files are never modified in place.
/// Returns `(scrubbed_content, removed_line_count)`.
pub fn scrub_env_content(content: &str) -> (String, usize) {
    let mut out = String::with_capacity(content.len());
    let mut removed = 0usize;
    for line in content.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        if body.contains("abx_") || is_bruny_api_key_line(body) {
            removed += 1;
        } else {
            out.push_str(line);
        }
    }
    (out, removed)
}

fn is_bruny_api_key_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let without_export = trimmed
        .strip_prefix("export")
        .and_then(|rest| {
            rest.chars()
                .next()
                .filter(|c| c.is_whitespace())
                .map(|_| rest.trim_start())
        })
        .unwrap_or(trimmed);
    let Some((key, _)) = without_export.split_once('=') else {
        return false;
    };
    key.trim() == "BRUNY_API_KEY"
}

/// Copies non-excluded regular files from `local_path` into a fresh temp staging directory
/// (skipping symlinks), then scans every staged file byte-for-byte for `b"abx_"`.
/// If any staged file contains `b"abx_"`, the staging temp directory is dropped immediately and
/// `SyncError::SecretBlocked` is returned with the offending relative path.
pub fn stage_and_scan(
    local_path: &Path,
    remote_path: Option<&str>,
    extra_excludes: &[String],
) -> Result<StagedSync, SyncError> {
    if local_path.as_os_str().is_empty() {
        return Err(SyncError::InvalidInput("Local path is required".into()));
    }
    let meta = fs::symlink_metadata(local_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            SyncError::InvalidInput(format!(
                "Local path does not exist: {}",
                local_path.display()
            ))
        } else {
            SyncError::Io(e)
        }
    })?;
    if meta.file_type().is_symlink() {
        return Err(SyncError::InvalidInput(
            "Local path cannot be a symlink".into(),
        ));
    }

    let matcher = ExcludeMatcher::new(extra_excludes)?;
    let dir = TempDir::new()?;
    let remote = normalize_remote_path(remote_path)?;

    let mut stats = StageStats::default();
    let (scan_root, push_source) = if meta.is_dir() {
        let stage_root = if remote.is_some() {
            dir.path().to_path_buf()
        } else {
            let folder_name = local_path
                .file_name()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| std::ffi::OsStr::new("sync"));
            let nested = dir.path().join(folder_name);
            fs::create_dir_all(&nested)?;
            nested
        };
        copy_dir_filtered(local_path, Path::new(""), &stage_root, &matcher, &mut stats)?;
        let push_source = if remote.is_some() {
            with_trailing_separator(&stage_root)
        } else {
            stage_root.clone()
        };
        (stage_root, push_source)
    } else if meta.is_file() {
        let file_name = local_path
            .file_name()
            .ok_or_else(|| SyncError::InvalidInput("Local file has no name".into()))?;
        let rel = Path::new(file_name);
        if matcher.is_excluded(rel) {
            stats.excluded_count += 1;
        } else {
            let dest = dir.path().join(file_name);
            fs::copy(local_path, &dest)?;
            stats.file_count += 1;
        }
        (dir.path().to_path_buf(), dir.path().join(file_name))
    } else {
        return Err(SyncError::InvalidInput(
            "Local path must be a regular file or directory".into(),
        ));
    };

    scan_dir_for_secret(&scan_root)?;

    Ok(StagedSync {
        dir,
        push_source,
        file_count: stats.file_count,
        excluded_count: stats.excluded_count,
        skipped_symlinks: stats.skipped_symlinks,
    })
}

#[derive(Default)]
struct StageStats {
    file_count: usize,
    excluded_count: usize,
    skipped_symlinks: usize,
}

fn copy_dir_filtered(
    src_dir: &Path,
    rel_dir: &Path,
    dst_dir: &Path,
    matcher: &ExcludeMatcher,
    stats: &mut StageStats,
) -> Result<(), SyncError> {
    let mut entries: Vec<_> = fs::read_dir(src_dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let rel_path = rel_dir.join(&name);
        if matcher.is_excluded(&rel_path) {
            stats.excluded_count += 1;
            continue;
        }

        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            stats.skipped_symlinks += 1;
            tracing::debug!(path = %normalize_rel_path(&rel_path), "skipping symlink during sync staging");
            continue;
        }

        let dst_path = dst_dir.join(&name);
        if file_type.is_dir() {
            fs::create_dir_all(&dst_path)?;
            copy_dir_filtered(&entry.path(), &rel_path, &dst_path, matcher, stats)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &dst_path)?;
            stats.file_count += 1;
        }
    }
    Ok(())
}

/// Scans every regular file under `root` in deterministic order for the literal bytes `b"abx_"`.
pub fn scan_dir_for_secret(root: &Path) -> Result<(), SyncError> {
    scan_dir_inner(root, Path::new(""))
}

fn scan_dir_inner(dir: &Path, rel_dir: &Path) -> Result<(), SyncError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let rel_path = rel_dir.join(&name);
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            scan_dir_inner(&entry.path(), &rel_path)?;
        } else if file_type.is_file() && file_contains_secret_prefix(&entry.path())? {
            return Err(SyncError::SecretBlocked {
                relative_path: normalize_rel_path(&rel_path),
            });
        }
    }
    Ok(())
}

fn file_contains_secret_prefix(path: &Path) -> std::io::Result<bool> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; SCAN_CHUNK_SIZE];
    let overlap = SECRET_PREFIX.len() - 1;
    let mut carry = 0usize;
    loop {
        let read = file.read(&mut buf[carry..])?;
        if read == 0 {
            return Ok(false);
        }
        let filled = carry + read;
        if buf[..filled]
            .windows(SECRET_PREFIX.len())
            .any(|window| window == SECRET_PREFIX)
        {
            return Ok(true);
        }
        if filled >= overlap {
            buf.copy_within(filled - overlap..filled, 0);
            carry = overlap;
        } else {
            carry = filled;
        }
    }
}

fn with_trailing_separator(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(std::path::MAIN_SEPARATOR_STR);
    PathBuf::from(s)
}

fn validate_vm_name(vm_name: &str) -> Result<&str, SyncError> {
    let vm = vm_name.trim();
    if vm.is_empty() || vm.starts_with('-') {
        return Err(SyncError::InvalidInput("invalid Machine name".into()));
    }
    Ok(vm)
}

fn normalize_remote_path(remote_path: Option<&str>) -> Result<Option<String>, SyncError> {
    let Some(raw) = remote_path else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.starts_with('-') {
        return Err(SyncError::InvalidInput(
            "Remote path cannot start with '-'".into(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Stages and scans `local_path`, then executes `bruny push --no-wake` strictly against the
/// verified staging directory. Staging temp directory is removed when this function returns.
pub async fn push_staged(
    cli: &BrunyCli,
    vm_name: &str,
    local_path: &Path,
    remote_path: Option<&str>,
    extra_excludes: &[String],
) -> Result<PushResult, SyncError> {
    let vm = validate_vm_name(vm_name)?.to_owned();
    let remote = normalize_remote_path(remote_path)?;

    let local_owned = local_path.to_owned();
    let remote_owned = remote.clone();
    let excludes_owned = extra_excludes.to_vec();
    let staged = tokio::task::spawn_blocking(move || {
        stage_and_scan(&local_owned, remote_owned.as_deref(), &excludes_owned)
    })
    .await
    .map_err(|e| SyncError::App(format!("staging task failed: {e}")))??;

    let reported_remote = remote.clone().unwrap_or_else(|| {
        let name = local_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sync".into());
        format!("~/{name}")
    });

    if staged.file_count == 0 {
        return Ok(PushResult {
            vm_name: vm,
            remote_path: reported_remote,
            file_count: 0,
            excluded_count: staged.excluded_count,
            skipped_symlinks: staged.skipped_symlinks,
            output: "No files to push after applying default excludes.".into(),
        });
    }

    let mut args: Vec<OsString> = vec![vm.clone().into(), staged.push_source.clone().into()];
    if let Some(ref dest) = remote {
        args.push(dest.into());
    }

    let cmd = cli.background_command("push", args);
    let stdout = process::run(cmd, "", SYNC_TIMEOUT)
        .await
        .map_err(|e| SyncError::Cli(e.to_string()))?;

    // Explicitly drop staged temp dir after transfer completes.
    let file_count = staged.file_count;
    let excluded_count = staged.excluded_count;
    let skipped_symlinks = staged.skipped_symlinks;
    drop(staged);

    Ok(PushResult {
        vm_name: vm,
        remote_path: reported_remote,
        file_count,
        excluded_count,
        skipped_symlinks,
        output: process::redact(stdout.trim()),
    })
}

/// Pulls remote files/artifacts into `local_path` via `bruny pull --no-wake`.
pub async fn pull_with_cli(
    cli: &BrunyCli,
    vm_name: &str,
    remote_path: &str,
    local_path: &Path,
) -> Result<PullResult, SyncError> {
    let vm = validate_vm_name(vm_name)?.to_owned();
    let remote = normalize_remote_path(Some(remote_path))?
        .ok_or_else(|| SyncError::InvalidInput("Remote path is required".into()))?;
    if local_path.as_os_str().is_empty() {
        return Err(SyncError::InvalidInput("Local path is required".into()));
    }
    if local_path.to_string_lossy().starts_with('-') {
        return Err(SyncError::InvalidInput(
            "Local path cannot start with '-'".into(),
        ));
    }

    let args: Vec<OsString> = vec![vm.clone().into(), remote.clone().into(), local_path.into()];
    let cmd = cli.background_command("pull", args);
    let stdout = process::run(cmd, "", SYNC_TIMEOUT)
        .await
        .map_err(|e| SyncError::Cli(e.to_string()))?;

    Ok(PullResult {
        vm_name: vm,
        remote_path: remote,
        local_path: local_path.to_string_lossy().into_owned(),
        output: process::redact(stdout.trim()),
    })
}

impl App {
    /// Pushes `local_path` to `vm_id` through staging + `abx_` scanning.
    /// When `background` is false, wakes a Paused Machine explicitly via REST before pushing.
    /// When `background` is true, never wakes the Machine and always passes `--no-wake`.
    pub async fn push_folder(
        &self,
        vm_id: &str,
        local_path: &Path,
        remote_path: Option<&str>,
        extra_excludes: &[String],
        background: bool,
    ) -> Result<PushResult, SyncError> {
        let local_owned = local_path.to_owned();
        let remote_owned = remote_path.map(str::to_owned);
        let excludes_owned = extra_excludes.to_vec();
        // Stage and scan BEFORE touching Bruny REST or waking a Paused Machine.
        let staged = tokio::task::spawn_blocking(move || {
            stage_and_scan(&local_owned, remote_owned.as_deref(), &excludes_owned)
        })
        .await
        .map_err(|e| SyncError::App(format!("staging task failed: {e}")))??;

        let remote = normalize_remote_path(remote_path)?;
        let reported_remote = remote.clone().unwrap_or_else(|| {
            let name = local_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "sync".into());
            format!("~/{name}")
        });

        let cli = self
            .cli()
            .await
            .ok_or_else(|| SyncError::App("The bruny CLI is not installed".into()))?;
        let client = self
            .signed_in()
            .await
            .map_err(|e| SyncError::App(format!("{e:#}")))?;
        let vm = client
            .vm(vm_id)
            .await
            .map_err(|e| SyncError::App(format!("{e:#}")))?;

        if staged.file_count == 0 {
            return Ok(PushResult {
                vm_name: vm.name,
                remote_path: reported_remote,
                file_count: 0,
                excluded_count: staged.excluded_count,
                skipped_symlinks: staged.skipped_symlinks,
                output: "No files to push after applying default excludes.".into(),
            });
        }

        if !background && vm.power_state() != PowerState::Running {
            self.wake_machine(vm_id)
                .await
                .map_err(|e| SyncError::App(format!("{e:#}")))?;
        }

        let mut args: Vec<OsString> =
            vec![vm.name.clone().into(), staged.push_source.clone().into()];
        if let Some(ref dest) = remote {
            args.push(dest.into());
        }

        let cmd = cli.background_command("push", args);
        let stdout = process::run(cmd, "", SYNC_TIMEOUT)
            .await
            .map_err(|e| SyncError::Cli(e.to_string()))?;

        let file_count = staged.file_count;
        let excluded_count = staged.excluded_count;
        let skipped_symlinks = staged.skipped_symlinks;
        drop(staged);

        Ok(PushResult {
            vm_name: vm.name,
            remote_path: reported_remote,
            file_count,
            excluded_count,
            skipped_symlinks,
            output: process::redact(stdout.trim()),
        })
    }

    /// Pulls `remote_path` from `vm_id` into `local_path`.
    /// When `background` is false, wakes a Paused Machine explicitly via REST before pulling.
    /// When `background` is true, never wakes the Machine and always passes `--no-wake`.
    pub async fn pull_folder(
        &self,
        vm_id: &str,
        remote_path: &str,
        local_path: &Path,
        background: bool,
    ) -> Result<PullResult, SyncError> {
        let remote = normalize_remote_path(Some(remote_path))?
            .ok_or_else(|| SyncError::InvalidInput("Remote path is required".into()))?;
        if local_path.as_os_str().is_empty() {
            return Err(SyncError::InvalidInput("Local path is required".into()));
        }
        if local_path.to_string_lossy().starts_with('-') {
            return Err(SyncError::InvalidInput(
                "Local path cannot start with '-'".into(),
            ));
        }

        let cli = self
            .cli()
            .await
            .ok_or_else(|| SyncError::App("The bruny CLI is not installed".into()))?;
        let client = self
            .signed_in()
            .await
            .map_err(|e| SyncError::App(format!("{e:#}")))?;
        let vm = client
            .vm(vm_id)
            .await
            .map_err(|e| SyncError::App(format!("{e:#}")))?;

        if !background && vm.power_state() != PowerState::Running {
            self.wake_machine(vm_id)
                .await
                .map_err(|e| SyncError::App(format!("{e:#}")))?;
        }

        pull_with_cli(&cli, &vm.name, &remote, local_path).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_excludes_match_top_level_and_nested_paths() {
        let matcher = ExcludeMatcher::new(&[]).unwrap();
        let excluded = [
            ".git",
            ".git/config",
            "packages/a/.git/HEAD",
            "node_modules",
            "node_modules/pkg/index.js",
            "apps/web/node_modules/react/index.js",
            ".env",
            "apps/web/.env",
            ".env.local",
            ".env.production.local",
            "apps/web/.env.test",
            ".envrc",
            "sub/.envrc",
            "id.key",
            "certs/server.key",
            "cert.pem",
            "certs/nested/ca.pem",
            "credentials.yml.enc",
            "config/credentials.yml.enc",
            "bruny/config.json",
            "foo/bar/bruny/config.json",
            ".DS_Store",
            "src/.DS_Store",
        ];
        for path in excluded {
            assert!(
                matcher.is_excluded(Path::new(path)),
                "expected excluded: {path}"
            );
        }

        let kept = [
            "README.md",
            "src/main.rs",
            "bruny/other.json",
            "foo/bruny/notes.txt",
            "config/app.yml",
            "env.example",
            "certs/README.txt",
            "foo/config.json",
        ];
        for path in kept {
            assert!(
                !matcher.is_excluded(Path::new(path)),
                "expected kept: {path}"
            );
        }
    }

    #[test]
    fn extra_excludes_match_custom_patterns() {
        let matcher =
            ExcludeMatcher::new(&["*.log".into(), "dist".into(), "tmp/cache".into()]).unwrap();
        assert!(matcher.is_excluded(Path::new("app.log")));
        assert!(matcher.is_excluded(Path::new("logs/error.log")));
        assert!(matcher.is_excluded(Path::new("dist/bundle.js")));
        assert!(matcher.is_excluded(Path::new("packages/ui/dist")));
        assert!(matcher.is_excluded(Path::new("tmp/cache/item")));
        assert!(!matcher.is_excluded(Path::new("src/logger.ts")));
    }

    #[test]
    fn scrub_env_content_strips_bruny_key_and_abx_lines_only() {
        let input = "\
APP_ENV=development
BRUNY_API_KEY=something_without_prefix
export BRUNY_API_KEY=\"quoted_secret\"
  BRUNY_API_KEY = spaced
CUSTOM_TOKEN=abx_12345secret
# comment mentioning abx_token
BRUNY_API_KEY_LABEL=keep-me
PORT=3000
";
        let (scrubbed, removed) = scrub_env_content(input);
        assert_eq!(removed, 5);
        assert_eq!(
            scrubbed,
            "APP_ENV=development\nBRUNY_API_KEY_LABEL=keep-me\nPORT=3000\n"
        );
    }

    #[test]
    fn scrub_env_content_preserves_crlf_and_empty_input() {
        assert_eq!(scrub_env_content(""), ("".into(), 0));
        let (scrubbed, removed) = scrub_env_content("FOO=1\r\nBRUNY_API_KEY=abc\r\nBAR=2\r\n");
        assert_eq!(removed, 1);
        assert_eq!(scrubbed, "FOO=1\r\nBAR=2\r\n");
    }

    #[test]
    fn secret_scan_catches_prefix_across_chunk_boundary() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("boundary.bin");
        let mut data = vec![0x42u8; SCAN_CHUNK_SIZE - 2];
        data.extend_from_slice(b"abx_split_across_chunks");
        data.extend_from_slice(&[0xff, 0x00, 0xfe]);
        fs::write(&file, data).unwrap();

        let err = scan_dir_for_secret(dir.path()).unwrap_err();
        match err {
            SyncError::SecretBlocked { ref relative_path } => {
                assert_eq!(relative_path, "boundary.bin");
            }
            other => panic!("unexpected error: {other}"),
        }
        assert!(!err.to_string().contains("abx_split_across_chunks"));
    }
}
