//! Source-local evidence for submitted human input, refreshed off the UI thread.
use crate::{
    browser::{Browser, SourceSpec},
    config::SourceConfig,
    domain::{SessionKey, SourceId},
};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, BufRead, BufReader},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

type Times = BTreeMap<SessionKey, i64>;

#[derive(Default)]
struct History {
    stamp: Option<(u64, u64, SystemTime)>,
    times: BTreeMap<String, i64>,
}

impl History {
    fn refresh(&mut self, home: &Path) -> io::Result<()> {
        let file = File::open(home.join("history.jsonl"))?;
        let metadata = file.metadata()?;
        let stamp = (metadata.ino(), metadata.len(), metadata.modified()?);
        if self.stamp == Some(stamp) {
            return Ok(());
        }
        #[derive(Deserialize)]
        struct Submission<'a> {
            session_id: String,
            ts: i64,
            #[serde(borrow)]
            text: &'a serde_json::value::RawValue,
        }
        let mut times = BTreeMap::<String, i64>::new();
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? > 0 {
            if let Ok(entry) = serde_json::from_slice::<Submission>(&line)
                && entry.ts >= 0
                && entry.text.get().starts_with('"')
            {
                let last = times.entry(entry.session_id).or_default();
                *last = (*last).max(entry.ts);
            }
            line.clear();
        }
        self.times = times;
        self.stamp = Some(stamp);
        Ok(())
    }
}

