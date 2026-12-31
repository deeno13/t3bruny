//! Quick Folder Sync (`bruny push` / `bruny pull`) with staging-first default excludes and a
//! global `abx_` secret blocker (ADR-0002, ADR-0006). A pull is staged too, and asks before it
//! replaces local files.

use crate::app::App;
use crate::bruny::{BrunyCli, PowerState};
use crate::process::{self, ProcessError};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tempfile::{NamedTempFile, TempDir};
use thiserror::Error;
use tokio::process::Command;
use tokio::sync::oneshot;

/// Long enough for a large folder on a slow link.
const PUSH_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// How long a `bruny pull` may go on with nothing arriving. It has no limit in total, since it
/// always downloads everything.
const PULL_QUIET_TIMEOUT: Duration = Duration::from_secs(300);

/// Literal Bruny API key prefix blocked from every outgoing staged file.
const SECRET_PREFIX: &[u8] = b"abx_";

/// Streaming buffer size used when scanning staged files for `b"abx_"`.
const SCAN_CHUNK_SIZE: usize = 64 * 1024;

/// How many of the files a pull would replace are named when asking.
const NAMED_FILES: usize = 5;

/// ADR-0002 unified default exclude list applied in every push, pull and sync flow.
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
    Io(#[from] io::Error),
    #[error("could not read \"{path}\": {source}. Exclude it or fix its permissions.")]
    Stage { path: String, source: io::Error },
    #[error(
        "could not write \"{path}\": {source}. Before that, {written} files were written, {replaced} of them over local files."
    )]
    Write {
        path: String,
        written: usize,
        replaced: usize,
        source: io::Error,
    },
    #[error("the pull was cancelled")]
    Cancelled,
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
    pub file_count: usize,
    /// Without those that `bruny pull` itself left out, which it does not tell.
    pub excluded_count: usize,
    pub skipped_symlinks: usize,
    pub output: String,
}

/// How the latest pull from a Machine goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PullState {
    Running,
    /// Too short to be worth cancelling, which would leave some files written and others not.
    Writing,
    Pulled(PullResult),
    /// Local files would be replaced: ask the user, then answer with `confirm_pull`.
    NeedsConfirmation {
        pull_id: String,
        replaced_count: usize,
        /// The first few of them.
        replaced: Vec<String>,
    },
    Failed {
        error: String,
    },
}

/// The latest pull from each Machine, by VM id. It outlives the page that started it.
#[derive(Default)]
pub(crate) struct Pulls {
    latest: Mutex<BTreeMap<String, Pull>>,
    /// Held while local files are checked and written.
    writing: tokio::sync::Mutex<()>,
    /// Shared by every `PullFolder`, to know when the last one is gone.
    folders: Arc<()>,
}

struct Pull {
    state: PullState,
    /// What waits for an answer.
    staged: Option<StagedPull>,
    /// Dropped when the pull is forgotten, which stops it.
    _going: oneshot::Sender<()>,
}

/// The temporary folder of a pull, deleted when dropped.
struct PullFolder {
    dir: TempDir,
    _counted: Arc<()>,
}

impl PullFolder {
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for PullFolder {
    fn drop(&mut self) {
        // A `bruny` that was only just killed may still add a file.
        for _ in 0..20 {
            match fs::remove_dir_all(self.path()) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => return,
            }
        }
    }
}

/// What `bruny pull` brought, in a temporary folder until it is copied into `local_path`.
/// Dropping this value deletes the temporary folder.
pub struct StagedPull {
    dir: PullFolder,
    vm_name: String,
    remote_path: String,
    local_path: PathBuf,
    output: String,
    /// What the user was last asked about; empty before that.
    plan: PullPlan,
    written: usize,
    replaced: usize,
}

#[derive(Default, PartialEq)]
struct PullPlan {
    folders: Vec<PathBuf>,
    files: Vec<PulledFile>,
    excluded_count: usize,
    skipped_symlinks: usize,
}

#[derive(PartialEq)]
struct PulledFile {
    path: PathBuf,
    /// The hash of the local file it replaces, if there is one.
    replaces: Option<[u8; 32]>,
}

/// Matches ADR-0002's default exclude set plus optional caller-supplied globs.
#[derive(Clone, Debug)]
pub struct ExcludeMatcher {
    /// Matched against `fold_name`.
    defaults: GlobSet,
    extra: GlobSet,
    /// The name of the sync root, for the defaults that name a folder too.
    root: PathBuf,
}

