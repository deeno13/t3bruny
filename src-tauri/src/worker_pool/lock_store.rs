//! The Lease store, wire-compatible with `bruny-pool`: a directory `<worker>.lock` holding
//! `lease.json`, under `~/.cache/bruny-pool/locks` on the lock host (ADR-0005).
//!
//! `mkdir` is the lock. Reclaiming a stale or orphaned lock is `rm -rf` then `mkdir`, which is not
//! atomic, as in `bruny-pool`: two clients that both saw the old lock can each remove and take it,
//! the second removing the first's new one. Removing here first checks that `lease.json` is still
//! what was judged, which narrows that window but cannot close it.

use crate::clock::SharedClock;
use crate::process;
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

/// A lock directory without a readable Lease is an orphan once older than this.
const ORPHAN_AGE_SECS: i64 = 30;
/// For one command on the lock host, connecting included.
const SSH_TIMEOUT: Duration = Duration::from_secs(8);
const REMOTE_ROOT: &str = r#"set -u
root="$HOME/.cache/bruny-pool/locks"
mkdir -p "$root" || exit 1
"#;

/// `lease.json`. Fields another client left out read as empty or zero.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lease {
    pub worker: String,
    pub owner: String,
    pub host: String,
    pub label: String,
    /// Unix seconds by the lock host's clock, as is `expires_at`.
    pub acquired_at: i64,
    pub expires_at: i64,
}

impl Lease {
    /// `None` for what `bruny-pool` cannot read either.
    fn parse(json: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(json).ok()?;
        if value.is_null() {
            return None;
        }
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
        let seconds = |key: &str| value[key].as_f64().unwrap_or_default() as i64;
        Some(Self {
            worker: text("worker"),
            owner: text("owner"),
            host: text("host"),
            label: text("label"),
            acquired_at: seconds("acquired_at"),
            expires_at: seconds("expires_at"),
        })
    }

    pub fn is_stale(&self, now: i64) -> bool {
        self.expires_at != 0 && now > self.expires_at
    }
}

/// Who is asking for a Lease.
#[derive(Clone, Debug)]
pub struct Holder {
    pub owner: String,
    pub host: String,
    pub label: String,
}

/// One lock directory as found.
#[derive(Clone, Debug)]
pub struct Entry {
    mtime: i64,
    /// The bytes of `lease.json`, if there is one.
    raw: Option<Vec<u8>>,
}

impl Entry {
    pub fn lease(&self) -> Option<Lease> {
        Lease::parse(self.raw.as_deref()?)
    }

    fn is_reclaimable(&self, now: i64) -> bool {
        match self.lease() {
            Some(lease) => lease.is_stale(now),
            None => now - self.mtime > ORPHAN_AGE_SECS,
        }
    }
}

/// Every lock, and the lock host's time when they were read.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub now: i64,
    /// By Worker name.
    pub locks: BTreeMap<String, Entry>,
}

impl Snapshot {
    /// The unexpired Lease on `worker`, whoever holds it.
    pub fn live(&self, worker: &str) -> Option<Lease> {
        let lease = self.locks.get(worker)?.lease()?;
        (!lease.is_stale(self.now)).then_some(lease)
    }

