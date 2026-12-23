//! Chat images kept on this computer, so they show without the machine. T3 Code asks the server for
//! a signed URL per image (`assets.createUrl`) and loads that URL over HTTP. The answer is recorded
//! like any other; the bytes are kept as they pass through the proxy, one file per URL: the headers
//! that describe the body on the first line, then the body. A file stays for as long as the
//! recorded answer that points to it. Adapted from t3boat (see NOTICE).

use super::cache::Cache;
use axum::body::Body;
use axum::http::HeaderMap;
use axum::response::Response;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

/// T3's asset route: `/api/assets/<signed token>/<name>`.
pub const ROUTE: &str = "/api/assets/";

/// T3 Code takes images up to 10 MB. What is larger is a video, and stays with the machine.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// What says how to read the body, and what keeps a stored page or SVG as confined as the machine
/// served it.
const KEPT_HEADERS: [&str; 5] = [
    "content-type",
    "content-encoding",
    "content-disposition",
    "content-security-policy",
    "x-content-type-options",
];

fn dir(recordings: &Path) -> PathBuf {
    recordings.join("assets")
}

/// The file of the asset at `url_path`, named by the path's hash: the signed token in it is longer
/// than a file name may be.
pub fn path(recordings: &Path, url_path: &str) -> PathBuf {
    dir(recordings).join(format!("{:x}", Sha256::digest(url_path)))
}

/// The file of the asset an `assets.createUrl` answer points to: its `relativeUrl` is the path T3
/// Code loads.
pub fn answer_path(recordings: &Path, answer: &Value) -> Option<PathBuf> {
    Some(path(recordings, answer["relativeUrl"].as_str()?))
}

/// Whether a recorded answer points to the file. What else a page loads under its token is not
/// kept: nothing bounds how many paths one token answers.
pub fn is_recorded(recordings: &Path, cache: &Cache, file: &Path) -> bool {
    cache
        .answers("assets.createUrl")
        .any(|answer| answer_path(recordings, answer).is_some_and(|path| path == file))
}

/// Removes every asset no recorded answer points to any more.
pub fn sweep(recordings: &Path, cache: &Cache) {
    super::cache::sweep(&dir(recordings), |file| {
        is_recorded(recordings, cache, file)
    });
}

/// A new answer for an image T3 Code already shows. It keeps loading the earlier URL while the file
/// is unchanged, so the new URL gets the earlier file too; a changed file is loaded from the new
/// URL and replaces it.
pub fn carry(recordings: &Path, earlier: &Value, answer: &Value) {
    if let (Some(from), Some(to)) = (
        answer_path(recordings, earlier),
        answer_path(recordings, answer),
    ) {
        let _ = std::fs::hard_link(from, to);
    }
}

fn head(headers: &HeaderMap) -> Vec<u8> {
    let kept = KEPT_HEADERS
        .iter()
        .filter_map(|&name| Some((name, headers.get(name)?.to_str().ok()?)));
    let mut head = json!(kept.collect::<Vec<_>>()).to_string().into_bytes();
    head.push(b'\n');
    head
}

/// Passes the machine's answer on as it arrives and gives it to `store` once it arrived whole,
/// unless it is larger than `MAX_BYTES`. A task of its own reads it: the HTTP server drops a body
/// as soon as its `content-length` is met, before the body is seen to end.
pub fn keep(answer: Response, store: impl FnOnce(&[u8]) + Send + 'static) -> Response {
    let (parts, body) = answer.into_parts();
    let mut kept = Some(head(&parts.headers));
    let (tx, mut rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut body = body.into_data_stream();
        while let Some(chunk) = body.next().await {
            kept = kept.and_then(|mut kept| {
                let bytes = chunk.as_ref().ok()?;
                (kept.len() + bytes.len() <= MAX_BYTES).then(|| {
                    kept.extend_from_slice(bytes);
                    kept
                })
            });
            if tx.send(chunk).await.is_err() {
                // T3 Code stopped loading it.
                return;
            }
        }
        if let Some(kept) = kept {
            store(&kept);
        }
    });
    let body = stream::poll_fn(move |cx| rx.poll_recv(cx));
    Response::from_parts(parts, Body::from_stream(body))
}

/// The stored asset, as the machine answered it.
pub fn read(file: &Path) -> Option<Response> {
    let stored = Bytes::from(std::fs::read(file).ok()?);
    let head = stored.iter().position(|&b| b == b'\n')?;
    let headers: Vec<(String, String)> = serde_json::from_slice(&stored[..head]).ok()?;
    let mut answer = Response::builder();
    for (name, value) in headers {
        answer = answer.header(name, value);
    }
    answer.body(Body::from(stored.slice(head + 1..))).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use std::sync::{Arc, Mutex};

    async fn stored(chunks: Vec<std::io::Result<Bytes>>) -> Option<Vec<u8>> {
        let answer = Response::builder()
            .header("content-type", "image/svg+xml")
            .header("content-security-policy", "sandbox")
            .header("etag", "\"1\"")
            .body(Body::from_stream(stream::iter(chunks)))
            .unwrap();
        let stored = Arc::new(Mutex::new(None));
        let store = {
            let stored = stored.clone();
            move |bytes: &[u8]| *stored.lock().unwrap() = Some(bytes.to_vec())
        };
        let passed = keep(answer, store);
        assert_eq!(passed.headers()["etag"], "\"1\"");
        let _ = to_bytes(passed.into_body(), usize::MAX).await;
        tokio::task::yield_now().await;
        stored.lock().unwrap().take()
    }

    #[tokio::test]
    async fn a_whole_answer_reads_back_with_the_headers_that_describe_it() {
        let kept = stored(vec![Ok("ab".into()), Ok("cd".into())]).await;
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("asset");
        std::fs::write(&file, kept.unwrap()).unwrap();
        let answer = read(&file).unwrap();
        assert_eq!(answer.headers()["content-type"], "image/svg+xml");
        assert_eq!(answer.headers()["content-security-policy"], "sandbox");
        assert!(!answer.headers().contains_key("etag"));
        let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body, "abcd");
    }

    #[tokio::test]
    async fn a_cut_or_large_answer_is_not_kept() {
        let cut = vec![Ok("ab".into()), Err(std::io::Error::other("cut"))];
        assert!(stored(cut).await.is_none());
        let large = vec![Ok(vec![0; MAX_BYTES].into()), Ok("a".into())];
        assert!(stored(large).await.is_none());
    }
}
