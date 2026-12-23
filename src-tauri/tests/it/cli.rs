use crate::support::{fake_cli, fake_executable};
use std::path::Path;
use std::time::Duration;
use t3bruny_lib::bruny::{AuthEnv, AuthSource, BrunyCli, auth};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::process;

/// Prints each argument on a line of its own.
const ECHO: &str = r#"printf '%s\n' "$@""#;

async fn run(cli: &BrunyCli, subcommand: &str, args: &[&str]) -> Vec<String> {
    let cmd = cli.background_command(subcommand, args);
    let out = process::run(cmd, "", Duration::from_secs(10))
        .await
        .unwrap();
    out.lines().map(str::to_owned).collect()
}

fn save_config(paths: &AppPaths, json: &str) {
    let file = paths.bruny_cli_config();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, json).unwrap();
}

#[tokio::test]
async fn background_commands_never_wake_a_paused_machine() {
    let root = tempfile::tempdir().unwrap();
    // A path with a space, as in `Application Support`.
    let cli = BrunyCli::Native(fake_cli(&root.path().join("Application Support"), ECHO));
    for subcommand in ["ssh", "exec", "push", "pull"] {
        let args = run(
            &cli,
            subcommand,
            &["calm-otter", "--", "echo", "two words", "$HOME"],
        )
        .await;
        assert_eq!(
            args,
            [
                subcommand,
                "--no-wake",
                "calm-otter",
                "--",
                "echo",
                "two words",
                "$HOME"
            ]
        );
    }
    // The rest neither wake a machine nor know the flag.
    assert_eq!(run(&cli, "list", &["--json"]).await, ["list", "--json"]);
}

#[tokio::test]
async fn wsl_commands_go_through_the_same_policy() {
    let root = tempfile::tempdir().unwrap();
    let wsl = fake_executable(&root.path().join("wsl.exe"), ECHO);
    let cli = BrunyCli::Wsl {
        wsl,
        distro: "Debian".into(),
        program: "/home/me/.local/bin/bruny".into(),
    };
    assert_eq!(
        run(&cli, "ssh", &["calm-otter", "--stdio"]).await,
        [
            "-d",
            "Debian",
            "--exec",
            "/home/me/.local/bin/bruny",
            "ssh",
            "--no-wake",
            "calm-otter",
            "--stdio"
        ]
    );
}

#[tokio::test]
async fn finds_the_cli_and_its_login_inside_wsl() {
    let root = tempfile::tempdir().unwrap();
    // Runs what follows `--exec`, as wsl.exe does, in a distribution with its own home.
    let home = root.path().join("home");
    let script = format!(
        r#"export HOME='{}' WSL_DISTRO_NAME=Debian PATH=/usr/bin:/bin; unset XDG_CONFIG_HOME
        while [ "$1" != --exec ]; do shift; done; shift; exec "$@""#,
        home.display()
    );
    let wsl = fake_executable(&root.path().join("wsl.exe"), &script);
    assert_eq!(auth::locate_in_wsl(&wsl).await, None);

    let program = fake_cli(&home.join(".local/bin"), ECHO)
        .display()
        .to_string();
    fake_config(&home.join(".config/bruny/config.json"));
    let cli = auth::locate_in_wsl(&wsl).await.unwrap();
    assert_eq!(
        cli,
        BrunyCli::Wsl {
            wsl,
            distro: "Debian".into(),
            program
        }
    );
    let found = auth::discover(
        &AuthEnv::default(),
        &AppPaths::under(root.path()),
        Some(&cli),
    )
    .await;
    assert_eq!(found.unwrap().api_key, "abx_in_wsl");
}

fn fake_config(file: &Path) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, r#"{ "api_key": "abx_in_wsl" }"#).unwrap();
}

#[tokio::test]
async fn finds_the_cli_on_path_or_where_its_installer_puts_it() {
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(root.path());
    let mut env = AuthEnv::default();
    assert_eq!(auth::locate_cli(&env, &paths).await, None);

    let installed = fake_cli(&root.path().join("bin"), ECHO);
    assert_eq!(
        auth::locate_cli(&env, &paths).await,
        Some(BrunyCli::Native(installed))
    );

    let on_path = fake_cli(&root.path().join("on path"), ECHO);
    env.path = Some(on_path.parent().unwrap().into());
    assert_eq!(
        auth::locate_cli(&env, &paths).await,
        Some(BrunyCli::Native(on_path))
    );
}

#[tokio::test]
async fn credentials_come_from_the_environment_then_the_cli() {
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(root.path());
    let none = AuthEnv::default();
    assert_eq!(auth::discover(&none, &paths, None).await, None);
    save_config(&paths, "{ not json");
    assert_eq!(auth::discover(&none, &paths, None).await, None);
    save_config(&paths, r#"{ "url": "https://app.bruny.dev" }"#);
    assert_eq!(
        auth::discover(&none, &paths, None).await,
        None,
        "logged out"
    );

    save_config(
        &paths,
        r#"{ "url": "https://bruny.example", "api_key": "abx_saved" }"#,
    );
    let saved = auth::discover(&none, &paths, None).await.unwrap();
    assert_eq!(
        (saved.api_key.as_str(), saved.base_url.as_str()),
        ("abx_saved", "https://bruny.example")
    );
    assert_eq!(saved.source, AuthSource::CliConfig);

    let env = AuthEnv {
        api_key: Some("abx_env".into()),
        ..AuthEnv::default()
    };
    let from_env = auth::discover(&env, &paths, None).await.unwrap();
    assert_eq!(
        (from_env.api_key.as_str(), from_env.source),
        ("abx_env", AuthSource::Environment)
    );
}
