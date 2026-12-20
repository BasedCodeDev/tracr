//! Codex adapter for session metadata, searchable history, and conversation forks.
use super::{Cursor, ProviderError, SessionPage, SessionProvider};
use crate::{config::SourceConfig, domain::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::{fd::AsRawFd, unix::net::UnixStream};
use std::{
    collections::{BTreeSet, VecDeque},
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    task::JoinHandle,
    time::timeout,
};

pub(crate) const SOURCE_KINDS: &[&str] = &[
    "cli",
    "vscode",
    "exec",
    "appServer",
    "subAgent",
    "subAgentReview",
    "subAgentCompact",
    "subAgentThreadSpawn",
    "subAgentOther",
    "unknown",
];
// The API groups Guardian with unrelated "other" subagents. Filter the exact
// metadata marker instead of excluding that entire category or matching titles.
pub(crate) fn is_guardian(thread: &Value) -> bool {
    ["/source/subAgent/other", "/source/subagent/other"]
        .iter()
        .any(|pointer| thread.pointer(pointer).and_then(Value::as_str) == Some("guardian"))
}

const DEADLINE: Duration = Duration::from_secs(20);
pub(crate) const SESSION_ID_TITLE: &str = r#"tui.terminal_title=["session-id"]"#;

pub(super) fn context_title(thread: &Value) -> Option<&str> {
    let id = thread["id"].as_str().unwrap_or_default();
    ["name", "preview"].into_iter().find_map(|field| {
        thread[field]
            .as_str()
            .filter(|s| !s.trim().is_empty() && *s != id && !s.chars().eq(id.chars().take(12)))
    })
}

pub(crate) fn subagent(thread: &Value) -> Option<Subagent> {
    if !thread["attachedToThreadId"].is_null() {
        return None;
    }
    let source = &thread["source"];
    let kind = source.as_str().unwrap_or_default();
    let detail = source.get("subAgent").or_else(|| source.get("subagent"));
    let spawn = detail.and_then(|value| {
        value
            .get("threadSpawn")
            .or_else(|| value.get("thread_spawn"))
    });
    let parent = thread["parentThreadId"].as_str();
    if detail.is_none() && !kind.starts_with("subAgent") && parent.is_none() {
        return None;
    }
    let spawn_field = |camel: &str, snake: &str| {
        spawn
            .and_then(|value| value.get(camel).or_else(|| value.get(snake)))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    };
    // Native spawned agents can also be history forks. A plain fork is
    // independent unless both explicit spawn records agree with the fork.
    if !thread["forkedFromId"].is_null()
        && !(parent.is_some()
            && parent == thread["forkedFromId"].as_str()
            && parent == spawn_field("parentThreadId", "parent_thread_id"))
    {
        return None;
    }
    let task = spawn_field("agentPath", "agent_path")
        .and_then(|path| path.rsplit('/').next())
        .filter(|path| !path.trim().is_empty() && *path != "root")
        .map(str::to_owned);
    let nickname = thread["agentNickname"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| spawn_field("agentNickname", "agent_nickname"))
        .map(str::to_owned);
    Some(Subagent {
        parent_id: parent
            .or_else(|| spawn_field("parentThreadId", "parent_thread_id"))
            .filter(|id| !id.is_empty() && Some(*id) != thread["id"].as_str())
            .map(str::to_owned),
        task,
        nickname,
    })
}

fn subagent_title(agent: &Subagent) -> String {
    if let Some(task) = &agent.task {
        let task = task.replace(['_', '-'], " ");
        let task = task.trim();
        if let Some(first) = task.chars().next() {
            return format!("{}{}", first.to_uppercase(), &task[first.len_utf8()..]);
        }
    }
    agent
        .nickname
        .as_ref()
        .cloned()
        .unwrap_or_else(|| "Unnamed agent".into())
}

#[cfg(test)]
#[test]
fn spawned_metadata_names_children_and_excludes_forks() {
    for source in [
        json!({"subAgent":{"threadSpawn":{"parentThreadId":"parent","agentPath":"/root/square_spec","agentNickname":"Lovelace"}}}),
        json!({"subagent":{"thread_spawn":{"parent_thread_id":"parent","agent_path":"/root/square_spec","agent_nickname":"Lovelace"}}}),
    ] {
        let mut thread = json!({"id":"01a212ec-778c-7390-bb58-25009eba9b21","source":source});
        let agent = subagent(&thread).unwrap();
        assert_eq!(agent.parent_id.as_deref(), Some("parent"));
        assert_eq!(subagent_title(&agent), "Square spec");
        assert_eq!(context_title(&thread), None);
        thread["name"] = json!("Explicit name");
        assert_eq!(context_title(&thread), Some("Explicit name"));
        thread["parentThreadId"] = json!("parent");
        thread["forkedFromId"] = json!("parent");
        assert_eq!(
            subagent(&thread).unwrap().parent_id.as_deref(),
            Some("parent")
        );
        thread["forkedFromId"] = json!("original");
        assert!(subagent(&thread).is_none());
    }
}

#[cfg(test)]
#[test]
fn attached_forks_keep_their_title_and_display_parent_only() {
    let source = SourceConfig {
        id: SourceId("test".into()),
        home: Path::new("/test").into(),
    };
    let mut thread = json!({"id":"icons","name":"Generate trap door action icons",
        "forkedFromId":"crypts","attachedToThreadId":"crypts","createdAt":1,"updatedAt":2});
    let chat = CodexProvider::summary(&source, thread.clone(), false).unwrap();
    assert_eq!(chat.title, "Generate trap door action icons");
    assert_eq!(chat.display_parent_key().unwrap().native_id, "crypts");
    assert!(chat.subagent.is_none() && chat.parent_key().is_none());
    for invalid in [Value::Null, json!("icons"), json!(" "), json!(false)] {
        thread["attachedToThreadId"] = invalid;
        let fork = CodexProvider::summary(&source, thread.clone(), false).unwrap();
        assert!(fork.display_parent_key().is_none());
    }
}

pub(crate) fn is_thread_id(id: &str) -> bool {
    id.len() == 36 && is_thread_id_prefix(id)
}

pub(crate) fn is_thread_id_prefix(id: &str) -> bool {
    id.len() <= 36
        && id.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

const REVIEW_DEADLINE: Duration = Duration::from_secs(3);
const REVIEW_TURNS: usize = 5;
const REVIEW_CHARACTERS: usize = 2_000;

pub(crate) async fn review_reply(
    binary: &Path,
    source: &SourceConfig,
    thread: &str,
) -> Option<String> {
    // This client owns its app server so aborting review cannot interrupt the
    // browser's shared metadata connection or leave an unread reply on it.
    timeout(REVIEW_DEADLINE, async {
        let mut rpc = Rpc::start(binary, &source.home).await.ok()?;
        let result = rpc.call(
            "thread/turns/list",
            json!({"threadId":thread, "itemsView":"full", "limit":REVIEW_TURNS, "sortDirection":"desc"}),
        ).await.ok()?;
        review_excerpt(&result["data"])
    }).await.ok().flatten()
}

fn review_excerpt(turns: &Value) -> Option<String> {
    let reply = turns
        .as_array()?
        .iter()
        .take(REVIEW_TURNS)
        .filter(|turn| turn["status"] == "completed")
        .find_map(|turn| {
            crate::search::extract_turns(&json!([turn]))
                .ok()?
                .into_iter()
                .rev()
                .find(|item| item.kind == crate::search::ContentKind::Final)
        })?;
    // Markdown uses leading spaces for code and trailing spaces for hard breaks.
    let mut chars = reply.text.trim_matches(['\r', '\n']).chars();
    let mut excerpt: String = chars.by_ref().take(REVIEW_CHARACTERS).collect();
    if chars.next().is_some() {
        excerpt.pop();
        excerpt.push('…');
    }
    Some(excerpt)
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn review_preserves_markdown_indentation() {
        let turns = json!([{
            "status": "completed",
            "items": [{"type": "agentMessage", "phase": "final_answer", "text": "\n    code\n"}]
        }]);
        assert_eq!(review_excerpt(&turns).as_deref(), Some("    code"));
    }

    #[test]
    fn review_uses_the_newest_completed_final_reply_in_the_bounded_page() {
        let turn = |status: &str, phase: Option<&str>, text: &str| json!({"status":status,"items":[{"type":"agentMessage","phase":phase,"text":text}]});
        let long = "雪".repeat(REVIEW_CHARACTERS + 1);
        let turns = json!([
            turn("inProgress", Some("final_answer"), "unfinished"),
            turn("completed", Some("commentary"), "progress only"),
            turn("completed", None, &long),
            turn("completed", Some("final_answer"), "older"),
        ]);
        let excerpt = review_excerpt(&turns).unwrap();
        assert_eq!(excerpt.chars().count(), REVIEW_CHARACTERS);
        assert_eq!(excerpt.chars().last(), Some('…'));
        assert!(excerpt.starts_with('雪'));
        assert_eq!(
            review_excerpt(&json!([turn("failed", None, "failed")])),
            None
        );
        let mut turns = vec![turn("inProgress", None, "pending"); REVIEW_TURNS];
        turns.push(turn(
            "completed",
            Some("final_answer"),
            "outside the lookup",
        ));
        assert_eq!(review_excerpt(&json!(turns)), None);
    }
}

pub(crate) struct Rpc {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    sequence: u64,
    stderr: Arc<StdMutex<VecDeque<u8>>>,
    stderr_task: JoinHandle<()>,
    failed: bool,
}
impl Drop for Rpc {
    fn drop(&mut self) {
        self.stderr_task.abort();
        // kill_on_drop also handles cancellation during an in-flight request.
    }
}
impl Rpc {
    pub(crate) async fn start(binary: &Path, home: &Path) -> Result<Self, ProviderError> {
        if !home.is_dir() {
            return Err(ProviderError::Unavailable(format!(
                "Codex home is not an accessible directory: {}",
                home.display()
            )));
        }
        let mut child = Command::new(binary)
            .args(["app-server", "--stdio"])
            .env("CODEX_HOME", home)
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut errors = child.stderr.take().expect("piped stderr");
        let stderr = Arc::new(StdMutex::new(VecDeque::new()));
        let captured = stderr.clone();
        let stderr_task = tokio::spawn(async move {
            let mut buffer = [0; 1024];
            while let Ok(n) = errors.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                if let Ok(mut tail) = captured.lock() {
                    tail.extend(&buffer[..n]);
                    while tail.len() > 8192 {
                        tail.pop_front();
                    }
                }
            }
        });
        let mut rpc = Self {
            child,
            input,
            output,
            sequence: 0,
            stderr,
            stderr_task,
            failed: false,
        };
        rpc.call(
            "initialize",
            json!({"clientInfo":{"name":"tracr", "version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}),
        )
        .await?;
        rpc.write(json!({"method":"initialized"})).await?;
        Ok(rpc)
    }
    async fn write(&mut self, value: Value) -> Result<(), ProviderError> {
        let mut bytes =
            serde_json::to_vec(&value).map_err(|e| ProviderError::InvalidData(e.to_string()))?;
        bytes.push(b'\n');
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| ProviderError::Unavailable("server closed".into()))?;
        input.write_all(&bytes).await?;
        input.flush().await?;
        Ok(())
    }
    async fn exchange(&mut self, method: &str, params: Value) -> Result<Value, ProviderError> {
        self.sequence += 1;
        let id = self.sequence;
        self.write(json!({"id":id,"method":method,"params":params}))
            .await?;
        loop {
            let mut line = String::new();
            // Bound individual protocol frames; an oversized record fails the source.
            let n = (&mut self.output)
                .take(8 * 1024 * 1024 + 1)
                .read_line(&mut line)
                .await?;
            if n == 0 {
                return Err(ProviderError::Unavailable("Codex server exited".into()));
            }
            if n > 8 * 1024 * 1024 {
                return Err(ProviderError::InvalidData("oversized RPC frame".into()));
            }
            let message: Value = serde_json::from_str(&line)
                .map_err(|e| ProviderError::InvalidData(e.to_string()))?;
            if message.get("method").is_some() {
                if message.get("id").is_some() {
                    return Err(ProviderError::Unavailable(
                        "unexpected server request during metadata browsing".into(),
                    ));
                }
                continue; // Notifications are not responses.
            }
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                return Err(ProviderError::InvalidData(
                    "RPC response ID mismatch".into(),
                ));
            }
            if let Some(error) = message.get("error") {
                return Err(ProviderError::CodexRpc {
                    packet: error.clone(),
                    diagnostics: String::new(),
                });
            }
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| ProviderError::InvalidData("RPC response has no result".into()));
        }
    }
    pub(crate) async fn call(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, ProviderError> {
        if self.failed {
            return Err(ProviderError::Unavailable(
                "server connection failed; refresh to reconnect".into(),
            ));
        }
        let result = timeout(DEADLINE, self.exchange(method, params))
            .await
            .unwrap_or_else(|_| {
                Err(ProviderError::Unavailable(format!(
                    "{method} timed out after 20 seconds"
                )))
            });
        if let Err(error) = result {
            self.failed = true;
            let _ = self.child.start_kill();
            let tail = self
                .stderr
                .lock()
                .map(|s| {
                    String::from_utf8_lossy(&s.iter().copied().collect::<Vec<_>>()).into_owned()
                })
                .unwrap_or_default();
            let diagnostics = if tail.is_empty() {
                String::new()
            } else {
                format!("; stderr: {tail}")
            };
            return Err(match error {
                ProviderError::CodexRpc { packet, .. } => ProviderError::CodexRpc {
                    packet,
                    diagnostics,
                },
                error => ProviderError::Unavailable(format!("{error}{diagnostics}")),
            });
        }
        result
    }
    /// An unsaved thread can legitimately be absent. Keep that reply off the
    /// discovery connection, where a rejected request retires the connection.
    pub(crate) async fn thread_title(&mut self, id: &str) -> Result<Option<String>, ProviderError> {
        let response = timeout(
            Duration::from_secs(2),
            self.exchange("thread/read", json!({"threadId":id,"includeTurns":false})),
        )
        .await
        .map_err(|_| ProviderError::Unavailable("Session title read timed out".into()))?;
        let thread = match response {
            Ok(value) => value,
            Err(ProviderError::CodexRpc { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        let thread = &thread["thread"];
        if thread["id"].as_str() != Some(id) {
            return Err(ProviderError::InvalidData(
                "Session identity mismatch".into(),
            ));
        }
        Ok(context_title(thread).map(str::to_owned))
    }

    pub(crate) async fn recent_thread_ids(&mut self) -> Result<Vec<String>, ProviderError> {
        let response = timeout(
            Duration::from_secs(2),
            self.exchange(
                "thread/list",
                json!({
                    "limit": 100, "archived": false, "modelProviders": [],
                    "sourceKinds": SOURCE_KINDS, "sortKey": "updated_at",
                    "sortDirection": "desc", "useStateDbOnly": true
                }),
            ),
        )
        .await
        .map_err(|_| ProviderError::Unavailable("Recent session lookup timed out".into()))??;
        Ok(response["data"]
            .as_array()
            .ok_or_else(|| ProviderError::InvalidData("thread/list missing data array".into()))?
            .iter()
            .filter(|thread| !is_guardian(thread))
            .filter_map(|thread| thread["id"].as_str())
            .filter(|id| is_thread_id(id))
            .map(str::to_owned)
            .collect())
    }

    /// An exact native not-found response is positive readback after hard deletion.
    pub(crate) async fn thread_is_absent(&mut self, id: &str) -> Result<bool, ProviderError> {
        Ok(self.read_if_present(id).await?.is_none())
    }

    // An exact absence is a valid reply. Keep the connection usable for the
    // remaining inventory, unlike a failed operational RPC.
    pub(crate) async fn read_if_present(
        &mut self,
        id: &str,
    ) -> Result<Option<Value>, ProviderError> {
        let result = timeout(
            DEADLINE,
            self.exchange("thread/read", json!({"threadId":id,"includeTurns":false})),
        )
        .await
        .map_err(|_| ProviderError::Unavailable("Session readback timed out".into()))?;
        match result {
            Ok(value) => Ok(Some(value["thread"].clone())),
            Err(ProviderError::CodexRpc { packet, .. })
                if packet["code"].as_i64() == Some(-32600)
                    && packet["message"].as_str() == Some(&format!("thread not loaded: {id}")) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn close(&mut self) {
        self.input.take();
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
        self.stderr_task.abort();
    }
}

pub struct CodexProvider {
    source: SourceConfig,
    binary: std::path::PathBuf,
    rpc: Mutex<Rpc>,
    listed: StdMutex<BTreeSet<SessionKey>>,
    startup_trace: crate::startup_trace::Trace,
}
#[derive(Serialize, Deserialize)]
struct Position {
    #[serde(default)]
    fallback: bool,
    archived: bool,
    cursor: Option<String>,
}

impl CodexProvider {
    pub(crate) async fn prepare_interactive_resume(
        &self,
        session: &SessionSummary,
    ) -> Result<ResumeCommand, ProviderError> {
        let mut command = self.prepare_resume(session).await?;
        ensure_worktree_daemon(&mut command.launch, &self.source.home)
            .await
            .map_err(ProviderError::Unavailable)?;
        Ok(command)
    }

    pub async fn connect(binary: &Path, source: SourceConfig) -> Result<Self, ProviderError> {
        Self::connect_with_trace(binary, source, Default::default()).await
    }
    pub(crate) async fn connect_with_trace(
        binary: &Path,
        source: SourceConfig,
        startup_trace: crate::startup_trace::Trace,
    ) -> Result<Self, ProviderError> {
        let initialize = startup_trace.span("codex_initialize");
        let rpc = Rpc::start(binary, &source.home).await;
        initialize.finish(if rpc.is_ok() { "ok" } else { "error" }, None);
        Ok(Self {
            source,
            binary: binary.to_owned(),
            rpc: Mutex::new(rpc?),
            listed: StdMutex::new(BTreeSet::new()),
            startup_trace,
        })
    }
    pub async fn close(&self) {
        self.rpc.lock().await.close().await;
    }
    pub(crate) fn summary(
        source: &SourceConfig,
        value: Value,
        archived: bool,
    ) -> Result<SessionSummary, ProviderError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Thread {
            id: String,
            cwd: Option<std::path::PathBuf>,
            created_at: i64,
            updated_at: i64,
            source: Option<Value>,
            git_info: Option<Value>,
            can_accept_direct_input: Option<bool>,
        }
        let attached_to_thread_id = value["attachedToThreadId"]
            .as_str()
            .filter(|id| !id.trim().is_empty() && Some(*id) != value["id"].as_str())
            .map(str::to_owned);
        let subagent = subagent(&value);
        let title = context_title(&value)
            .map(str::to_owned)
            .or_else(|| subagent.as_ref().map(subagent_title))
            .unwrap_or_else(|| "Untitled session".into());
        let thread: Thread =
            serde_json::from_value(value).map_err(|e| ProviderError::InvalidData(e.to_string()))?;
        if thread.id.is_empty() {
            return Err(ProviderError::InvalidData("empty thread ID".into()));
        }
        let git = thread.git_info.map(|v| GitMetadata {
            branch: v["branch"].as_str().map(str::to_owned),
            origin_url: v["originUrl"].as_str().map(str::to_owned),
            commit: v["sha"].as_str().map(str::to_owned),
        });
        Ok(SessionSummary {
            key: SessionKey {
                provider: ProviderId("codex".into()),
                source_id: source.id.clone(),
                native_id: thread.id,
            },
            title,
            cwd: thread.cwd,
            created_at: thread.created_at,
            updated_at: thread.updated_at,
            archived,
            can_accept_direct_input: thread.can_accept_direct_input,
            source_kind: thread.source.map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            }),
            attached_to_thread_id,
            subagent,
            git,
        })
    }

    async fn read_session(
        &self,
        key: &SessionKey,
    ) -> Result<Option<(SessionSummary, Option<std::path::PathBuf>)>, ProviderError> {
        if key.source_id != self.source.id || key.provider.0 != "codex" {
            return Ok(None);
        }
        let thread = self
            .rpc
            .lock()
            .await
            .call(
                "thread/read",
                json!({"threadId":key.native_id,"includeTurns":false}),
            )
            .await?;
        let thread = &thread["thread"];
        if is_guardian(thread) {
            return Ok(None);
        }
        let rollout = thread["path"].as_str().map(std::path::PathBuf::from);
        let summary = Self::summary(&self.source, thread.clone(), false)?;
        Ok(Some((summary, rollout)))
    }

    pub(crate) async fn capture_session(
        &self,
        key: &SessionKey,
    ) -> Result<Option<(SessionSummary, Option<std::path::PathBuf>)>, ProviderError> {
        Ok(self.read_session(key).await?.map(|(summary, path)| {
            let rollout = path
                .as_deref()
                .and_then(|path| super::codex_standalone::capture_rollout(&self.source.home, path));
            (summary, rollout)
        }))
    }

    pub(crate) async fn visible_history(
        &self,
        key: &SessionKey,
    ) -> Result<Vec<crate::transcript::VisibleHistoryTurn>, ProviderError> {
        self.read_history(key, crate::transcript::visible_turns)
            .await
    }

    async fn read_history<T>(
        &self,
        key: &SessionKey,
        project: fn(&Value) -> Result<Vec<T>, ProviderError>,
    ) -> Result<Vec<T>, ProviderError> {
        if key.provider.0 != "codex" || key.source_id != self.source.id {
            return Err(ProviderError::InvalidData("Session source mismatch".into()));
        }
        let mut rpc = self.rpc.lock().await;
        let mut cursor: Option<String> = None;
        let mut seen = BTreeSet::new();
        let mut content = Vec::new();
        loop {
            let response = rpc
                .call(
                    "thread/turns/list",
                    json!({
                        "threadId": key.native_id, "itemsView": "full", "limit": 20,
                        "sortDirection": "asc", "cursor": cursor
                    }),
                )
                .await;
            let response = match response {
                Err(ProviderError::CodexRpc { packet, .. })
                    if cursor.is_none()
                        && (packet["code"] == -32601
                            || (packet["code"] == -32600
                                && packet["message"]
                                    == format!("thread not loaded: {}", key.native_id))) =>
                {
                    // RPC errors retire the connection. Compatibility reads use a fresh one.
                    *rpc = Rpc::start(&self.binary, &self.source.home).await?;
                    let value = rpc
                        .call(
                            "thread/read",
                            json!({"threadId":key.native_id,"includeTurns":true}),
                        )
                        .await?;
                    if value["thread"]["id"].as_str() != Some(&key.native_id) {
                        return Err(ProviderError::InvalidData(
                            "Session identity mismatch".into(),
                        ));
                    }
                    return project(&value["thread"]["turns"]);
                }
                other => other?,
            };
            content.extend(project(&response["data"])?);
            cursor = match response.get("nextCursor") {
                None | Some(Value::Null) => return Ok(content),
                Some(Value::String(next)) if seen.insert(next.clone()) => Some(next.clone()),
                _ => {
                    return Err(ProviderError::InvalidData(
                        "Invalid or repeated history cursor".into(),
                    ));
                }
            };
        }
    }
}

impl SessionProvider for CodexProvider {
    async fn search_content(
        &self,
        key: &SessionKey,
    ) -> Result<Vec<crate::search::Content>, ProviderError> {
        self.read_history(key, crate::search::extract_turns).await
    }
    async fn prepare_resume(
        &self,
        session: &SessionSummary,
    ) -> Result<ResumeCommand, ProviderError> {
        if session.key.provider.0 != "codex" || session.key.source_id != self.source.id {
            return Err(ProviderError::Unavailable(
                "Session belongs to a different Codex source.".into(),
            ));
        }
        if let Some(reason) = resume_blocker(session) {
            return Err(ProviderError::Unavailable(reason.into()));
        }
        let fresh = self.read(&session.key).await?.ok_or_else(|| {
            ProviderError::Unavailable(
                "Session is no longer available; refresh the inventory.".into(),
            )
        })?;
        if fresh.key != session.key {
            return Err(ProviderError::InvalidData(
                "Codex returned a different session identity.".into(),
            ));
        }
        if let Some(reason) = resume_blocker(&fresh) {
            return Err(ProviderError::Unavailable(reason.into()));
        }
        let cwd = fresh
            .cwd
            .as_ref()
            .filter(|p| p.is_absolute())
            .cloned()
            .ok_or_else(|| {
                ProviderError::Unavailable(
                    "No usable local working directory is recorded for this session.".into(),
                )
            })?;
        let path = cwd.clone();
        let status = tokio::task::spawn_blocking(move || classify_folder(Some(&path)))
            .await
            .map_err(|e| ProviderError::Unavailable(e.to_string()))?;
        match status {
            FolderStatus::Available => {}
            FolderStatus::Unlinked => {
                return Err(ProviderError::Unavailable(format!(
                    "Folder no longer exists: {}. Select Move session (m).",
                    cwd.display()
                )));
            }
            FolderStatus::Inaccessible { reason } => {
                return Err(ProviderError::Unavailable(format!(
                    "Cannot access {}: {reason}",
                    cwd.display()
                )));
            }
            FolderStatus::Unknown => {
                return Err(ProviderError::Unavailable(
                    "Unknown working directory.".into(),
                ));
            }
        }
        let mut args = vec![
            "resume".into(),
            "--cd".into(),
            cwd.clone().into_os_string(),
            "-c".into(),
            SESSION_ID_TITLE.into(),
        ];
        attach_shared_daemon(&mut args, &self.source);
        args.extend(["--".into(), fresh.key.native_id.clone().into()]);
        Ok(ResumeCommand {
            launch: LaunchCommand {
                executable: self.binary.clone(),
                args,
                cwd,
                env: vec![(
                    "CODEX_HOME".into(),
                    self.source.home.clone().into_os_string(),
                )],
            },
            session: fresh,
        })
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            list: Capability::Supported,
            read: Capability::Supported,
            resume: Capability::Supported,
            // Each preview verifies version and each execution verifies exclusive access.
            relocation: Capability::Supported,
        }
    }
    async fn list(&self, cursor: Option<Cursor>) -> Result<SessionPage, ProviderError> {
        let position = match cursor {
            None => {
                self.listed.lock().expect("listed lock").clear();
                Position {
                    fallback: false,
                    archived: false,
                    cursor: None,
                }
            }
            Some(c) => serde_json::from_str(&c.0).map_err(|_| ProviderError::InvalidCursor)?,
        };
        let request = self
            .startup_trace
            .span(match (position.fallback, position.archived) {
                (false, false) => "codex_database_list",
                (false, true) => "codex_database_list_archived",
                (true, false) => "codex_reconciled_list",
                (true, true) => "codex_reconciled_list_archived",
            });
        let response = self.rpc.lock().await.call("thread/list", json!({"limit":100,"archived":position.archived,"cursor":position.cursor,"modelProviders":[],"sourceKinds":SOURCE_KINDS,"sortKey":"updated_at","sortDirection":"desc","useStateDbOnly":!position.fallback})).await;
        let rows = response
            .as_ref()
            .ok()
            .and_then(|value| value["data"].as_array())
            .map(Vec::len);
        request.finish(if rows.is_some() { "ok" } else { "error" }, rows);
        let response = match response {
            Ok(response) => response,
            Err(error)
                if !position.fallback
                    && ["-32601", "-32602", "-32603"]
                        .iter()
                        .any(|code| error.to_string().contains(code)) =>
            {
                let reconnect = self.startup_trace.span("codex_reconnect");
                let rpc = Rpc::start(&self.binary, &self.source.home).await;
                reconnect.finish(if rpc.is_ok() { "ok" } else { "error" }, None);
                let rpc = rpc?;
                *self.rpc.lock().await = rpc;
                return Ok(SessionPage {
                    sessions: Vec::new(),
                    warnings: vec![format!(
                        "Database listing unavailable; using reconciled discovery: {error}"
                    )],
                    next: Some(Cursor(
                        serde_json::to_string(&Position {
                            fallback: true,
                            archived: false,
                            cursor: None,
                        })
                        .expect("position"),
                    )),
                });
            }
            Err(error) => return Err(error),
        };
        let data = response["data"]
            .as_array()
            .ok_or_else(|| ProviderError::InvalidData("thread/list missing data array".into()))?;
        let mut sessions = Vec::new();
        let mut warnings = Vec::new();
        for value in data {
            if is_guardian(value) {
                continue;
            }
            match Self::summary(&self.source, value.clone(), position.archived) {
                Ok(mut summary) => {
                    if self
                        .listed
                        .lock()
                        .expect("listed lock")
                        .contains(&summary.key)
                    {
                        continue;
                    }
                    if position.fallback {
                        let read = self.startup_trace.span("codex_reconcile_read");
                        let result = self.read(&summary.key).await;
                        read.finish(
                            match &result {
                                Ok(Some(_)) => "ok",
                                Ok(None) => "missing",
                                Err(_) => "error",
                            },
                            None,
                        );
                        match result {
                            Ok(Some(mut fresh)) => {
                                fresh.archived = position.archived;
                                summary = fresh;
                            }
                            Ok(None) => continue,
                            Err(error) => {
                                warnings.push(format!(
                                    "Could not reconcile {}: {error}",
                                    summary.key.native_id
                                ));
                                continue;
                            }
                        }
                    }
                    self.listed
                        .lock()
                        .expect("listed lock")
                        .insert(summary.key.clone());
                    sessions.push(summary);
                }
                Err(error) => warnings.push(error.to_string()),
            }
        }
        let next = match response.get("nextCursor") {
            Some(Value::String(cursor)) => Some(Position {
                fallback: position.fallback,
                archived: position.archived,
                cursor: Some(cursor.clone()),
            }),
            None | Some(Value::Null) if !position.archived => Some(Position {
                fallback: position.fallback,
                archived: true,
                cursor: None,
            }),
            None | Some(Value::Null) if !position.fallback => Some(Position {
                fallback: true,
                archived: false,
                cursor: None,
            }),
            None | Some(Value::Null) => None,
            _ => return Err(ProviderError::InvalidData("invalid nextCursor".into())),
        }
        .map(|p| Cursor(serde_json::to_string(&p).expect("serializable position")));
        Ok(SessionPage {
            sessions,
            next,
            warnings,
        })
    }
    async fn read(&self, key: &SessionKey) -> Result<Option<SessionSummary>, ProviderError> {
        Ok(self.read_session(key).await?.map(|(summary, _)| summary))
    }
}

pub(crate) async fn fork_into_checkout(
    binary: &Path,
    source: &SourceConfig,
    parent: &SessionSummary,
    target: &Path,
) -> Result<SessionSummary, String> {
    let origin = parent.cwd.as_deref().ok_or("Session folder is unknown.")?;
    let destination = target.to_str().ok_or("Destination is not UTF-8.")?;
    let mut rpc = Rpc::start(binary, &source.home)
        .await
        .map_err(|error| error.to_string())?;
    let saved_parent = rpc
        .call(
            "thread/read",
            json!({"threadId": parent.key.native_id, "includeTurns": false}),
        )
        .await
        .map_err(|error| error.to_string())?;
    if saved_parent["thread"]["id"] != parent.key.native_id
        || saved_parent["thread"]["cwd"].as_str().map(Path::new) != Some(origin)
    {
        return Err(
            "The source session's checkout changed. Refresh sessions before forking.".into(),
        );
    }
    crate::worktrees::validate_branch(origin, target).await?;
    let response = rpc
        .call(
            "thread/fork",
            json!({
                "threadId": parent.key.native_id,
                "cwd": destination,
                "runtimeWorkspaceRoots": [destination],
                "excludeTurns": true,
                "deferGoalContinuation": true,
            }),
        )
        .await
        .map_err(|error| {
            format!("Could not verify fork creation. Refresh sessions before retrying. {error}")
        })?;
    let id = response["thread"]["id"]
        .as_str()
        .filter(|id| !id.is_empty() && *id != parent.key.native_id)
        .ok_or("Codex did not return a new session ID. Refresh sessions before retrying.")?;
    let failure = |error: &str| {
        format!("Fork {id} was created, but its checkout could not be verified. {error}")
    };
    if response["cwd"] != destination || response["runtimeWorkspaceRoots"] != json!([destination]) {
        return Err(failure(
            "Codex reported a different working directory or workspace root.",
        ));
    }
    let saved = rpc
        .call(
            "thread/read",
            json!({"threadId": id, "includeTurns": false}),
        )
        .await
        .map_err(|error| failure(&error.to_string()))?;
    let thread = &saved["thread"];
    let session = CodexProvider::summary(source, thread.clone(), false)
        .map_err(|error| failure(&error.to_string()))?;
    if session.key.native_id != id || session.cwd.as_deref() != Some(target) {
        return Err(failure(
            "The saved session directory differs from the selected checkout.",
        ));
    }
    if thread["forkedFromId"]
        .as_str()
        .is_some_and(|id| id != parent.key.native_id)
    {
        return Err(failure("The saved session has a different parent."));
    }
    rpc.close().await;
    Ok(session)
}

/// Prepare an interactive session without creating or modifying stored records.
pub fn prepare_new(
    binary: &std::path::Path,
    source: &crate::config::SourceConfig,
    cwd: &std::path::Path,
) -> Result<LaunchCommand, ProviderError> {
    if !cwd.is_absolute() || classify_folder(Some(cwd)) != FolderStatus::Available {
        return Err(ProviderError::Unavailable(format!(
            "Cannot create a session: folder is missing, inaccessible, or not a directory: {}",
            cwd.display()
        )));
    }
    let mut args = vec![
        "--cd".into(),
        cwd.as_os_str().to_owned(),
        "--approve-for-me".into(),
        "-c".into(),
        SESSION_ID_TITLE.into(),
    ];
    attach_shared_daemon(&mut args, source);
    Ok(LaunchCommand {
        executable: binary.to_owned(),
        args,
        cwd: cwd.to_owned(),
        env: vec![("CODEX_HOME".into(), source.home.as_os_str().to_owned())],
    })
}

fn attach_shared_daemon(args: &mut Vec<std::ffi::OsString>, source: &SourceConfig) {
    if daemon_ready(&source.home) {
        args.extend(["--remote".into(), "unix://".into()]);
    }
}

fn daemon_ready(home: &Path) -> bool {
    // Codex skips implicit daemon attachment with config overrides.
    daemon_pid(home).is_some()
}

#[cfg(windows)]
pub(crate) fn daemon_pid(home: &Path) -> Option<u32> {
    let socket = home
        .join("app-server-control")
        .join("app-server-control.sock");
    let stream = uds_windows::UnixStream::connect(socket).ok()?;
    crate::platform::windows::verify_peer(&stream).ok()
}

#[cfg(unix)]
pub(crate) fn daemon_pid(home: &Path) -> Option<u32> {
    let directory = std::fs::File::open(home.join("app-server-control")).ok()?;
    let stream = UnixStream::connect(format!(
        "/proc/self/fd/{}/app-server-control.sock",
        directory.as_raw_fd()
    ))
    .ok()?;
    let mut credential = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the live stream and correctly sized output buffer remain valid.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            credential.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result != 0 || size as usize != std::mem::size_of::<libc::ucred>() {
        return None;
    }
    // SAFETY: the kernel initialized the complete credential above.
    let credential = unsafe { credential.assume_init() };
    (credential.pid > 0 && credential.uid == unsafe { libc::geteuid() })
        .then_some(credential.pid as u32)
}

pub(crate) async fn ensure_worktree_daemon(
    launch: &mut LaunchCommand,
    home: &Path,
) -> Result<(), String> {
    match crate::git::resolve_directory(&launch.cwd).await {
        Ok(directory) if directory.common_dir == directory.git_dir => return Ok(()),
        Err(error) if error.contains("not a git repository") => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Cannot identify worktree for Codex launch: {error}"
            ));
        }
        Ok(_) => {}
    }
    timeout(Duration::from_secs(10), async {
        if !daemon_ready(home) {
            let output = Command::new(&launch.executable)
                .args(["app-server", "daemon", "start"])
                .env("CODEX_HOME", home)
                .current_dir(home)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|e| format!("Cannot start local Codex daemon: {e}"))?;
            if !output.status.success() {
                return Err(format!(
                    "Local Codex daemon startup failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            while !daemon_ready(home) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Ok::<(), String>(())
    })
    .await
    .map_err(|_| {
        format!(
            "Timed out waiting for the local Codex daemon for {}",
            home.display()
        )
    })??;
    if !launch.args.iter().any(|arg| arg == "--remote") {
        launch
            .args
            .splice(0..0, ["--remote".into(), "unix://".into()]);
    }
    Ok(())
}