impl ExcludeMatcher {
    pub fn new(extra_excludes: &[String]) -> Result<Self, SyncError> {
        let mut defaults = GlobSetBuilder::new();
        for pattern in DEFAULT_EXCLUDES {
            add_pattern(&mut defaults, &fold_name(pattern))?;
        }
        let mut extra = GlobSetBuilder::new();
        for raw in extra_excludes {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            add_pattern(&mut extra, trimmed)?;
        }
        let build = |builder: GlobSetBuilder| {
            builder.build().map_err(|e| SyncError::InvalidPattern {
                pattern: "<combined>".into(),
                message: e.to_string(),
            })
        };
        Ok(Self {
            defaults: build(defaults)?,
            extra: build(extra)?,
            root: PathBuf::new(),
        })
    }

    /// Counts the sync root's own name for the default excludes, so `config.json` is left out of a
    /// root named `bruny`. A root that is itself excluded, such as `node_modules`, was chosen on
    /// purpose and does not count.
    fn inside(mut self, root: Option<&OsStr>) -> Self {
        if let Some(root) = root.map(Path::new)
            && !self.is_excluded(root)
        {
            self.root = root.to_owned();
        }
        self
    }

    /// Returns true if `rel_path` (relative to the sync root) should be excluded.
    pub fn is_excluded(&self, rel_path: &Path) -> bool {
        let normalized = normalize_rel_path(rel_path);
        if normalized.is_empty() {
            return false;
        }
        let in_root = normalize_rel_path(&self.root.join(rel_path));
        self.defaults.is_match(fold_name(&in_root)) || self.extra.is_match(&normalized)
    }
}

/// The same text for every name a Mac takes for the same file. APFS ignores case, also in
/// `node_moduleſ`. HFS+ ignores the invisible characters that git's `core.protectHFS` lists.
fn fold_name(name: &str) -> String {
    let visible = |c: &char| !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}');
    let name: String = name.chars().filter(visible).collect();
    name.to_uppercase().to_lowercase()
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
        if e.kind() == io::ErrorKind::NotFound {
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

    // Resolved, since `.` has no name.
    let resolved = fs::canonicalize(local_path)?;
    let root = if meta.is_dir() {
        Some(&*resolved)
    } else {
        resolved.parent()
    };
    let matcher = ExcludeMatcher::new(extra_excludes)?.inside(root.and_then(Path::file_name));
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
            fs::copy(local_path, &dest).map_err(|e| unreadable(local_path, rel, e))?;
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
    let mut entries = read_entries(src_dir, rel_dir)?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let rel_path = rel_dir.join(&name);
        if matcher.is_excluded(&rel_path) {
            stats.excluded_count += 1;
            continue;
        }

        let failed = |e| unreadable(&entry.path(), &rel_path, e);
        let file_type = entry.file_type().map_err(failed)?;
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
            fs::copy(entry.path(), &dst_path).map_err(failed)?;
            stats.file_count += 1;
        }
    }
    Ok(())
}

fn read_entries(dir: &Path, rel_dir: &Path) -> Result<Vec<fs::DirEntry>, SyncError> {
    let entries = fs::read_dir(dir).and_then(|entries| entries.collect());
    entries.map_err(|e| unreadable(dir, rel_dir, e))
}

/// Names what could not be read by its path in the sync root, or the root itself in full.
fn unreadable(path: &Path, rel_path: &Path, source: io::Error) -> SyncError {
    // It is the temporary folder that has no room, whichever file was next.
    if source.kind() == io::ErrorKind::StorageFull {
        return source.into();
    }
    let rel_path = normalize_rel_path(rel_path);
    let path = if rel_path.is_empty() {
        path.to_string_lossy().into_owned()
    } else {
        rel_path
    };
    SyncError::Stage { path, source }
}

/// Scans every regular file under `root` in deterministic order for the literal bytes `b"abx_"`.
pub fn scan_dir_for_secret(root: &Path) -> Result<(), SyncError> {
    scan_dir_inner(root, Path::new(""))
}

fn scan_dir_inner(dir: &Path, rel_dir: &Path) -> Result<(), SyncError> {
    let mut entries = read_entries(dir, rel_dir)?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let rel_path = rel_dir.join(&name);
        let failed = |e| unreadable(&entry.path(), &rel_path, e);
        let file_type = entry.file_type().map_err(failed)?;
        if file_type.is_dir() {
            scan_dir_inner(&entry.path(), &rel_path)?;
        } else if file_type.is_file()
            && file_contains_secret_prefix(&entry.path()).map_err(failed)?
        {
            return Err(SyncError::SecretBlocked {
                relative_path: normalize_rel_path(&rel_path),
            });
        }
    }
    Ok(())
}

