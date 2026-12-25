//! t3bruny's own SSH key and `known_hosts`. The user's `~/.ssh` on this computer is never touched.

use crate::bruny::{BrunyCli, Vm};
use crate::paths::AppPaths;
use crate::process;
use crate::store::write_private;
use anyhow::{Context, Result, ensure};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::Mutex;

const KEYGEN_TIMEOUT: Duration = Duration::from_secs(10);
const EXEC_TIMEOUT: Duration = Duration::from_secs(60);

/// Adds the key on standard input to `authorized_keys`, unless it is there.
const INSTALL_KEY: &str = r#"set -e
umask 077
read -r key
file=~/.ssh/authorized_keys
mkdir -p ~/.ssh
touch "$file"
if ! grep -qxF "$key" "$file"; then
  if [ -n "$(tail -c1 "$file")" ]; then echo >> "$file"; fi
  printf '%s\n' "$key" >> "$file"
fi"#;
const PRINT_HOST_KEYS: &str = "cat /etc/ssh/ssh_host_*_key.pub";

pub struct SshIdentity {
    dir: PathBuf,
    /// Held while the key or `known_hosts` is written.
    writing: Mutex<()>,
}

impl SshIdentity {
    pub fn new(paths: &AppPaths) -> Self {
        Self {
            dir: paths.ssh_dir(),
            writing: Mutex::default(),
        }
    }

    pub fn key_file(&self) -> PathBuf {
        self.dir.join("id_ed25519")
    }

    pub fn known_hosts_file(&self) -> PathBuf {
        self.dir.join("known_hosts")
    }

    /// The public half of the key, which is made on first use.
    pub async fn public_key(&self) -> Result<String> {
        let _writing = self.writing.lock().await;
        let key = self.key_file();
        if !key.exists() {
            std::fs::create_dir_all(&self.dir)?;
            let mut keygen = process::command("ssh-keygen");
            keygen.args(["-q", "-t", "ed25519", "-N", "", "-C", "t3bruny", "-f"]);
            keygen.arg(&key);
            process::run(keygen, "", KEYGEN_TIMEOUT)
                .await
                .context("could not create t3bruny's SSH key")?;
        }
        // OpenSSH ignores a key others can read.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
        }
        let mut keygen = process::command("ssh-keygen");
        keygen.arg("-y").arg("-f").arg(&key);
        let public = process::run(keygen, "", KEYGEN_TIMEOUT)
            .await
            .context("could not read t3bruny's SSH key")?;
        Ok(public.trim().to_owned())
    }

    /// Lets the key into a running machine. Does nothing if it already is.
    pub async fn install_key(&self, cli: &BrunyCli, vm: &Vm) -> Result<()> {
        let key = self.public_key().await? + "\n";
        exec(cli, vm, INSTALL_KEY, &key)
            .await
            .context("could not install t3bruny's SSH key in the machine")?;
        Ok(())
    }

    /// Trusts the host keys a running machine has now, instead of any pinned for it before. They
    /// come over Bruny's authenticated connection, not from the SSH server being verified.
    pub async fn pin_host_keys(&self, cli: &BrunyCli, vm: &Vm) -> Result<()> {
        // A space, comma or `*` in `known_hosts` would pin the keys for other machines too.
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        ensure!(
            !vm.id.is_empty() && vm.id.chars().all(plain),
            "Bruny gave the machine an id that can't be used for SSH: {:?}",
            vm.id
        );
        let printed = exec(cli, vm, PRINT_HOST_KEYS, "")
            .await
            .context("could not read the machine's SSH host keys")?;
        let alias = host_key_alias(&vm.id);
        let pins: Vec<_> = printed
            .lines()
            .filter_map(host_key)
            .map(|key| format!("{alias} {key}"))
            .collect();
        ensure!(!pins.is_empty(), "the machine has no SSH host keys");

        let _writing = self.writing.lock().await;
        let file = self.known_hosts_file();
        let known = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            known => known.with_context(|| format!("could not read {}", file.display()))?,
        };
        let others = known
            .lines()
            .filter(|line| line.split(' ').next() != Some(&alias));
        let known: String = others
            .chain(pins.iter().map(String::as_str))
            .flat_map(|line| [line, "\n"])
            .collect();
        write_private(&file, known.as_bytes())
    }
}

/// The name a machine's host keys are pinned under: unlike its own name, it is never reused.
pub fn host_key_alias(vm_id: &str) -> String {
    format!("t3bruny-{vm_id}")
}

/// `<type> <key>` of a public key file's line; `None` for anything else a login shell prints.
fn host_key(line: &str) -> Option<String> {
    let mut words = line.split_whitespace();
    let (kind, key) = (words.next()?, words.next()?);
    let known = kind.starts_with("ssh-") || kind.starts_with("ecdsa-sha2-");
    // Every key starts with the length of its type: three zero bytes.
    (known && key.starts_with("AAAA")).then(|| format!("{kind} {key}"))
}

async fn exec(cli: &BrunyCli, vm: &Vm, script: &str, input: &str) -> Result<String> {
    let cmd = cli.background_command("exec", [&vm.name, "--", script]);
    Ok(process::run(cmd, input, EXEC_TIMEOUT).await?)
}
