//! Captures of a machine's T3 state, taken over its open tunnel (ADR-0006): again and again while
//! it is live, then right before Idle Tunnel Teardown and before a pause. And that teardown: after
//! a while without use, the tunnel closes so that it cannot hold off Native Idle Pause.

use super::cache::{Capture, CaptureManifest, request_key};
use super::machine::ProxyMachine;
use super::threads;
use super::turns;
use super::upstream::Server;
use crate::store::write_private;
use anyhow::{Context, Result, ensure};
use axum::http::header;
use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::StreamExt;
use futures_util::stream;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Grace before Idle Tunnel Teardown, unless the settings have another.
pub const DEFAULT_IDLE_TEARDOWN_MINUTES: u32 = 3;
/// How often the live machine is captured.
const PASSIVE_CAPTURE: TimeDelta = TimeDelta::seconds(60);
/// How often the supervisor looks at the machine, which asks nothing of Bruny.
const LOOK: Duration = Duration::from_secs(1);
/// How often messages that wait for the machine are tried again.
const RETRY_QUEUE: TimeDelta = TimeDelta::seconds(30);
/// For how long a message sent while Bruny could not be reached may still wake the machine.
const RETRY_WAKE: TimeDelta = TimeDelta::minutes(10);
/// What a Capture may take. The pause pipeline waits 12s for one: what is there by then is saved.
const BUDGET: Duration = Duration::from_secs(11);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How many chats are fetched at a time.
const FETCHES: usize = 4;

/// Watches over the machine for as long as its proxy runs.
pub(super) async fn supervise(m: Arc<ProxyMachine>) {
    let mut look = tokio::time::interval(LOOK);
    let mut captured_at = None;
    let mut retried_at = None;
    let mut was_live = false;
    let is_due = |last: Option<DateTime<Utc>>, every: TimeDelta| {
        last.is_none_or(|last| m.clock().now() - last >= every)
    };
    loop {
        look.tick().await;
        m.observe_power().await;
        if !m.gate.is_live() {
            // Rests after a pause by this app and Idle Tunnel Teardown, which capture it first.
            if std::mem::take(&mut was_live) && !m.gate.is_resting() {
                // Its last Capture was not made to be the last.
                m.set_stale(true);
            }
            captured_at = None;
            m.note_pause();
            let wake_asked_at = m.wake_asked_at();
            if !m.queue.has_message() || m.is_known_asleep() && wake_asked_at.is_none() {
                retried_at = None;
            } else if is_due(retried_at.max(wake_asked_at), RETRY_QUEUE) {
                retried_at = Some(m.clock().now());
                if let Err(e) = m.retry_queue().await {
                    tracing::info!("messages for {} still wait: {e}", m.vm_id);
                }
            }
            continue;
        }
        was_live = true;
        let transport = &m.context.transport;
        if transport.tunnel_endpoint(&m.vm_id).is_some() && is_due(captured_at, PASSIVE_CAPTURE) {
            captured_at = Some(m.clock().now());
            if let Err(e) = m.capture().await {
                tracing::warn!("could not capture {}: {e:#}", m.vm_id);
            }
        }
        m.tear_down_if_idle().await;
    }
}

impl ProxyMachine {
    /// When a message asked for the wake it is still owed. `None` once Bruny answered, the machine
    /// was woken or paused since, or `RETRY_WAKE` is over.
    pub(super) fn wake_asked_at(&self) -> Option<DateTime<Utc>> {
        let asked_at = self.gate.wake_asked_at()?;
        let paused_at = self.record().and_then(|r| r.paused_at);
        let is_owed = self.clock().now() - asked_at < RETRY_WAKE
            && paused_at.is_none_or(|paused_at| paused_at < asked_at);
        is_owed.then_some(asked_at)
    }

    /// Whether an agent works on the machine. Until T3 was asked, one may.
    pub fn has_active_turn(&self) -> bool {
        self.sees_active_turn()
            .unwrap_or_else(|| self.gate.is_live())
    }