fn file_contains_secret_prefix(path: &Path) -> io::Result<bool> {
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

/// The full path of a local folder or file as the user typed it, with `~` for the home folder.
pub(crate) fn full_local_path(typed: &Path) -> Result<PathBuf, String> {
    if typed.as_os_str().is_empty() {
        return Err("Local path is required".into());
    }
    let path = match (typed.strip_prefix("~"), dirs::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => typed.to_owned(),
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!(
            "\"{}\" is not a full path. Start it with / or ~/.",
            typed.display()
        ))
    }
}

fn push_failed(error: ProcessError) -> SyncError {
    SyncError::Cli(match error {
        ProcessError::TimedOut(limit) => format!(
            "The push did not finish within {} minutes. Some files may already be on the Machine; \
             push again to send the rest.",
            limit.as_secs() / 60
        ),
        e => e.to_string(),
    })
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
    let stdout = process::run(cmd, "", PUSH_TIMEOUT)
        .await
        .map_err(push_failed)?;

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

/// Checks the remote path of a pull.
fn pull_source(remote_path: &str) -> Result<String, SyncError> {
    let remote = normalize_remote_path(Some(remote_path))?
        .ok_or_else(|| SyncError::InvalidInput("Remote path is required".into()))?;
    if ExcludeMatcher::new(&[])?.is_excluded(Path::new(&remote)) {
        return Err(SyncError::InvalidInput(format!(
            "\"{remote}\" can't be pulled: it matches the default excludes."
        )));
    }
    Ok(remote)
}

/// Pulls remote files/artifacts into a temporary folder via `bruny pull --no-wake`. Nothing is
/// written to `local_path` yet.
pub async fn pull_with_cli(
    cli: &BrunyCli,
    vm_name: &str,
    remote_path: &str,
    local_path: &Path,
    folders: Arc<()>,
) -> Result<StagedPull, SyncError> {
    let vm = validate_vm_name(vm_name)?.to_owned();
    let remote = pull_source(remote_path)?;
    if local_path.as_os_str().is_empty() {
        return Err(SyncError::InvalidInput("Local path is required".into()));
    }
    if local_path.to_string_lossy().starts_with('-') {
        return Err(SyncError::InvalidInput(
            "Local path cannot start with '-'".into(),
        ));
    }

    let dir = PullFolder {
        dir: TempDir::new()?,
        _counted: folders,
    };
    // Only saves transferring them: `plan_pull` is what keeps them out. Bruny documents plain names
    // and `*.log`, so a pattern with a folder in it is left to `plan_pull`.
    let mut args: Vec<OsString> = Vec::new();
    for pattern in DEFAULT_EXCLUDES.iter().filter(|p| !p.contains('/')) {
        args.extend(["--exclude".into(), pattern.into()]);
    }
    args.extend([vm.clone().into(), remote.clone().into(), dir.path().into()]);
    let cmd = cli.background_command("pull", args);
    let stdout = run_while_arriving(cmd, dir.path(), PULL_QUIET_TIMEOUT).await?;

    Ok(StagedPull {
        dir,
        vm_name: vm,
        remote_path: remote,
        local_path: local_path.to_owned(),
        output: process::redact(stdout.trim()),
        plan: PullPlan::default(),
        written: 0,
        replaced: 0,
    })
}

/// Runs `cmd` for as long as something in `dir` changes at least once in `quiet`.
async fn run_while_arriving(
    cmd: Command,
    dir: &Path,
    quiet: Duration,
) -> Result<String, SyncError> {
    let run = process::run(cmd, "", Duration::MAX);
    tokio::pin!(run);
    let mut seen = None;
    let mut since = Instant::now();
    loop {
        tokio::select! {
            output = &mut run => return output.map_err(|e: ProcessError| SyncError::Cli(e.to_string())),
            () = tokio::time::sleep(quiet / 10) => {}
        }
        let dir = dir.to_owned();
        let now = tokio::task::spawn_blocking(move || arrived(&dir))
            .await
            .ok();
        if now != seen {
            seen = now;
            since = Instant::now();
        } else if since.elapsed() >= quiet {
            return Err(SyncError::Cli(format!(
                "The pull was stopped because nothing arrived for {}s",
                quiet.as_secs()
            )));
        }
    }
}

/// The number of entries under `dir`, their size, and when one last changed.
fn arrived(dir: &Path) -> (u64, u64, Option<SystemTime>) {
    let mut total = (0, 0, None);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let inside = if meta.is_dir() {
            arrived(&entry.path())
        } else {
            (0, 0, None)
        };
        total.0 += 1 + inside.0;
        total.1 += meta.len() + inside.1;
        total.2 = total.2.max(meta.modified().ok()).max(inside.2);
    }
    total
}

