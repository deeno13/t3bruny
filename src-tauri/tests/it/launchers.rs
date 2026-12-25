use crate::support::{KEY, MockBruny, fake_executable, until, vm};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::app::App;
use t3bruny_lib::bruny::{AuthEnv, BrunyCli};
use t3bruny_lib::clock::Clock;
use t3bruny_lib::contracts::NoPoolLeaseGuard;
use t3bruny_lib::launchers::{
    Ide, LaunchSpec, LauncherCommandError, LauncherError, LauncherProbe, LauncherRunner,
    SystemLauncherRunner, applescript_quote, attach_shell_command, shell_single_quote,
    terminal_launch_spec,
};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::store::PreferredTerminal;

struct SkippingClock;

#[async_trait]
impl Clock for SkippingClock {
    fn now(&self) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH
    }
    async fn sleep(&self, _: Duration) {}
}

struct RecordingRunner {
    bruny: Arc<MockBruny>,
    events: Mutex<Vec<String>>,
    spawns: Mutex<Vec<LaunchSpec>>,
    urls: Mutex<Vec<String>>,
}

impl RecordingRunner {
    fn new(bruny: Arc<MockBruny>) -> Self {
        Self {
            bruny,
            events: Mutex::default(),
            spawns: Mutex::default(),
            urls: Mutex::default(),
        }
    }

    fn note(&self, what: String) {
        let resumed = self.bruny.count("POST /v1/vms/vm-1/actions") > 0;
        self.events
            .lock()
            .unwrap()
            .push(format!("{what} (resumed={resumed})"));
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn spawns(&self) -> Vec<LaunchSpec> {
        self.spawns.lock().unwrap().clone()
    }

    fn urls(&self) -> Vec<String> {
        self.urls.lock().unwrap().clone()
    }
}

#[async_trait]
impl LauncherRunner for RecordingRunner {
    async fn spawn(&self, spec: LaunchSpec) -> Result<(), LauncherError> {
        self.note(format!("spawn:{}", spec.program.display()));
        self.spawns.lock().unwrap().push(spec);
        Ok(())
    }

    async fn open_url(&self, url: &str) -> Result<(), LauncherError> {
        self.note(format!("url:{url}"));
        self.urls.lock().unwrap().push(url.to_owned());
        Ok(())
    }
}

struct Harness {
    _root: tempfile::TempDir,
    bruny: Arc<MockBruny>,
    app: Arc<App>,
    runner: Arc<RecordingRunner>,
    ssh_config_log: PathBuf,
    bin_dir: PathBuf,
    apps_dir: PathBuf,
}

impl Harness {
    async fn new(with_terminals: &[&str], with_ides: &[&str]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let bruny = Arc::new(MockBruny::start().await);
        let bin_dir = root.path().join("my bin");
        let apps_dir = root.path().join("My Apps");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&apps_dir).unwrap();

        let ssh_config_log = root.path().join("ssh-config.log");
        fake_executable(
            &bin_dir.join("bruny"),
            &format!(
                r#"if [ "$1" = "ssh-config" ]; then
  printf '%s\n' "$*" >> '{}'
  exit 0
fi
echo "unexpected: $*" >&2
exit 2"#,
                ssh_config_log.display()
            ),
        );

        for app in with_terminals {
            std::fs::create_dir_all(apps_dir.join(app)).unwrap();
        }
        for ide in with_ides {
            fake_executable(&bin_dir.join(ide), "exit 0");
        }

        let env = AuthEnv {
            api_key: Some(KEY.into()),
            url: Some(bruny.url.clone()),
            path: Some(bin_dir.as_os_str().to_owned()),
        };
        let app = App::new(
            AppPaths::under(root.path()),
            env,
            Arc::new(SkippingClock),
            Arc::new(NoPoolLeaseGuard),
            Box::new(|_, _| {}),
        )
        .unwrap();
        let probe = LauncherProbe {
            path_dirs: vec![bin_dir.clone()],
            app_dirs: vec![apps_dir.clone()],
            is_macos: true,
        };
        let runner = Arc::new(RecordingRunner::new(bruny.clone()));
        app.launchers.set_probe(probe);
        app.launchers.set_runner(runner.clone());