    /// `None`: not known.
    pub(crate) fn sees_active_turn(&self) -> Option<bool> {
        self.turns.lock().unwrap().active(self.clock().now())
    }

    /// Idle Tunnel Teardown, once nothing has used the machine for the grace period.
    async fn tear_down_if_idle(&self) {
        let Some(idle_since) = self.gate.idle_since() else {
            return;
        };
        if self.sees_active_turn() == Some(true) {
            self.gate.used();
            self.changed();
            return;
        }
        let minutes = |state: &crate::store::State| state.settings.idle_teardown_minutes;
        let minutes = self.context.store.read(minutes);
        let grace = TimeDelta::minutes(minutes.into());
        if self.clock().now() - idle_since < grace {
            return;
        }
        let captured = self.capture().await;
        // The Capture may have found an agent at work.
        if self.sees_active_turn() == Some(true) || !self.tear_down(idle_since).await {
            return;
        }
        tracing::info!("closed the idle tunnel to {}", self.vm_id);
        if let Err(e) = captured {
            tracing::warn!("{} was not captured before: {e:#}", self.vm_id);
            self.set_stale(true);
        }
    }

    pub(super) fn set_stale(&self, stale: bool) {
        if self.record().is_none_or(|r| r.cache_stale == stale) {
            return;
        }
        let saved = self.context.store.update(|state| {
            if let Some(record) = state.machines.get_mut(&self.vm_id) {
                record.cache_stale = stale;
            }
            Ok(())
        });
        if let Err(e) = saved {
            tracing::error!("could not save the state of {}: {e:#}", self.vm_id);
        }
    }

    /// Notes in the Capture which pause of this app followed it.
    fn note_pause(&self) {
        if let Some(record) = self.record()
            && let (Some(op_id), Some(paused_at)) = (record.pause_op_id, record.paused_at)
            && let Err(e) = self.recordings.note_pause(&op_id, paused_at)
        {
            tracing::warn!("could not note the pause of {}: {e:#}", self.vm_id);
        }
    }