impl StagedPull {
    /// Copies what is planned into `local_path`. False if it stopped at something that is no
    /// longer as planned.
    async fn write(mut self) -> Result<(Self, bool), SyncError> {
        tokio::task::spawn_blocking(move || {
            let root = &self.local_path;
            let failed = |path: &Path, written, replaced, source| SyncError::Write {
                path: path.to_string_lossy().into_owned(),
                written,
                replaced,
                source,
            };
            fs::create_dir_all(root).map_err(|e| failed(root, self.written, self.replaced, e))?;
            for folder in &self.plan.folders {
                match fs::create_dir(root.join(folder)) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                        return Err(failed(folder, self.written, self.replaced, e));
                    }
                    _ if !is_folder(root, folder) => return Ok((self, false)),
                    _ => {}
                }
            }
            for PulledFile { path, replaces } in &self.plan.files {
                let from = self.dir.path().join(path);
                if !path.parent().is_none_or(|folder| is_folder(root, folder))
                    || !write_pulled(&from, &root.join(path), *replaces)
                        .map_err(|e| failed(path, self.written, self.replaced, e))?
                {
                    return Ok((self, false));
                }
                self.written += 1;
                self.replaced += usize::from(replaces.is_some());
            }
            Ok((self, true))
        })
        .await
        .map_err(|e| SyncError::App(format!("pull task failed: {e}")))?
    }
}

/// Whether `folder` in `root` is there without going through a symlink.
fn is_folder(root: &Path, folder: &Path) -> bool {
    let mut parts = folder.ancestors().filter(|p| !p.as_os_str().is_empty());
    parts.all(|part| fs::symlink_metadata(root.join(part)).is_ok_and(|meta| meta.is_dir()))
}

/// What copying `pulled` into `local_path`, as it is now, would change.
async fn plan_against(
    pulled: &Path,
    remote_path: &str,
    local_path: &Path,
) -> Result<PullPlan, SyncError> {
    let (pulled, local_path) = (pulled.to_owned(), local_path.to_owned());
    // With a trailing slash, what was pulled does not have the remote folder's name in it.
    let root = Path::new(remote_path).file_name().map(OsStr::to_owned);
    tokio::task::spawn_blocking(move || {
        let matcher = ExcludeMatcher::new(&[])?.inside(root.as_deref());
        let mut plan = PullPlan::default();
        plan_pull(&pulled, Path::new(""), &local_path, &matcher, &mut plan)?;
        Ok(plan)
    })
    .await
    .map_err(|e| SyncError::App(format!("pull task failed: {e}")))?
}

/// Plans the non-excluded folders and regular files under `src_dir`, leaving out symlinks and files
/// that are the same locally. Fails if one would be written through a local symlink.
fn plan_pull(
    src_dir: &Path,
    rel_dir: &Path,
    local_root: &Path,
    matcher: &ExcludeMatcher,
    plan: &mut PullPlan,
) -> Result<(), SyncError> {
    let mut entries: Vec<_> = fs::read_dir(src_dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = rel_dir.join(entry.file_name());
        if matcher.is_excluded(&path) {
            plan.excluded_count += 1;
            continue;
        }
        let pulled = entry.metadata()?;
        if pulled.is_symlink() {
            plan.skipped_symlinks += 1;
            continue;
        }

        let local = local_root.join(&path);
        let existing = match fs::symlink_metadata(&local) {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if existing
            .as_ref()
            .is_some_and(|e| e.file_type() != pulled.file_type())
        {
            return Err(SyncError::InvalidInput(format!(
                "\"{}\" in the local folder is a symlink or a different kind of file.",
                normalize_rel_path(&path)
            )));
        }

        if pulled.is_dir() {
            plan.folders.push(path.clone());
            plan_pull(&entry.path(), &path, local_root, matcher, plan)?;
        } else if pulled.is_file() {
            let replaces = existing.as_ref().map(|_| hash_file(&local)).transpose()?;
            let same = existing.is_some_and(|e| e.permissions() == pulled.permissions())
                && replaces == Some(hash_file(&entry.path())?);
            if !same {
                plan.files.push(PulledFile { path, replaces });
            }
        }
    }
    Ok(())
}

fn hash_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(hasher.finalize().into())
}

