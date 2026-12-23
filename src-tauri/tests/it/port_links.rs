use crate::support::fake_cli;
use std::path::Path;
use t3bruny_lib::bruny::BrunyCli;
use t3bruny_lib::port_links::{
    PortLinkError, create_port_link, delete_port_link, list_port_links, rename_port_link,
    set_port_link_public,
};

fn log_script(log: &Path, body: &str) -> String {
    format!(
        r#"printf '%s\n' "$*" >> '{log}'
{body}"#,
        log = log.display(),
        body = body
    )
}

fn recorded_calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(ToOwned::to_owned)
        .collect()
}

#[tokio::test]
async fn manages_port_links_via_bruny_host_subcommands() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let script = log_script(
        &log,
        r#"
case "$1 $2" in
  "host list")
    printf '%s' '[{"id":"lnk-1","vm":"calm-otter","port":3000,"url":"https://calm-otter-7k2q.bruny.link?_token=tok_secret_1","public":false,"visits":4}]'
    ;;
  "host public")
    printf '%s' '{"id":"lnk-1","vm":"calm-otter","port":3000,"url":"https://calm-otter-7k2q.bruny.link","public":true,"visits":4}'
    ;;
  "host protect")
    printf '%s' '{"id":"lnk-1","vm":"calm-otter","port":3000,"url":"https://calm-otter-7k2q.bruny.link?_token=tok_secret_1","public":false,"visits":4}'
    ;;
  "host rename")
    printf '%s' '{"id":"lnk-1","vm":"calm-otter","port":3000,"url":"https://my-preview.bruny.link?_token=tok_secret_1","public":false,"subdomain":"my-preview","visits":4}'
    ;;
  "host rm")
    exit 0
    ;;
  "host calm-otter")
    printf '%s' '{"id":"lnk-2","port":8080,"url":"https://calm-otter-8080.bruny.link?_token=tok_new_8080","public":false}'
    ;;
  *)
    echo "unexpected args: $*" >&2
    exit 2
    ;;
esac
"#,
    );
    let cli = BrunyCli::Native(fake_cli(dir.path(), &script));

    // List
    let listed = list_port_links(&cli, "calm-otter").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].port, 3000);
    assert!(!listed[0].public);
    assert_eq!(listed[0].visits, Some(4));
    assert_eq!(listed[0].subdomain.as_deref(), Some("calm-otter-7k2q"));

    // Create (token-protected by default)
    let created = create_port_link(&cli, "calm-otter", 8080).await.unwrap();
    assert_eq!(created.port, 8080);
    assert!(!created.public);
    assert!(created.url.contains("_token=tok_new_8080"));

    // Public toggle MUST fail without confirmed == true and MUST NOT invoke bruny
    let err = set_port_link_public(&cli, "calm-otter", "3000", true, false)
        .await
        .unwrap_err();
    assert!(matches!(err, PortLinkError::ConfirmationRequired));

    // Confirmed public toggle invokes `bruny host public`
    let made_public = set_port_link_public(&cli, "calm-otter", "3000", true, true)
        .await
        .unwrap();
    assert!(made_public.public);

    // Protect works without confirmation
    let protected = set_port_link_public(&cli, "calm-otter", "3000", false, false)
        .await
        .unwrap();
    assert!(!protected.public);

    // Rename by opaque link id resolves port via list
    let renamed = rename_port_link(&cli, "calm-otter", "lnk-1", "my-preview")
        .await
        .unwrap();
    assert_eq!(renamed.subdomain.as_deref(), Some("my-preview"));

    // Delete by port
    delete_port_link(&cli, "calm-otter", "3000").await.unwrap();

    // Verify exact CLI invocations (and zero unconfirmed `host public` calls)
    assert_eq!(
        recorded_calls(&log),
        vec![
            "host list calm-otter --json",
            "host calm-otter 8080 --json",
            "host public calm-otter 3000 --json",
            "host protect calm-otter 3000 --json",
            "host list calm-otter --json",
            "host rename calm-otter 3000 my-preview --json",
            "host rm calm-otter 3000",
        ]
    );
}

#[tokio::test]
async fn redacts_tokens_from_cli_errors_and_debug_output() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
echo 'failed to update https://calm-otter-7k2q.bruny.link?_token=super_secret_99&x=1 (key abx_leak)' >&2
exit 1
"#;
    let cli = BrunyCli::Native(fake_cli(dir.path(), script));

    let err = create_port_link(&cli, "calm-otter", 3000)
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(!msg.contains("super_secret_99"));
    assert!(!msg.contains("abx_leak"));
    assert!(msg.contains("_token=[REDACTED]"));
    assert!(msg.contains("abx_[redacted]"));
}

#[tokio::test]
async fn rejects_invalid_inputs_without_running_cli() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let script = log_script(&log, "exit 99");
    let cli = BrunyCli::Native(fake_cli(dir.path(), &script));

    assert!(list_port_links(&cli, "--evil").await.is_err());
    assert!(create_port_link(&cli, "calm-otter", 0).await.is_err());
    assert!(
        rename_port_link(&cli, "calm-otter", "3000", "Bad_Name")
            .await
            .is_err()
    );
    assert!(
        set_port_link_public(&cli, "calm-otter", "3000", true, false)
            .await
            .is_err()
    );
    assert!(recorded_calls(&log).is_empty());
}