        Self {
            _root: root,
            bruny,
            app,
            runner,
            ssh_config_log,
            bin_dir,
            apps_dir,
        }
    }

    fn set_paused_resume_sequence(&self, id: &str, name: &str) {
        self.bruny
            .then(&format!("/v1/vms/{id}"), 200, vm(id, name, "stopped"));
        self.bruny.on(
            &format!("/v1/vms/{id}/actions"),
            200,
            json!({ "id": "op-1", "kind": "resume", "status": "succeeded" }),
        );
        self.bruny
            .on(&format!("/v1/vms/{id}"), 200, vm(id, name, "running"));
    }

    fn set_running(&self, id: &str, name: &str) {
        self.bruny
            .on(&format!("/v1/vms/{id}"), 200, vm(id, name, "running"));
    }

    fn ssh_config_calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.ssh_config_log)
            .unwrap_or_default()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }
}

#[test]
fn escapes_paths_with_spaces_and_quotes_for_shells_and_applescript() {
    assert_eq!(
        shell_single_quote("/Users/Jane O'Brien/bin/bruny"),
        "'/Users/Jane O'\\''Brien/bin/bruny'"
    );
    assert_eq!(
        applescript_quote(r#"echo "hi" \ there"#),
        r#""echo \"hi\" \\ there""#
    );

    let cli = BrunyCli::Native(PathBuf::from("/Applications/My Tools/bruny"));
    let cmd = attach_shell_command(&cli, "calm-otter").unwrap();
    assert_eq!(cmd, "'/Applications/My Tools/bruny' 'attach' 'calm-otter'");

    assert!(attach_shell_command(&cli, "--evil").is_err());
    assert!(attach_shell_command(&cli, "bad name; rm -rf /").is_err());
}

#[test]
fn builds_terminal_launch_specs_for_ghostty_iterm2_and_terminal_app() {
    let attach = "'/Users/Jane Doe/bin/bruny' 'attach' 'calm-otter'";

    // Ghostty macOS app bundle
    let ghostty_app = terminal_launch_spec(
        PreferredTerminal::Ghostty,
        Path::new("/Applications/Ghostty.app"),
        attach,
    )
    .unwrap();
    assert_eq!(ghostty_app.program, PathBuf::from("open"));
    assert_eq!(
        ghostty_app.args,
        vec![
            "-na",
            "/Applications/Ghostty.app",
            "--args",
            "-e",
            "sh",
            "-lc",
            attach,
        ]
    );

    // Ghostty standalone binary
    let ghostty_bin = terminal_launch_spec(
        PreferredTerminal::Ghostty,
        Path::new("/opt/homebrew/bin/ghostty"),
        attach,
    )
    .unwrap();
    assert_eq!(
        ghostty_bin.program,
        PathBuf::from("/opt/homebrew/bin/ghostty")
    );
    assert_eq!(ghostty_bin.args, vec!["-e", "sh", "-lc", attach]);

    // iTerm2 AppleScript
    let iterm = terminal_launch_spec(
        PreferredTerminal::ITerm2,
        Path::new("/Applications/iTerm.app"),
        attach,
    )
    .unwrap();
    assert_eq!(iterm.program, PathBuf::from("osascript"));
    let iterm_script = iterm.args[1].to_string_lossy();
    assert!(iterm_script.contains("com.googlecode.iterm2"));
    assert!(iterm_script.contains(attach));

    // Terminal.app AppleScript
    let term = terminal_launch_spec(
        PreferredTerminal::TerminalApp,
        Path::new("/System/Applications/Utilities/Terminal.app"),
        attach,
    )
    .unwrap();
    assert_eq!(term.program, PathBuf::from("osascript"));
    let term_script = term.args[1].to_string_lossy();
    assert!(term_script.contains("tell application \"Terminal\""));
    assert!(term_script.contains(&format!("do script \"{attach}\"")));
}

#[test]
fn terminal_auto_detection_follows_ghostty_iterm2_terminal_order() {
    let dir = tempfile::tempdir().unwrap();
    let apps = dir.path().join("Applications");
    let make = |bundles: &[&str]| {
        let _ = std::fs::remove_dir_all(&apps);
        std::fs::create_dir_all(&apps).unwrap();
        for b in bundles {
            std::fs::create_dir_all(apps.join(b)).unwrap();
        }
        LauncherProbe {
            path_dirs: vec![],
            app_dirs: vec![apps.clone()],
            is_macos: true,
        }
    };

    assert_eq!(
        make(&["Terminal.app", "iTerm.app", "Ghostty.app"])
            .resolve_terminal(PreferredTerminal::Auto)
            .map(|(t, _)| t),
        Some(PreferredTerminal::Ghostty)
    );
    assert_eq!(
        make(&["Terminal.app", "iTerm.app"])
            .resolve_terminal(PreferredTerminal::Auto)
            .map(|(t, _)| t),
        Some(PreferredTerminal::ITerm2)
    );
    assert_eq!(
        make(&["Terminal.app"])
            .resolve_terminal(PreferredTerminal::Auto)
            .map(|(t, _)| t),
        Some(PreferredTerminal::TerminalApp)
    );
}

#[tokio::test]
async fn bruny_desktop_resumes_paused_vm_first_and_skips_resume_when_running() {
    let h = Harness::new(&["Terminal.app"], &[]).await;
    h.set_paused_resume_sequence("vm-1", "calm-otter");

    let url = h.app.launch_bruny_desktop("vm-1").await.unwrap();
    assert_eq!(url, format!("{}/machines/vm-1/workspace", h.bruny.url));
    assert_eq!(h.bruny.count("POST /v1/vms/vm-1/actions"), 1);
    assert_eq!(
        h.bruny.bodies("POST /v1/vms/vm-1/actions"),
        vec![r#"{"action":"resume"}"#]
    );
    assert_eq!(h.runner.events(), vec![format!("url:{url} (resumed=true)")]);

    // Running VM skips resume completely.
    let h2 = Harness::new(&["Terminal.app"], &[]).await;
    h2.set_running("vm-1", "calm-otter");
    h2.app.launch_bruny_desktop("vm-1").await.unwrap();
    assert_eq!(h2.bruny.count("POST /v1/vms/vm-1/actions"), 0);
    assert_eq!(h2.runner.urls().len(), 1);
}

#[test]
fn preferred_terminal_serializes_with_expected_camel_case_names() {
    assert_eq!(
        serde_json::to_string(&PreferredTerminal::Auto).unwrap(),
        r#""auto""#
    );
    assert_eq!(
        serde_json::to_string(&PreferredTerminal::Ghostty).unwrap(),
        r#""ghostty""#
    );
    assert_eq!(
        serde_json::to_string(&PreferredTerminal::ITerm2).unwrap(),
        r#""iTerm2""#
    );
    assert_eq!(
        serde_json::to_string(&PreferredTerminal::TerminalApp).unwrap(),
        r#""terminalApp""#
    );
}

#[tokio::test]
async fn terminal_launcher_resumes_first_and_quotes_bruny_path_with_spaces() {
    let h = Harness::new(&["Ghostty.app", "Terminal.app"], &[]).await;
    h.set_paused_resume_sequence("vm-1", "worker-01");

    let detected = h.app.detect_launchers();
    assert_eq!(
        detected.terminals,
        vec![PreferredTerminal::Ghostty, PreferredTerminal::TerminalApp]
    );
    assert_eq!(detected.resolved_terminal, Some(PreferredTerminal::Ghostty));

    h.app.launch_terminal("vm-1").await.unwrap();

    assert_eq!(h.bruny.count("POST /v1/vms/vm-1/actions"), 1);
    let spawns = h.runner.spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].program, PathBuf::from("open"));
    let expected_attach = format!(
        "'{}' 'attach' 'worker-01'",
        h.bin_dir.join("bruny").display()
    );
    assert_eq!(spawns[0].args.last().unwrap(), expected_attach.as_str());
    assert!(h.runner.events()[0].contains("(resumed=true)"));
    assert_eq!(
        spawns[0].args[1],
        h.apps_dir.join("Ghostty.app").as_os_str()
    );
}