/// Copies one file with its mode and modification time, unless what is at `to` is not what it was
/// meant to replace. It is renamed into place, so it is never half there and never written through
/// a symlink.
fn write_pulled(from: &Path, to: &Path, replaces: Option<[u8; 32]>) -> io::Result<bool> {
    let mut source = File::open(from)?;
    let meta = source.metadata()?;
    let mut file = NamedTempFile::new_in(to.parent().unwrap_or(to))?;
    io::copy(&mut source, &mut file)?;
    file.as_file().set_permissions(meta.permissions())?;
    file.as_file().set_modified(meta.modified()?)?;

    let there = match fs::symlink_metadata(to) {
        Ok(meta) if meta.is_file() => Some(hash_file(to)?),
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if there != replaces {
        return Ok(false);
    }
    if replaces.is_some() {
        file.persist(to)?;
        return Ok(true);
    }
    match file.persist_noclobber(to) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        // exFAT cannot rename this way; that nothing was there is checked above.
        Err(e) => Ok(e.file.persist(to).map(|_| true)?),
    }
}

impl App {
    /// Pushes `local_path` to `vm_id` through staging + `abx_` scanning.
    /// When `background` is false, wakes a Paused Machine explicitly via REST before pushing.
    /// When `background` is true, never wakes the Machine and always passes `--no-wake`.
    pub async fn push_folder(
        self: &Arc<Self>,
        vm_id: &str,
        local_path: &Path,
        remote_path: Option<&str>,
        extra_excludes: &[String],
        background: bool,
    ) -> Result<PushResult, SyncError> {
        let local_path = full_local_path(local_path).map_err(SyncError::InvalidInput)?;
        let local_owned = local_path.clone();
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
            self.wake_without_t3(vm_id)
                .await
                .map_err(|e| SyncError::App(format!("{e:#}")))?;
        }

        let mut args: Vec<OsString> =
            vec![vm.name.clone().into(), staged.push_source.clone().into()];
        if let Some(ref dest) = remote {
            args.push(dest.into());
        }

        let cmd = cli.background_command("push", args);
        let stdout = process::run(cmd, "", PUSH_TIMEOUT)
            .await
            .map_err(push_failed)?;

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

    /// Pulls `remote_path` from `vm_id` into `local_path`, asking first if that replaces files.
    /// How it goes is in the `pulls` topic too.
    /// When `background` is false, wakes a Paused Machine explicitly via REST before pulling.
    /// When `background` is true, never wakes the Machine and always passes `--no-wake`.
    pub async fn pull_folder(
        self: &Arc<Self>,
        vm_id: &str,
        remote_path: &str,
        local_path: &Path,
        background: bool,
    ) -> Result<PullState, SyncError> {
        // Connecting forgets the pulls of the account before, so not after this one is there.
        self.setup().await;
        let (going, mut stopped) = oneshot::channel();
        let pull = Pull {
            state: PullState::Running,
            staged: None,
            _going: going,
        };
        let before = {
            let mut latest = self.pulls.latest.lock().unwrap();
            if latest
                .get(vm_id)
                .is_some_and(|p| matches!(p.state, PullState::Running | PullState::Writing))
            {
                return Err(SyncError::App(
                    "A pull from this Machine is still running".into(),
                ));
            }
            latest.insert(vm_id.to_owned(), pull)
        };
        drop(before);
        self.emit("pulls", &self.pulls());
        let result = async {
            let staged = self
                .pull_staged(vm_id, remote_path, local_path, background, &mut stopped)
                .await?;
            self.set_pull(vm_id, &mut stopped, PullState::Writing, None)?;
            self.write_or_ask(staged).await
        }
        .await;
        self.pull_ended(vm_id, &mut stopped, result)
    }

    async fn pull_staged(
        self: &Arc<Self>,
        vm_id: &str,
        remote_path: &str,
        local_path: &Path,
        background: bool,
        stopped: &mut oneshot::Receiver<()>,
    ) -> Result<StagedPull, SyncError> {
        let remote = pull_source(remote_path)?;
        let local_path = full_local_path(local_path).map_err(SyncError::InvalidInput)?;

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
            self.wake_without_t3(vm_id)
                .await
                .map_err(|e| SyncError::App(format!("{e:#}")))?;
        }