fn source_times(
    config: &SourceConfig,
    keys: &[SessionKey],
    history: &mut History,
    times: &mut Times,
) {
    let history_available = history.refresh(&config.home).is_ok();
    // The client submission ID distinguishes sent input from subagent instructions and
    // other synthetic user-role messages. The indexed thread predicate bounds the read.
    let database = Connection::open_with_flags(
        config.home.join("thread_history_1.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok();
    let mut statement = database.as_ref().and_then(|db| {
        db.prepare(
            "SELECT MAX(created_at_ms) / 1000 FROM thread_items
         WHERE thread_id = ?1 AND item_type = 'userMessage' AND created_at_ms >= 0
           AND json_valid(item_json) AND json_extract(item_json, '$.type') = 'userMessage'
           AND json_type(item_json, '$.clientId') = 'text'
           AND length(trim(json_extract(item_json, '$.clientId'))) > 0",
        )
        .ok()
    });
    for key in keys {
        let cli = history_available
            .then(|| history.times.get(&key.native_id).copied())
            .flatten();
        let client: Option<i64> = statement.as_mut().and_then(|query| {
            query
                .query_row([&key.native_id], |row| row.get(0))
                .ok()
                .flatten()
        });
        if let Some(last) = cli.max(client) {
            times.insert(key.clone(), last);
        }
    }
}

#[derive(Default)]
struct Reader {
    histories: BTreeMap<SourceId, History>,
}

impl Reader {
    fn read(&mut self, sources: Vec<(SourceConfig, Vec<SessionKey>)>) -> Times {
        let mut times = Times::new();
        for (config, keys) in sources {
            let history = self.histories.entry(config.id.clone()).or_default();
            source_times(&config, &keys, history, &mut times);
        }
        times
    }
}

fn panel_sources(browser: &Browser) -> Vec<(SourceConfig, Vec<SessionKey>)> {
    let mut keys = BTreeSet::new();
    for (mut session, _) in browser.open_sessions() {
        while keys.insert(session.key.clone()) {
            let Some(parent) = session
                .parent_key()
                .and_then(|key| browser.saved_session(&key))
            else {
                break;
            };
            session = parent;
        }
    }
    browser
        .specs
        .iter()
        .filter_map(|spec| {
            let SourceSpec::Codex { source, .. } = spec else {
                return None;
            };
            let sessions: Vec<_> = keys
                .iter()
                .filter(|key| key.provider.0 == "codex" && key.source_id == source.id)
                .cloned()
                .collect();
            (!sessions.is_empty()).then(|| (source.clone(), sessions))
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct Monitor {
    reader: Reader,
    task: Option<tokio::task::JoinHandle<(Reader, u64, Times)>>,
    last_poll: Option<Instant>,
}

impl Monitor {
    pub(crate) async fn poll(&mut self, browser: &mut Browser, open: bool) -> bool {
        let mut changed = false;
        if self.task.as_ref().is_some_and(|task| task.is_finished())
            && let Ok((reader, generation, times)) = self.task.take().unwrap().await
        {
            self.reader = reader;
            if generation == browser.generation && times != browser.input_times {
                browser.input_times = times;
                browser.invalidate_views();
                changed = true;
            }
        }
        if !open {
            self.last_poll = None;
        } else if self.task.is_none()
            && self
                .last_poll
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(2))
        {
            self.last_poll = Some(Instant::now());
            let sources = panel_sources(browser);
            let mut reader = std::mem::take(&mut self.reader);
            let generation = browser.generation;
            self.task = Some(tokio::task::spawn_blocking(move || {
                let times = reader.read(sources);
                (reader, generation, times)
            }));
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ProviderId;

    fn key(config: &SourceConfig, id: &str) -> SessionKey {
        SessionKey {
            source_id: config.id.clone(),
            provider: ProviderId("codex".into()),
            native_id: id.into(),
        }
    }

    #[test]
    fn submitted_input_is_source_local_and_refreshes() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let config = |id: &str, path: &Path| SourceConfig {
            id: SourceId(id.into()),
            home: path.into(),
        };
        let a = config("a", first.path());
        let b = config("b", second.path());
        let a_key = key(&a, "shared");
        let b_key = key(&b, "shared");
        let missing = key(&a, "absent");
        let synthetic = key(&a, "synthetic");
        let requests = || {
            vec![
                (
                    a.clone(),
                    vec![a_key.clone(), missing.clone(), synthetic.clone()],
                ),
                (b.clone(), vec![b_key.clone()]),
            ]
        };
        let path = first.path().join("history.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"session_id\":\"shared\",\"ts\":10,\"text\":\"first\"}\n",
                "bad json\n",
                "{\"session_id\":\"shared\",\"ts\":20,\"text\":\"follow-up\"}\n",
                "{\"session_id\":\"shared\",\"ts\":999,\"text\":null}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            second.path().join("history.jsonl"),
            r#"{"session_id":"shared","ts":30,"text":"different source"}"#,
        )
        .unwrap();
        let database = first.path().join("thread_history_1.sqlite");
        let db = Connection::open(&database).unwrap();
        db.execute_batch("CREATE TABLE thread_items(thread_id TEXT, item_type TEXT, created_at_ms INTEGER, item_json TEXT)").unwrap();
        let insert = |id: &str, kind: &str, ms: i64, item: serde_json::Value| {
            db.execute(
                "INSERT INTO thread_items VALUES(?1,?2,?3,?4)",
                rusqlite::params![id, kind, ms, item.to_string()],
            )
            .unwrap();
        };
        for id in ["shared", "synthetic"] {
            insert(
                id,
                "userMessage",
                99000,
                serde_json::json!({"type":"userMessage","clientId":null,"content":[{"type":"text","text":"delegated"}]}),
            );
            insert(
                id,
                "agentMessage",
                999000,
                serde_json::json!({"type":"agentMessage","text":"output"}),
            );
        }
        let mut reader = Reader::default();
        let expected = |a_time| Times::from([(a_key.clone(), a_time), (b_key.clone(), 30)]);
        assert_eq!(reader.read(requests()), expected(20));
        insert(
            "shared",
            "userMessage",
            40800,
            serde_json::json!({"type":"userMessage","clientId":"f27c2491-ecfc-457f-9b0e-69bec9f3c13a","content":[{"type":"text","text":"sent"}]}),
        );
        assert_eq!(reader.read(requests()), expected(40));
        std::fs::write(
            &path,
            r#"{"session_id":"shared","ts":50,"text":"latest follow-up"}"#,
        )
        .unwrap();
        assert_eq!(reader.read(requests()), expected(50));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(reader.read(requests()), expected(40));
        drop(db);
        std::fs::remove_file(database).unwrap();
        assert_eq!(reader.read(requests()), Times::from([(b_key, 30)]));
    }

    #[tokio::test]
    async fn panel_polls_hosted_sessions_and_discards_an_obsolete_snapshot() {
        use crate::browser::HostedSession;
        let home = tempfile::tempdir().unwrap();
        let source = SourceConfig {
            id: SourceId("a".into()),
            home: home.path().into(),
        };
        let session = key(&source, "live");
        let mut browser = Browser::new(vec![SourceSpec::Codex {
            binary: "codex".into(),
            source,
        }]);
        browser.set_hosted_sessions(BTreeMap::from([(
            session.clone(),
            HostedSession {
                folder: home.path().into(),
                title: "Hosted".into(),
                status: None,
            },
        )]));
        std::fs::write(
            home.path().join("history.jsonl"),
            r#"{"session_id":"live","ts":60,"text":"sent"}"#,
        )
        .unwrap();
        let mut monitor = Monitor::default();
        assert!(!monitor.poll(&mut browser, false).await);
        assert!(monitor.task.is_none());
        monitor.poll(&mut browser, true).await;
        browser.begin_refresh();
        while !monitor.task.as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(!monitor.poll(&mut browser, false).await);
        assert_eq!(browser.last_user_input(&session), None);
        monitor.poll(&mut browser, true).await;
        while !monitor.task.as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(monitor.poll(&mut browser, true).await);
        assert_eq!(browser.last_user_input(&session), Some(60));
    }
}