#[tokio::test]
async fn ide_launch_gates_ssh_config_behind_persisted_consent_and_resumes_first() {
    let h = Harness::new(&["Terminal.app"], &["cursor", "code"]).await;
    h.set_paused_resume_sequence("vm-1", "calm-otter");

    // 1. Without consent: returns structured error, never resumes, never runs ssh-config, never spawns IDE.
    let err = h
        .app
        .launch_ide("vm-1", Ide::Cursor, false)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LauncherError::SshConfigConsentRequired {
            ide: Ide::Cursor,
            ..
        }
    ));
    let wire: LauncherCommandError = err.into();
    assert!(matches!(
        wire,
        LauncherCommandError::SshConfigConsentRequired {
            ide: Ide::Cursor,
            ..
        }
    ));
    assert!(!h.app.settings().launchers.ssh_config_consent_granted);
    assert_eq!(h.bruny.count("POST /v1/vms/vm-1/actions"), 0);
    assert!(h.ssh_config_calls().is_empty());
    assert!(h.runner.spawns().is_empty());

    // 2. Granting consent persists it, resumes VM, runs `bruny ssh-config <vm>`, then launches Cursor.
    h.app.launch_ide("vm-1", Ide::Cursor, true).await.unwrap();
    assert!(h.app.settings().launchers.ssh_config_consent_granted);
    assert_eq!(h.bruny.count("POST /v1/vms/vm-1/actions"), 1);
    assert_eq!(h.ssh_config_calls(), vec!["ssh-config calm-otter"]);
    assert_eq!(h.runner.spawns().len(), 1);
    assert_eq!(h.runner.spawns()[0].program, h.bin_dir.join("cursor"));
    assert_eq!(
        h.runner.spawns()[0].args,
        vec!["--new-window", "--remote", "ssh-remote+calm-otter"]
    );
    assert!(h.runner.events()[0].contains("(resumed=true)"));

    // 3. Subsequent VS Code launch works without re-prompting, and skips resume when already Running.
    h.app.launch_ide("vm-1", Ide::Vscode, false).await.unwrap();
    assert_eq!(h.bruny.count("POST /v1/vms/vm-1/actions"), 1);
    assert_eq!(
        h.ssh_config_calls(),
        vec!["ssh-config calm-otter", "ssh-config calm-otter"]
    );
    assert_eq!(h.runner.spawns()[1].program, h.bin_dir.join("code"));
    assert_eq!(
        h.runner.spawns()[1].args,
        vec!["--new-window", "--remote", "ssh-remote+calm-otter"]
    );
}

