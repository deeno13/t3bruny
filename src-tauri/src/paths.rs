//! Every location t3bruny reads or writes, in one place so tests can move them all to a temp dir.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

const APP_DIR: &str = "dev.t3bruny.app";
/// Where `bruny-pool` keeps its Leases, below the home directory.
const POOL_LOCK_DIR: &str = ".cache/bruny-pool/locks";

#[derive(Clone, Debug)]
pub struct AppPaths {
    home_dir: PathBuf,
    data_dir: PathBuf,
    cache_dir: PathBuf,
    config_dir: PathBuf,
    cli_dirs: Vec<PathBuf>,
    t3_bin: PathBuf,
    pool_lock_dir: PathBuf,
}

impl AppPaths {
    /// The current user's locations on this platform.
    pub fn for_user() -> Result<Self> {
        let home = dirs::home_dir().context("no home directory")?;
        Ok(Self {
            home_dir: home.clone(),
            data_dir: dirs::data_dir()
                .context("no app data directory")?
                .join(APP_DIR),
            cache_dir: dirs::cache_dir()
                .context("no cache directory")?
                .join(APP_DIR),
            config_dir: dirs::config_dir().context("no config directory")?,
            cli_dirs: vec![
                home.join(".local/bin"),
                "/usr/local/bin".into(),
                "/opt/homebrew/bin".into(),
            ],
            t3_bin: home.join(".t3/bin"),
            pool_lock_dir: home.join(POOL_LOCK_DIR),
        })
    }

    /// Everything below `root`, for tests.
    pub fn under(root: &Path) -> Self {
        Self {
            home_dir: root.join("home"),
            data_dir: root.join("Application Support").join(APP_DIR),
            cache_dir: root.join("Caches").join(APP_DIR),
            config_dir: root.join("Application Support"),
            cli_dirs: vec![root.join("bin")],
            t3_bin: root.join(".t3/bin"),
            pool_lock_dir: root.join(POOL_LOCK_DIR),
        }
    }

    /// Where coding agents keep their config files.
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn state_file(&self) -> PathBuf {
        self.data_dir.join("state.json")
    }

    pub fn catalog_file(&self) -> PathBuf {
        self.cache_dir.join("catalog.json")
    }

    /// What is recorded of a T3-Managed Machine's T3 state, all from one T3 server version.
    pub fn recordings_dir(&self, vm_id: &str) -> PathBuf {
        let machine = format!("vm-{}", urlencoding::encode(vm_id));
        self.cache_dir.join("recordings").join(machine)
    }

    /// The command T3 Code Desktop installs for itself; it runs the app's own version.
    pub fn t3_desktop_cli(&self) -> PathBuf {
        self.t3_bin
            .join(if cfg!(windows) { "t3.cmd" } else { "t3" })
    }

    /// The app-owned SSH identity and `known_hosts` (ADR-0003).
    pub fn ssh_dir(&self) -> PathBuf {
        self.data_dir.join("ssh")
    }

    /// The chat messages accepted for a machine that it does not have yet.
    pub fn queue_file(&self, vm_id: &str) -> PathBuf {
        let name = format!("{}.json", urlencoding::encode(vm_id));
        self.data_dir.join("queued").join(name)
    }

    /// The `bruny` CLI's own config: `~/Library/Application Support/bruny/config.json` on macOS,
    /// `~/.config/bruny/config.json` on Linux. One inside WSL is read through `wsl.exe` instead.
    pub fn bruny_cli_config(&self) -> PathBuf {
        self.config_dir.join("bruny").join("config.json")
    }

    /// The Worker Pool's Leases on this computer, shared with `bruny-pool` (ADR-0005).
    pub fn pool_lock_dir(&self) -> &Path {
        &self.pool_lock_dir
    }

    /// Where the `bruny` installer puts the CLI. GUI apps don't inherit the shell's `PATH`.
    pub fn cli_dirs(&self) -> &[PathBuf] {
        &self.cli_dirs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paths_stay_under_their_root() {
        let root = Path::new("/tmp/t3bruny-test");
        let paths = AppPaths::under(root);
        for path in [
            paths.state_file(),
            paths.ssh_dir(),
            paths.recordings_dir("a/../../b"),
            paths.queue_file("vm-1"),
            paths.cache_dir().into(),
            paths.bruny_cli_config(),
            paths.home_dir().into(),
        ] {
            assert!(path.starts_with(root), "{}", path.display());
        }
        assert!(paths.ssh_dir().starts_with(paths.data_dir()));
    }

    #[test]
    fn user_paths_match_the_bruny_cli_config_location() {
        let config = AppPaths::for_user().unwrap().bruny_cli_config();
        if cfg!(target_os = "macos") {
            assert!(config.ends_with("Library/Application Support/bruny/config.json"));
        } else {
            assert!(config.ends_with("bruny/config.json"));
        }
    }
}
