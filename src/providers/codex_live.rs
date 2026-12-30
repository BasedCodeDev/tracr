//! Passive monitoring and a separate operational connection to an existing Codex daemon.
//! Both own only their byte proxy, never the shared daemon.
use crate::{
    config::SourceConfig,
    domain::{ProviderId, RuntimeStatus, SessionKey, SessionSummary},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{Join, join},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

type Socket = WebSocketStream<Join<ChildStdout, ChildStdin>>;

pub(crate) const UNSAVED_TITLE: &str = "Unsaved Codex conversation";

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LiveSession {
    pub title: Option<String>,
    pub cwd: Option<PathBuf>,
    pub status: RuntimeStatus,
    pub(crate) summary: Option<SessionSummary>,
    pub(crate) unsaved: Option<SessionSummary>,
}

impl LiveSession {
    pub(crate) fn display_title<'a>(&'a self, saved_title: Option<&'a str>) -> &'a str {
        self.title
            .as_deref()
            .or(saved_title)
            .or_else(|| self.summary.as_ref().map(|summary| summary.title.as_str()))
            .unwrap_or(UNSAVED_TITLE)
    }
}

pub struct LiveClient {
    socket: Socket,
    // kill_on_drop affects only our byte proxy, never the shared daemon.
    _proxy: Option<Child>,
    sequence: u64,
    initialization: Value,
    source: SourceConfig,
}
impl Drop for LiveClient {
    fn drop(&mut self) {
        if let Some(mut proxy) = self._proxy.take() {
            let _ = proxy.start_kill();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = proxy.wait().await;
                });
            }
        }
    }
}
impl LiveClient {
    pub async fn connect(binary: &Path, source: SourceConfig) -> Result<Self, String> {
        timeout(Duration::from_secs(5), Self::open(binary, source, false))
            .await
            .map_err(|_| "live status connection timed out".to_owned())?
    }
    async fn open(binary: &Path, source: SourceConfig, operational: bool) -> Result<Self, String> {
        let mut proxy = Command::new(binary)
            .args(["app-server", "proxy"])
            .env("CODEX_HOME", &source.home)
            .current_dir(&source.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let stream = join(
            proxy.stdout.take().expect("piped stdout"),
            proxy.stdin.take().expect("piped stdin"),
        );
        let config = WebSocketConfig::default()
            .max_message_size(Some(8 * 1024 * 1024))
            .max_frame_size(Some(8 * 1024 * 1024));
        let (socket, _) = client_async_with_config("ws://localhost/", stream, Some(config))
            .await
            .map_err(|e| e.to_string())?;
        let mut client = Self {
            socket,
            _proxy: Some(proxy),
            sequence: 0,
            initialization: Value::Null,
            source,
        };
        client.initialization = client
            .call(
                "initialize",
                json!({"clientInfo":{"name":if operational {"tracr_release"} else {"tracr_live"}, "version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":operational}}),
            )
            .await?;
        client.send(json!({"method":"initialized"})).await?;
        Ok(client)
    }
    async fn send(&mut self, value: Value) -> Result<(), String> {
        self.socket
            .send(Message::Text(value.to_string().into()))
            .await
            .map_err(|e| e.to_string())
    }
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.sequence += 1;
        let id = self.sequence;
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        self.response(id, method).await
    }
    async fn response(&mut self, id: u64, method: &str) -> Result<Value, String> {
        while let Some(frame) = self.socket.next().await {
            let frame = frame.map_err(|e| e.to_string())?;
            match frame {
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                    if value.get("method").is_some() {
                        if value.get("id").is_some() {
                            return Err(
                                "unexpected server request on passive status connection".into()
                            );
                        }
                        continue;
                    }
                    if value.get("id").and_then(Value::as_u64) != Some(id) {
                        return Err("live status response ID mismatch".into());
                    }
                    if let Some(error) = value.get("error") {
                        return Err(format!("{method}: {error}"));
                    }
                    return value
                        .get("result")
                        .cloned()
                        .ok_or_else(|| "missing live status result".into());
                }
                Message::Ping(_) => self.socket.flush().await.map_err(|e| e.to_string())?,
                Message::Close(_) => break,
                Message::Pong(_) => {}
                _ => return Err("unexpected live status frame".into()),
            }
        }
        Err("live status connection closed".into())
    }
    pub async fn snapshot(&mut self) -> Result<BTreeMap<SessionKey, RuntimeStatus>, String> {
        Ok(self
            .session_snapshot()
            .await?
            .into_iter()
            .map(|(key, session)| (key, session.status))
            .collect())
    }
    /// Read loaded session metadata without loading history or resuming a thread.
    pub async fn session_snapshot(&mut self) -> Result<BTreeMap<SessionKey, LiveSession>, String> {
        timeout(Duration::from_secs(20), self.read_snapshot())
            .await
            .map_err(|_| "live status poll timed out".to_owned())?
    }
    async fn read_loaded_ids(&mut self) -> Result<HashSet<String>, String> {
        let mut ids = HashSet::new();
        let mut cursors = HashSet::new();
        let mut cursor = None;
        loop {
            let page = self
                .call("thread/loaded/list", json!({"limit":100,"cursor":cursor}))
                .await?;
            for id in page
                .get("data")
                .and_then(Value::as_array)
                .ok_or("invalid loaded thread list")?
            {
                ids.insert(
                    id.as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or("invalid loaded thread ID")?
                        .to_owned(),
                );
            }
            match page.get("nextCursor") {
                None | Some(Value::Null) => break,
                Some(Value::String(next)) if cursors.insert(next.clone()) => {
                    cursor = Some(next.clone())
                }
                _ => return Err("invalid or repeated live status cursor".into()),
            }
        }
        Ok(ids)
    }
    async fn read_snapshot(&mut self) -> Result<BTreeMap<SessionKey, LiveSession>, String> {
        let mut result = BTreeMap::new();
        for id in self.read_loaded_ids().await? {
            let response = self
                .call("thread/read", json!({"threadId":id,"includeTurns":false}))
                .await?;
            let thread = response.get("thread").ok_or("missing live thread")?;
            if thread.get("id").and_then(Value::as_str) != Some(&id) {
                return Err("live thread identity mismatch".into());
            }
            if super::codex::is_guardian(thread) {
                continue;
            }
            let status = RuntimeStatus::from_codex(thread.get("status"));
            if status == RuntimeStatus::Unloaded {
                continue;
            }
            let title = super::codex::context_title(thread).map(str::to_owned);
            let path = thread.get("path").and_then(Value::as_str);
            let archived = path.is_some_and(|path| {
                Path::new(path).starts_with(self.source.home.join("archived_sessions"))
            });
            let summary =
                super::codex::CodexProvider::summary(&self.source, thread.clone(), archived).ok();
            let (summary, unsaved) = if path.is_some() {
                (summary, None)
            } else {
                (
                    None,
                    summary.map(|mut summary| {
                        if summary.subagent.is_none() {
                            summary.title = title.as_deref().unwrap_or(UNSAVED_TITLE).into();
                        }
                        summary
                    }),
                )
            };
            result.insert(
                SessionKey {
                    provider: ProviderId("codex".into()),
                    source_id: self.source.id.clone(),
                    native_id: id.clone(),
                },
                LiveSession {
                    title,
                    cwd: thread.get("cwd").and_then(Value::as_str).map(PathBuf::from),
                    status,
                    summary,
                    unsaved,
                },
            );
        }
        Ok(result)
    }
}

