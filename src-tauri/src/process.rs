//! Child processes: started without a console window on Windows, bounded in time, and with
//! Bruny API keys kept out of whatever they print.

use std::ffi::OsStr;
use std::process::Stdio;
use std::time::Duration;
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Debug, Error)]
pub enum ProcessError {
    #[error("could not start: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Failed(String),
    #[error("did not finish within {}s", .0.as_secs())]
    TimedOut(Duration),
}

pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    cmd
}

/// Runs `cmd` with `input` on its standard input and returns its standard output.
pub async fn run(mut cmd: Command, input: &str, timeout: Duration) -> Result<String, ProcessError> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let finish = async {
        let mut child = cmd.spawn()?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let write = async move {
            // A child may exit without reading its input; its status says how that went.
            let _ = stdin.write_all(input.as_bytes()).await;
        };
        let (_, output) = tokio::join!(write, child.wait_with_output());
        output
    };
    let output = tokio::time::timeout(timeout, finish)
        .await
        .map_err(|_| ProcessError::TimedOut(timeout))??;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = redact(String::from_utf8_lossy(&output.stderr).trim());
    Err(ProcessError::Failed(if stderr.is_empty() {
        output.status.to_string()
    } else {
        stderr
    }))
}

/// Replaces every Bruny API key and Port Link `_token=` value in `text`.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("abx_") {
        out.push_str(&rest[..idx]);
        out.push_str("abx_[redacted]");
        rest = rest[idx + 4..]
            .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    }
    out.push_str(rest);
    redact_query_token(&out)
}

fn redact_query_token(text: &str) -> String {
    let needle = "_token=";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find(needle) {
        let prev = rest[..idx].chars().next_back();
        let at_boundary = !matches!(prev, Some(c) if c.is_ascii_alphanumeric() || c == '_');
        if !at_boundary {
            out.push_str(&rest[..idx + needle.len()]);
            rest = &rest[idx + needle.len()..];
            continue;
        }
        out.push_str(&rest[..idx + needle.len()]);
        out.push_str("[REDACTED]");
        let after = &rest[idx + needle.len()..];
        let end = after
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '&' | '#' | '"' | '\'' | ')' | '>' | ']' | ',' | ';')
            })
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_every_api_key() {
        assert_eq!(
            redact("key abx_Ab9-_z, then \"abx_2\" and abx_"),
            "key abx_[redacted], then \"abx_[redacted]\" and abx_[redacted]"
        );
        assert_eq!(redact("no key"), "no key");
    }

    #[test]
    fn redacts_every_query_token() {
        assert_eq!(
            redact("https://calm-otter-7k2q.bruny.link?_token=secret_123-abc"),
            "https://calm-otter-7k2q.bruny.link?_token=[REDACTED]"
        );
        assert_eq!(
            redact("https://a.bruny.link?foo=1&_token=s1&bar=2#frag"),
            "https://a.bruny.link?foo=1&_token=[REDACTED]&bar=2#frag"
        );
        assert_eq!(
            redact(r#"{"url":"https://a.bruny.link?_token=tok%3D99"}"#),
            r#"{"url":"https://a.bruny.link?_token=[REDACTED]"}"#
        );
        assert_eq!(
            redact("two ?_token=one and ?_token=two."),
            "two ?_token=[REDACTED] and ?_token=[REDACTED]"
        );
        assert_eq!(redact("?_token="), "?_token=[REDACTED]");
        assert_eq!(redact("custom_token=keep"), "custom_token=keep");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn passes_input_and_hides_keys_in_errors() {
        let sh = |script: &str| {
            let mut cmd = command("sh");
            cmd.args(["-c", script]);
            cmd
        };
        let limit = Duration::from_secs(10);
        assert_eq!(run(sh("cat"), "hello", limit).await.unwrap(), "hello");
        let failed = run(sh("echo bad key abx_secret >&2; exit 3"), "", limit)
            .await
            .unwrap_err();
        assert_eq!(failed.to_string(), "bad key abx_[redacted]");
        let token_failed = run(
            sh("echo failed https://a.bruny.link?_token=topsecret >&2; exit 4"),
            "",
            limit,
        )
        .await
        .unwrap_err();
        assert_eq!(
            token_failed.to_string(),
            "failed https://a.bruny.link?_token=[REDACTED]"
        );
        let slow = run(sh("sleep 10"), "", Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(slow, ProcessError::TimedOut(_)));
    }
}