    /// The last thing before a pause. However it ends, and even if it is given up, the proxy
    /// leaves the machine alone from then on: a tunnel opened again would be cut by the pause.
    pub async fn capture_before_pause(&self) -> Result<CaptureManifest> {
        struct Rest<'a>(&'a ProxyMachine);
        impl Drop for Rest<'_> {
            fn drop(&mut self) {
                self.0.gate.rest();
            }
        }
        let _rest = Rest(self);
        self.capture().await
    }

    /// Bruny did not take the pause that `capture_before_pause` was for: the machine goes on past
    /// that Capture, and T3 Code may see it again.
    pub fn pause_failed(&self) {
        if self.gate.stop_resting() {
            self.set_stale(true);
        }
    }

    /// Captures the machine anew for a person, waking it if need be.
    pub async fn refresh(&self) -> Result<()> {
        let reached = self.server(true).await;
        reached.map_err(|e| anyhow::anyhow!("{e}"))?;
        self.capture().await.map(|_| ())
    }

    /// Records the machine's T3 state: the whole shell, and every chat worth keeping. A chat that
    /// could not be read in time is left out, so that opening it asks the machine.
    pub(super) async fn capture(&self) -> Result<CaptureManifest> {
        let budget = self.clock().sleep(BUDGET);
        tokio::pin!(budget);
        // The wait counts too, as it does for the pause pipeline.
        let _capturing = tokio::select! {
            biased;
            capturing = self.capturing.lock() => capturing,
            () = &mut budget => anyhow::bail!("another Capture took too long"),
        };
        let endpoint = self.context.transport.tunnel_endpoint(&self.vm_id);
        let endpoint = endpoint.context("no tunnel is open")?;
        let token = self.upstream_token().map_err(|e| anyhow::anyhow!("{e}"))?;
        let server = &Server { endpoint, token };

        let head = async {
            let descriptor = self.identify(server).await?;
            let shell = self.fetch(server, "shell").await?;
            let mut shell: Value = serde_json::from_slice(&shell)?;
            ensure!(
                shell["snapshotSequence"].is_u64() && shell["threads"].is_array(),
                "the T3 server sent no shell"
            );
            if let Some(shell) = shell.as_object_mut() {
                // Only for the client that asked for it.
                shell.remove("projectIdentities");
            }
            anyhow::Ok((descriptor, shell))
        };
        let (descriptor, shell) = tokio::select! {
            head = head => head?,
            () = &mut budget => anyhow::bail!("the T3 server did not answer in time"),
        };
        let captured_at = self.clock().now();
        // Before anything else, as this is what keeps the tunnel open.
        self.turns.lock().unwrap().read(&shell, captured_at);

        let sequences = Mutex::new(BTreeMap::new());
        let details = async {
            tokio::join!(
                self.read_prompts(server, &shell),
                self.refresh_project_configs(server),
                self.refresh_scheduled_tasks(server),
                self.store_threads(server, &shell, captured_at, &sequences),
            )
        };
        tokio::select! {
            _ = details => {}
            () = &mut budget => tracing::info!("{}: not every chat was captured", self.vm_id),
        }
        let manifest = CaptureManifest {
            captured_at,
            server_version: descriptor["serverVersion"].as_str().map(str::to_owned),
            per_thread_sequences: sequences.into_inner().unwrap(),
            pause_op_id: None,
        };
        let capture = Capture {
            manifest: manifest.clone(),
            shell,
        };
        self.recordings.save_capture(capture)?;
        self.set_stale(false);
        Ok(manifest)
    }

    /// `path`: below T3's orchestration routes.
    async fn fetch(&self, server: &Server, path: &str) -> Result<Bytes> {
        let request = self
            .http
            .get(server.url(&format!("/api/orchestration/{path}")))
            .header(header::AUTHORIZATION, server.bearer()?)
            .header("x-t3-orchestration-protocol", "2")
            .timeout(REQUEST_TIMEOUT);
        Ok(request.send().await?.error_for_status()?.bytes().await?)
    }

    /// Looks into the chats whose turn waits for a person, for work that goes on meanwhile.
    async fn read_prompts(&self, server: &Server, shell: &Value) {
        // Owned, as the compiler cannot follow the borrows through the stream.
        let waiting: Vec<Value> = turns::waiting(shell).into_iter().cloned().collect();
        let reads = stream::iter(waiting).map(async |row| {
            let id = row["id"].as_str()?;
            let path = format!("threads/{}/bounded", urlencoding::encode(id));
            let read = self.fetch(server, &path).await;
            let read = read.inspect_err(|e| tracing::warn!("could not read chat {id}: {e:#}"));
            let snapshot: Value = serde_json::from_slice(&read.ok()?).ok()?;
            let works = turns::works_beside_prompt(shell, &row, &snapshot["projection"]);
            works.then(|| id.to_owned())
        });
        let read: Vec<Option<String>> = reads.buffer_unordered(FETCHES).collect().await;
        let working = read.into_iter().flatten().collect();
        self.turns.lock().unwrap().set_beside_prompt(working);
    }

    /// Reads every recorded `t3.json` again: it is served as last seen, and says where a new chat
    /// works.
    async fn refresh_project_configs(&self, server: &Server) {
        let read = |recorded: &mut super::cache::Recorded| {
            let cache = &recorded.cache;
            (cache.epoch, cache.project_config_reads())
        };
        let (epoch, reads) = self.recordings.with(read);
        if reads.is_empty() {
            return;
        }
        let (keys, payloads): (Vec<_>, Vec<_>) = reads.into_iter().unzip();
        let calls = payloads
            .into_iter()
            .map(|payload| ("projects.readFile".to_owned(), payload));
        match server.call_many(calls.collect()).await {
            Ok(answers) => self.recordings.with(|recorded| {
                for (key, answer) in keys.iter().zip(answers) {
                    if let Ok(value) = answer
                        && !value.is_null()
                    {
                        recorded.cache.refresh_unary(key, epoch, value);
                    }
                }
            }),
            Err(e) => tracing::warn!("could not read t3.json on {}: {e:#}", self.vm_id),
        }
    }

    /// Reads the automations again if T3 Code was shown them: agents change them too, and T3
    /// Code's editor saves every field as it was shown. A list not read again is forgotten.
    async fn refresh_scheduled_tasks(&self, server: &Server) {
        const TAG: &str = "scheduledTasks.subscribe";
        let key = request_key(TAG, &json!({}));
        if !self.recordings.with(|r| r.cache.has_stream(&key)) {
            return;
        }
        let first = |list: &Value| Some(list.clone());
        let list = server
            .subscribe_until(TAG, json!({}), REQUEST_TIMEOUT, first)
            .await;
        let list = list.ok().and_then(|(list, _)| list);
        self.recordings.with(|r| r.cache.refresh_stream(&key, list));
    }

    /// Fetches the chats not stored yet as they are now, and puts the sequence of every stored one
    /// in `sequences`.
    async fn store_threads(
        &self,
        server: &Server,
        shell: &Value,
        now: DateTime<Utc>,
        sequences: &Mutex<BTreeMap<String, u64>>,
    ) {
        let (flags, seen, earlier) = self.recordings.with(|recorded| {
            let cache = &recorded.cache;
            (
                cache.thread_encoding,
                cache.seen_sequences.clone(),
                recorded.capture.clone(),
            )
        });
        let earlier_rows: HashMap<&str, &Value> = earlier
            .iter()
            .flat_map(|capture| capture.shell["threads"].as_array())
            .flatten()
            .filter_map(|row| Some((row["id"].as_str()?, row)))
            .collect();
        let dir = self.recordings.dir();
        // The sequence the chat is stored at, if nothing shows that it changed since.
        let stored = |id: &str, row: &Value| {
            let sequence = *earlier.as_ref()?.manifest.per_thread_sequences.get(id)?;
            let same = earlier_rows.get(id) == Some(&row)
                && seen.get(id).is_none_or(|seen| *seen <= sequence);
            (same && threads::path(dir, id, sequence, flags).exists()).then_some(sequence)
        };
        let mut missing = Vec::new();
        for (id, row) in threads::wanted(shell, now, |id| seen.contains_key(id)) {
            match stored(id, row) {
                Some(sequence) => {
                    sequences.lock().unwrap().insert(id.to_owned(), sequence);
                }
                None => missing.push(id.to_owned()),
            }
        }
        let fetches = stream::iter(missing).for_each_concurrent(FETCHES, |id| async move {
            match self.store_thread(server, &id, flags).await {
                Ok(sequence) => {
                    sequences.lock().unwrap().insert(id, sequence);
                }
                Err(e) => tracing::warn!("could not store chat {id}: {e:#}"),
            }
        });
        fetches.await;
    }

    async fn store_thread(
        &self,
        server: &Server,
        id: &str,
        flags: threads::ThreadFlags,
    ) -> Result<u64> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Head {
            snapshot_sequence: u64,
        }
        let path = format!(
            "threads/{}/bounded?{}",
            urlencoding::encode(id),
            flags.query()
        );
        let snapshot = self.fetch(server, &path).await?;
        let Head { snapshot_sequence } = serde_json::from_slice(&snapshot)?;
        self.recordings.with(|_| {
            let file = threads::path(self.recordings.dir(), id, snapshot_sequence, flags);
            write_private(&file, &snapshot)
        })?;
        Ok(snapshot_sequence)
    }
}