/// Separate connection used only by confirmed relocation operations.
pub(crate) struct OperationalClient(LiveClient);
impl OperationalClient {
    pub(crate) async fn closure_snapshot(
        &mut self,
    ) -> Result<BTreeMap<SessionKey, LiveSession>, String> {
        self.0.session_snapshot().await
    }
    pub(crate) fn validate_server_home(&self, home: &Path) -> Result<(), String> {
        let init = &self.0.initialization;
        let server_home = init["codexHome"]
            .as_str()
            .ok_or("Shared daemon did not report its Codex home")?;
        let actual = std::fs::canonicalize(server_home).map_err(|e| e.to_string())?;
        let expected = std::fs::canonicalize(home).map_err(|e| e.to_string())?;
        if actual != expected {
            return Err("Shared daemon belongs to a different Codex home".into());
        }
        Ok(())
    }
    pub(crate) async fn connect(binary: &Path, source: SourceConfig) -> Result<Self, String> {
        timeout(
            Duration::from_secs(5),
            LiveClient::open(binary, source, true),
        )
        .await
        .map_err(|_| "release connection timed out".to_owned())?
        .map(Self)
    }
    /// Send the approved operation here. Once sent, cancellation must not
    /// prevent restoration. The bounded continuation can only unarchive,
    /// never start another termination or repeat either request.
    pub(crate) async fn archive_and_restore(mut self, thread: &str) -> Result<Value, String> {
        self.0.sequence += 1;
        let id = self.0.sequence;
        let params = json!({"threadId":thread});
        self.0
            .send(json!({"id":id, "method":"thread/archive", "params":params}))
            .await?;
        tokio::spawn(async move {
            timeout(Duration::from_secs(15), async {
                self.0.response(id, "thread/archive").await?;
                self.call("thread/unarchive", params).await
            })
            .await
            .map_err(|_| "Archive restoration timed out".to_owned())?
        })
        .await
        .map_err(|error| error.to_string())?
    }
    pub(crate) async fn is_loaded(&mut self, id: &str) -> Result<bool, String> {
        timeout(Duration::from_secs(20), self.0.read_loaded_ids())
            .await
            .map_err(|_| "live session ownership check timed out".to_owned())?
            .map(|ids| ids.contains(id))
    }
    pub(crate) async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.0.call(method, params).await
    }
}