    /// The unexpired Lease on `worker` held by a host other than `host`.
    pub fn foreign(&self, worker: &str, host: &str) -> Option<Lease> {
        self.live(worker)
            .filter(|lease| !lease.host.is_empty() && lease.host != host)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Acquire {
    Acquired { lease: Lease, reclaimed: bool },
    Held(Lease),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Release {
    Released,
    HeldElsewhere(Lease),
}

pub enum LockStore {
    /// The locks of this computer.
    Local { root: PathBuf, clock: SharedClock },
    /// Those of another, over SSH. `ssh` is the program and any arguments before SSH's own.
    Remote { ssh: Vec<OsString>, host: String },
}

/// The store in use and what was in it when opened.
pub struct Opened {
    pub store: LockStore,
    pub snapshot: Snapshot,
    /// The lock host could not be reached, so these are only this computer's Leases.
    pub using_fallback: bool,
    /// Why it could not.
    pub fallback_reason: Option<String>,
}

/// Whether the configured lock host is this computer, known here as `this_host`.
pub fn is_local(lock_host: &str, this_host: &str) -> bool {
    let host = lock_host.trim().to_lowercase();
    host.is_empty() || host == "local" || host == "localhost" || host == this_host
}

/// The lock host's store, or `local`'s when there is no other host or it does not answer.
pub async fn open(
    lock_host: &str,
    this_host: &str,
    ssh: Vec<OsString>,
    local: LockStore,
) -> Result<Opened> {
    let mut using_fallback = false;
    let mut fallback_reason = None;
    if !is_local(lock_host, this_host) {
        let store = LockStore::Remote {
            ssh,
            host: lock_host.trim().to_owned(),
        };
        match store.snapshot().await {
            Ok(snapshot) => {
                return Ok(Opened {
                    store,
                    snapshot,
                    using_fallback,
                    fallback_reason,
                });
            }
            Err(e) => {
                tracing::warn!("lock host unreachable, using local locks: {e:#}");
                using_fallback = true;
                // `ssh` puts why on its last line, below any warnings.
                let why = format!("{e:#}");
                fallback_reason = Some(why.lines().last().unwrap_or_default().to_owned());
            }
        }
    }
    let snapshot = local.snapshot().await?;
    Ok(Opened {
        store: local,
        snapshot,
        using_fallback,
        fallback_reason,
    })
}

impl LockStore {
    pub async fn snapshot(&self) -> Result<Snapshot> {
        match self {
            Self::Local { root, clock } => {
                fs::create_dir_all(root)?;
                let mut locks = BTreeMap::new();
                for dir in fs::read_dir(root)? {
                    let dir = dir?.path();
                    let Some(worker) = dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .and_then(|n| n.strip_suffix(".lock"))
                    else {
                        continue;
                    };
                    // Gone since it was listed.
                    let Ok(metadata) = fs::metadata(&dir) else {
                        continue;
                    };
                    if !metadata.is_dir() {
                        continue;
                    }
                    let mtime = metadata.modified()?.duration_since(UNIX_EPOCH)?.as_secs();
                    let entry = Entry {
                        mtime: mtime as i64,
                        raw: fs::read(dir.join("lease.json")).ok(),
                    };
                    locks.insert(worker.to_owned(), entry);
                }
                Ok(Snapshot {
                    now: clock.now().timestamp(),
                    locks,
                })
            }
            Self::Remote { .. } => {
                let script = r#"echo "now $(date +%s)"
for d in "$root"/*.lock; do
  [ -d "$d" ] || continue
  m=$(stat -c %Y "$d" 2>/dev/null || stat -f %m "$d" 2>/dev/null) || continue
  c=-
  [ -f "$d/lease.json" ] && c=":$(base64 < "$d/lease.json" | tr -d '\n')"
  n=${d##*/}
  printf '%s\n' "lock $m $c ${n%.lock}"
done
exit 0"#;
                parse_snapshot(&self.remote(script).await?)
            }
        }
    }

    /// Takes the lock, reclaiming a stale Lease or an orphaned directory.
    pub async fn acquire(&self, worker: &str, holder: &Holder, ttl_secs: u64) -> Result<Acquire> {
        let mut reclaimed = false;
        let mut held = Lease::default();
        for _ in 0..2 {
            if let Some(lease) = self.create(worker, holder, ttl_secs).await? {
                return Ok(Acquire::Acquired { lease, reclaimed });
            }
            let snapshot = self.snapshot().await?;
            let Some(entry) = snapshot.locks.get(worker) else {
                continue;
            };
            held = entry.lease().unwrap_or_default();
            if !entry.is_reclaimable(snapshot.now) {
                break;
            }
            reclaimed |= self.remove_if(worker, entry.raw.as_deref()).await?;
        }
        Ok(Acquire::Held(held))
    }

    /// Removes the Lease. Without `force`, another host's stays unless it is stale.
    pub async fn release(&self, worker: &str, host: &str, force: bool) -> Result<Release> {
        let snapshot = self.snapshot().await?;
        let Some(entry) = snapshot.locks.get(worker) else {
            return Ok(Release::Released);
        };
        if !force && let Some(lease) = snapshot.foreign(worker, host) {
            return Ok(Release::HeldElsewhere(lease));
        }
        if !self.remove_if(worker, entry.raw.as_deref()).await? {
            bail!("The Lease on {worker} changed meanwhile; try again");
        }
        Ok(Release::Released)
    }

    /// `None` when the lock is taken.
    async fn create(&self, worker: &str, holder: &Holder, ttl_secs: u64) -> Result<Option<Lease>> {
        // The first four fields, written out the same for both stores.
        let head = [
            ("worker", worker),
            ("owner", &holder.owner),
            ("host", &holder.host),
            ("label", &holder.label),
        ]
        .map(|(key, value)| format!("\"{key}\": {}", Value::from(value)))
        .join(", ");
        let ttl = i64::try_from(ttl_secs).context("the Lease TTL is too long")?;
        let lease = |now: i64| Lease {
            worker: worker.to_owned(),
            owner: holder.owner.clone(),
            host: holder.host.clone(),
            label: holder.label.clone(),
            acquired_at: now,
            expires_at: now.saturating_add(ttl),
        };
        match self {
            Self::Local { root, clock } => {
                fs::create_dir_all(root)?;
                let dir = root.join(format!("{worker}.lock"));
                match fs::create_dir(&dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(None),
                    Err(e) => return Err(e.into()),
                }
                let lease = lease(clock.now().timestamp());
                let json = format!(
                    "{{{head}, \"acquired_at\": {}, \"expires_at\": {}}}",
                    lease.acquired_at, lease.expires_at
                );
                fs::write(dir.join("lease.json"), json)?;
                Ok(Some(lease))
            }
            Self::Remote { .. } => {
                let script = format!(
                    r#"d="$root"/{dir}
now=$(date +%s)
if mkdir "$d" 2>/dev/null; then
  printf '{{%s, "acquired_at": %s, "expires_at": %s}}' {head} "$now" "$((now + {ttl}))" > "$d/lease.json" || exit 1
  echo "created $now"
elif [ -d "$d" ]; then
  echo exists
else
  exit 1
fi"#,
                    dir = quote(&format!("{worker}.lock")),
                    head = quote(&head),
                );
                let answer = self.remote(&script).await?;
                match answer.trim() {
                    "exists" => Ok(None),
                    other => {
                        let now = other.strip_prefix("created ").and_then(|n| n.parse().ok());
                        Ok(Some(lease(now.context("the lock host answered nonsense")?)))
                    }
                }
            }
        }
    }

    /// Removes the lock if `lease.json` still is `expected`; true when there is no lock left.
    async fn remove_if(&self, worker: &str, expected: Option<&[u8]>) -> Result<bool> {
        match self {
            Self::Local { root, .. } => {
                let dir = root.join(format!("{worker}.lock"));
                if dir.exists() && fs::read(dir.join("lease.json")).ok().as_deref() != expected {
                    return Ok(false);
                }
                match fs::remove_dir_all(&dir) {
                    Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
                    _ => Ok(true),
                }
            }
            Self::Remote { .. } => {
                let expected =
                    expected.map_or("-".to_owned(), |raw| format!(":{}", STANDARD.encode(raw)));
                let script = format!(
                    r#"d="$root"/{dir}
[ -d "$d" ] || {{ echo removed; exit 0; }}
c=-
[ -f "$d/lease.json" ] && c=":$(base64 < "$d/lease.json" | tr -d '\n')"
if [ "$c" = {expected} ]; then
  rm -rf "$d" || exit 1
  echo removed
else
  echo changed
fi"#,
                    dir = quote(&format!("{worker}.lock")),
                    expected = quote(&expected),
                );
                Ok(self.remote(&script).await?.trim() == "removed")
            }
        }
    }

    /// Runs `script` in a POSIX shell on the lock host, below `REMOTE_ROOT`.
    async fn remote(&self, script: &str) -> Result<String> {
        let Self::Remote { ssh, host } = self else {
            bail!("the lock store is local");
        };
        let (program, before) = ssh.split_first().context("no ssh command")?;
        let mut cmd = process::command(program);
        cmd.args(before)
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "--"])
            .args([host, "sh -s"]);
        let script = format!("{REMOTE_ROOT}{script}\n");
        Ok(process::run(cmd, &script, SSH_TIMEOUT).await?)
    }
}

/// `text` as one word of a shell script.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn parse_snapshot(output: &str) -> Result<Snapshot> {
    let mut snapshot = Snapshot::default();
    let mut now = None;
    for line in output.lines() {
        if let Some(time) = line.strip_prefix("now ") {
            now = time.parse().ok();
        } else if let Some(lock) = line.strip_prefix("lock ") {
            let mut fields = lock.splitn(3, ' ');
            let (Some(mtime), Some(content), Some(worker)) =
                (fields.next(), fields.next(), fields.next())
            else {
                bail!("the lock host answered nonsense");
            };
            let entry = Entry {
                mtime: mtime.parse()?,
                raw: content
                    .strip_prefix(':')
                    .map(|b64| STANDARD.decode(b64))
                    .transpose()?,
            };
            snapshot.locks.insert(worker.to_owned(), entry);
        }
    }
    snapshot.now = now.context("the lock host did not tell its time")?;
    Ok(snapshot)
}