        // Dropping the pull kills `bruny` and deletes the folder. The wake above always finishes.
        let folders = self.pulls.folders.clone();
        tokio::select! {
            biased;
            _ = stopped => Err(SyncError::Cancelled),
            staged = pull_with_cli(&cli, &vm.name, &remote, &local_path, folders) => staged,
        }
    }

    /// The latest pull from each Machine, by VM id.
    pub fn pulls(&self) -> BTreeMap<String, PullState> {
        let latest = self.pulls.latest.lock().unwrap();
        let states = latest.iter();
        states
            .map(|(id, pull)| (id.clone(), pull.state.clone()))
            .collect()
    }

    /// Writes the pull the user was asked about. Asks again if the local files have changed since.
    pub async fn confirm_pull(&self, vm_id: &str, pull_id: &str) -> Result<PullState, SyncError> {
        let (going, mut stopped) = oneshot::channel();
        let staged = {
            let mut latest = self.pulls.latest.lock().unwrap();
            latest.get_mut(vm_id).and_then(|pull| match &pull.state {
                PullState::NeedsConfirmation { pull_id: asked, .. } if asked == pull_id => {
                    pull.state = PullState::Writing;
                    pull._going = going;
                    pull.staged.take()
                }
                _ => None,
            })
        };
        let staged = staged
            .ok_or_else(|| SyncError::App("This pull is no longer waiting. Pull again.".into()))?;
        self.emit("pulls", &self.pulls());
        let result = self.write_or_ask(staged).await;
        self.pull_ended(vm_id, &mut stopped, result)
    }

    /// Stops a pull that is still arriving, or forgets the one the user was asked about.
    pub fn cancel_pull(&self, vm_id: &str) {
        self.forget_pulls(|id, state| {
            let cancellable = matches!(
                state,
                PullState::Running | PullState::NeedsConfirmation { .. }
            );
            id == vm_id && cancellable
        });
    }

    /// Stops and forgets every pull that `which` picks. One that writes finishes that first.
    pub(crate) fn forget_pulls(&self, which: impl Fn(&str, &PullState) -> bool) {
        let staged: Vec<_> = {
            let mut latest = self.pulls.latest.lock().unwrap();
            let picked = latest.iter().filter(|(id, pull)| which(id, &pull.state));
            let picked: Vec<_> = picked.map(|(id, _)| id.clone()).collect();
            if picked.is_empty() {
                return;
            }
            // Drop each sender before a new pull can take its place. Only keep the folders.
            picked
                .iter()
                .filter_map(|id| latest.remove(id)?.staged)
                .collect()
        };
        self.emit("pulls", &self.pulls());
        // Deleting a large folder takes a while.
        if !staged.is_empty() {
            std::thread::spawn(move || drop(staged));
        }
    }

    /// Stops every pull and waits a moment for their folders to be deleted, before the app ends.
    pub fn close_pulls(&self) {
        self.forget_pulls(|_, _| true);
        let until = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&self.pulls.folders) > 1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Shows how the pull goes, unless it was stopped.
    fn set_pull(
        &self,
        vm_id: &str,
        stopped: &mut oneshot::Receiver<()>,
        state: PullState,
        staged: Option<StagedPull>,
    ) -> Result<(), SyncError> {
        {
            let mut latest = self.pulls.latest.lock().unwrap();
            // The entry may be a newer pull's by now.
            match (stopped.try_recv(), latest.get_mut(vm_id)) {
                (Err(oneshot::error::TryRecvError::Empty), Some(pull)) => {
                    pull.state = state;
                    pull.staged = staged;
                }
                _ => return Err(SyncError::Cancelled),
            }
        }
        self.emit("pulls", &self.pulls());
        Ok(())
    }

    fn pull_ended(
        &self,
        vm_id: &str,
        stopped: &mut oneshot::Receiver<()>,
        result: Result<(PullState, Option<StagedPull>), SyncError>,
    ) -> Result<PullState, SyncError> {
        match result {
            Ok((state, staged)) => {
                self.set_pull(vm_id, stopped, state.clone(), staged)?;
                Ok(state)
            }
            Err(e) => {
                let error = process::redact(&e.to_string());
                self.set_pull(vm_id, stopped, PullState::Failed { error }, None)?;
                Err(e)
            }
        }
    }

    /// Writes `staged`, or hands it back with a question if that would replace files the user has
    /// not agreed to.
    async fn write_or_ask(
        &self,
        mut staged: StagedPull,
    ) -> Result<(PullState, Option<StagedPull>), SyncError> {
        let _writing = self.pulls.writing.lock().await;
        loop {
            let plan =
                plan_against(staged.dir.path(), &staged.remote_path, &staged.local_path).await?;
            let agreed = plan == staged.plan;
            staged.plan = plan;
            let replaced = staged.plan.files.iter().filter(|f| f.replaces.is_some());
            let replaced: Vec<_> = replaced.map(|f| normalize_rel_path(&f.path)).collect();
            if !agreed && !replaced.is_empty() {
                let question = PullState::NeedsConfirmation {
                    pull_id: uuid::Uuid::new_v4().to_string(),
                    replaced_count: replaced.len(),
                    replaced: replaced.into_iter().take(NAMED_FILES).collect(),
                };
                return Ok((question, Some(staged)));
            }

            let done;
            (staged, done) = staged.write().await?;
            if done {
                let result = PullResult {
                    vm_name: staged.vm_name,
                    remote_path: staged.remote_path,
                    local_path: staged.local_path.to_string_lossy().into_owned(),
                    file_count: staged.written,
                    excluded_count: staged.plan.excluded_count,
                    skipped_symlinks: staged.plan.skipped_symlinks,
                    output: staged.output,
                };
                return Ok((PullState::Pulled(result), None));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_path_is_made_full_or_refused() {
        let full = |typed: &str| full_local_path(Path::new(typed));
        let home = dirs::home_dir().unwrap();
        assert_eq!(full("~"), Ok(home.clone()));
        assert_eq!(full("~/Projects/out"), Ok(home.join("Projects/out")));
        assert_eq!(full("/tmp/~/out"), Ok("/tmp/~/out".into()));
        for typed in ["Projects/out", "./out", "~worker/out", "-out", ""] {
            assert!(full(typed).is_err(), "{typed}");
        }
    }

    #[test]
    fn a_push_that_takes_too_long_says_what_to_do() {
        let late = push_failed(ProcessError::TimedOut(PUSH_TIMEOUT)).to_string();
        assert!(late.contains("within 60 minutes"), "{late}");
        assert!(late.contains("push again to send the rest"), "{late}");
    }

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
            ".ENV",
            "sub/.Git/hooks/pre-commit",
            "certs/server.PEM",
            // The same names to APFS: a long s and a Kelvin sign.
            "node_module\u{17f}/pkg/index.js",
            "id.\u{212a}ey",
            // The same name to HFS+.
            ".g\u{200c}it/hooks/pre-commit",
            "\u{feff}.env",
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
    fn default_excludes_count_the_name_of_the_root() {
        let inside = |root: &str, extra: &[String]| {
            let matcher = ExcludeMatcher::new(extra).unwrap();
            matcher.inside(Some(OsStr::new(root)))
        };
        let excluded = |root, path| inside(root, &[]).is_excluded(Path::new(path));
        assert!(excluded("bruny", "config.json"));
        assert!(excluded("Bruny", "config.json"));
        assert!(!excluded("bruny", "notes.txt"));
        assert!(!excluded("app", "config.json"));
        for root in ["node_modules", ".git"] {
            assert!(!excluded(root, "config"));
            assert!(excluded(root, "pkg/.env"));
        }
        assert!(!inside("dist", &["dist".into()]).is_excluded(Path::new("app.js")));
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
        assert!(!matcher.is_excluded(Path::new("DIST/BUILD")));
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

    fn staged(files: &[(&str, &str)], local: &Path) -> StagedPull {
        let dir = TempDir::new().unwrap();
        for (path, content) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        StagedPull {
            dir: PullFolder {
                dir,
                _counted: Arc::default(),
            },
            vm_name: "calm-otter".into(),
            remote_path: "work/app/".into(),
            local_path: local.to_owned(),
            output: String::new(),
            plan: PullPlan::default(),
            written: 0,
            replaced: 0,
        }
    }

    #[tokio::test]
    async fn a_pull_stops_at_a_file_that_changed_after_the_check() {
        let local = TempDir::new().unwrap();
        let at = |path: &str| local.path().join(path);
        fs::write(at("b.txt"), "old").unwrap();
        let mut pull = staged(&[("a.txt", "theirs"), ("b.txt", "theirs")], local.path());
        pull.plan = plan_against(pull.dir.path(), "work/app/", local.path())
            .await
            .unwrap();

        fs::write(at("b.txt"), "saved meanwhile").unwrap();
        let (mut pull, done) = pull.write().await.unwrap();
        assert!(!done);
        assert_eq!(fs::read_to_string(at("a.txt")).unwrap(), "theirs");
        assert_eq!(fs::read_to_string(at("b.txt")).unwrap(), "saved meanwhile");

        fs::write(at("a.txt"), "made meanwhile").unwrap();
        pull.plan.files.truncate(1);
        assert!(!pull.write().await.unwrap().1);
        assert_eq!(fs::read_to_string(at("a.txt")).unwrap(), "made meanwhile");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_pull_stops_at_a_folder_that_became_a_symlink_after_the_check() {
        let (local, outside) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let mut pull = staged(&[("dist/app.js", "theirs")], local.path());
        pull.plan = plan_against(pull.dir.path(), "work/app/", local.path())
            .await
            .unwrap();
        std::os::unix::fs::symlink(outside.path(), local.path().join("dist")).unwrap();
        assert!(!pull.write().await.unwrap().1);
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    fn app(home: &Path) -> Arc<App> {
        App::new(
            crate::paths::AppPaths::under(home),
            Default::default(),
            Arc::new(crate::clock::SystemClock),
            Arc::new(crate::contracts::NoPoolLeaseGuard),
            Box::new(|_, _| {}),
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_does_not_wait_for_the_folder_to_be_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let (home, local) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let app = app(home.path());
        let staged = staged(&[("locked/a.txt", "theirs")], local.path());
        let folder = staged.dir.path().to_owned();
        let lock = |mode| {
            let locked = folder.join("locked");
            fs::set_permissions(locked, fs::Permissions::from_mode(mode)).unwrap();
        };
        // It cannot be deleted until it is unlocked, which is tried for 0.2s.
        lock(0o555);
        let (going, mut stopped) = oneshot::channel();
        let pull = Pull {
            state: PullState::Running,
            staged: Some(staged),
            _going: going,
        };
        app.pulls.latest.lock().unwrap().insert("vm-1".into(), pull);
        let start = Instant::now();
        app.cancel_pull("vm-1");
        assert!(start.elapsed() < Duration::from_millis(150));
        let cancelled = stopped.try_recv();
        lock(0o755);
        assert_eq!(cancelled, Err(oneshot::error::TryRecvError::Closed));
        while folder.exists() {
            assert!(start.elapsed() < Duration::from_secs(5), "not deleted");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_pull_cancelled_as_it_ends_shows_nothing() {
        let (home, local) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let app = app(home.path());
        let start = || {
            let (going, stopped) = oneshot::channel();
            let pull = Pull {
                state: PullState::Running,
                staged: None,
                _going: going,
            };
            let mut latest = app.pulls.latest.lock().unwrap();
            latest.insert("vm-1".into(), pull);
            stopped
        };
        let question = PullState::NeedsConfirmation {
            pull_id: "pull-1".into(),
            replaced_count: 1,
            replaced: vec!["a.txt".into()],
        };

        let mut stopped = start();
        app.cancel_pull("vm-1");
        let arrived = app.set_pull("vm-1", &mut stopped, PullState::Writing, None);
        assert!(matches!(arrived, Err(SyncError::Cancelled)));
        let _newer = start();
        let waiting = Some(staged(&[("a.txt", "theirs")], local.path()));
        let ended = app.pull_ended("vm-1", &mut stopped, Ok((question, waiting)));
        assert!(matches!(ended, Err(SyncError::Cancelled)));
        assert_eq!(app.pulls()["vm-1"], PullState::Running);
    }

    #[tokio::test]
    async fn one_pull_writes_at_a_time() {
        let (home, local) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let app = app(home.path());
        let writing = app.pulls.writing.lock().await;
        let pull = app.write_or_ask(staged(&[("a.txt", "theirs")], local.path()));
        tokio::pin!(pull);
        let early = tokio::time::timeout(Duration::from_millis(300), &mut pull).await;
        assert!(early.is_err());
        assert!(!local.path().join("a.txt").exists());
        drop(writing);
        pull.await.unwrap();
        assert!(local.path().join("a.txt").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_pull_lasts_as_long_as_something_arrives() {
        let dir = TempDir::new().unwrap();
        let sh = |script: &str| {
            let mut cmd = process::command("sh");
            cmd.args(["-c", script]).current_dir(dir.path());
            cmd
        };
        let quiet = Duration::from_secs(1);
        let slow = "for i in 1 2 3 4 5 6; do echo $i >> big; sleep 0.4; done; echo done";
        let output = run_while_arriving(sh(slow), dir.path(), quiet).await;
        assert_eq!(output.unwrap(), "done\n");

        let stuck = run_while_arriving(sh("sleep 20"), dir.path(), quiet).await;
        let error = stuck.unwrap_err().to_string();
        assert!(error.contains("nothing arrived for 1s"), "{error}");
    }
}