/// Real `open` and `osascript`, asked for things that show nothing on screen.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_failed_open_or_osascript_is_reported() {
    let url = "t3bruny-unclaimed-scheme://pair?token=secret-1";
    let error = SystemLauncherRunner.open_url(url).await.unwrap_err();
    let error = error.to_string();
    assert!(error.contains("kLSApplicationNotFoundErr"), "{error}");
    assert!(!error.contains("secret-1"), "{error}");

    let script = |script: &str| LaunchSpec {
        program: "osascript".into(),
        args: vec!["-e".into(), script.into()],
    };
    let refused = script("error \"Not authorized to send Apple events\" number -1743");
    let error = SystemLauncherRunner.spawn(refused).await.unwrap_err();
    assert!(error.to_string().contains("Not authorized"), "{error}");
    SystemLauncherRunner.spawn(script("return")).await.unwrap();
}

#[tokio::test]
async fn a_terminal_that_stays_open_is_not_waited_for_and_leaves_no_zombie() {
    let dir = tempfile::tempdir().unwrap();
    let (pid_file, quit) = (dir.path().join("pid"), dir.path().join("quit"));
    let script = format!(
        "echo $$ > '{}'; while [ ! -e '{}' ]; do sleep 0.05; done",
        pid_file.display(),
        quit.display()
    );
    let terminal = LaunchSpec {
        program: fake_executable(&dir.path().join("ghostty"), &script),
        args: vec![],
    };
    SystemLauncherRunner.spawn(terminal).await.unwrap();
    let pid = || std::fs::read_to_string(&pid_file).ok()?.trim().parse().ok();
    until("the terminal to start", || pid().is_some()).await;
    let pid: i32 = pid().unwrap();
    // SAFETY: signal 0 only checks that the process is there, which a zombie still is.
    let is_there = || unsafe { libc::kill(pid, 0) == 0 };
    assert!(is_there());
    std::fs::write(&quit, "").unwrap();
    until("the terminal to be reaped", || !is_there()).await;
}
