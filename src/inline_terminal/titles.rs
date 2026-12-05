//! Conversation labels for terminals launched with Codex's session-ID title.
use crate::{
    browser::Browser,
    domain::{LaunchCommand, ProviderId, SessionKey},
    providers::codex::{Rpc, SESSION_ID_TITLE, is_thread_id, is_thread_id_prefix},
    terminal_host::path_codec,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{task::JoinHandle, time::timeout};

const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub(crate) struct Source {
    #[serde(with = "path_codec")]
    binary: PathBuf,
    #[serde(with = "path_codec")]
    home: PathBuf,
}

impl Source {
    pub(super) fn from_launch(command: &LaunchCommand) -> Option<Self> {
        if !command
            .args
            .windows(2)
            .any(|args| args[0] == "-c" && args[1] == SESSION_ID_TITLE)
        {
            return None;
        }
        let (_, home) = command.env.iter().rfind(|(key, _)| key == "CODEX_HOME")?;
        Some(Self {
            binary: command.executable.clone(),
            home: home.into(),
        })
    }

    pub(super) fn thread(&self, terminal_title: &str) -> Option<Thread> {
        // Codex 0.171 emits the first 29 UUID characters followed by "...".
        let prefix = terminal_title.strip_suffix("...").unwrap_or(terminal_title);
        let valid = is_thread_id(terminal_title)
            || ((29..36).contains(&prefix.len())
                && prefix.len() < terminal_title.len()
                && is_thread_id_prefix(prefix));
        valid.then(|| {
            let provider = ProviderId("codex".into());
            Thread {
                source: self.clone(),
                prefix: SessionKey {
                    source_id: crate::config::source_id(&provider, &self.home),
                    provider,
                    native_id: prefix.into(),
                },
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub(crate) struct Thread {
    source: Source,
    prefix: SessionKey,
}

impl Thread {
    pub(super) fn exact_key(&self) -> Option<&SessionKey> {
        is_thread_id(&self.prefix.native_id).then_some(&self.prefix)
    }

    pub(super) fn matches_title(&self, title: &str) -> bool {
        let shortened = title.strip_suffix("...");
        shortened.is_some() == (self.prefix.native_id.len() < 36)
            && self.prefix.native_id == shortened.unwrap_or(title)
    }

    pub(crate) fn matches_key(&self, key: &SessionKey) -> bool {
        key.provider == self.prefix.provider
            && key.source_id == self.prefix.source_id
            && key.native_id.starts_with(&self.prefix.native_id)
    }
}

pub(crate) fn untitled(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    format!("Untitled · {}", name.to_string_lossy())
}

type Connections = BTreeMap<Source, Rpc>;
type Titles = BTreeMap<Thread, Context>;
type Requests = BTreeMap<Source, Vec<(Thread, Option<SessionKey>)>>;

pub(super) struct Context {
    pub(super) key: SessionKey,
    pub(super) title: Option<String>,
}

#[derive(Default)]
pub(super) struct Controller {
    titles: Titles,
    connections: Connections,
    reading: Option<JoinHandle<(Connections, Titles)>>,
    next_poll: Option<Instant>,
}

impl Controller {
    pub(super) fn context(&self, thread: &Thread) -> Option<&Context> {
        self.titles.get(thread)
    }

    pub(super) async fn tick(
        &mut self,
        browser: &Browser,
        threads: impl Iterator<Item = &Thread>,
    ) -> bool {
        let mut active = BTreeMap::new();
        for thread in threads {
            let key = match thread.exact_key() {
                Some(exact) => Some(exact),
                None => match unique(
                    browser
                        .keys_with_prefix(&thread.prefix)
                        .filter(|key| is_thread_id(&key.native_id)),
                ) {
                    Ok(key) => key,
                    Err(()) => continue,
                },
            };
            active.insert(thread, key);
        }
        let previous_count = self.titles.len();
        self.titles.retain(|thread, context| {
            active
                .get(thread)
                .is_some_and(|key| key.is_none_or(|key| *key == context.key))
        });
        let mut changed = previous_count != self.titles.len();
        if active.is_empty() {
            self.stop();
            return changed;
        }

        if self.reading.as_ref().is_some_and(JoinHandle::is_finished) {
            if let Ok((connections, titles)) = self.reading.take().unwrap().await {
                self.connections = connections;
                for (thread, context) in titles {
                    if active
                        .get(&thread)
                        .is_some_and(|key| key.is_none_or(|key| *key == context.key))
                        && browser.live_context_title(&context.key).is_none()
                    {
                        changed |=
                            self.update_context(&thread, &context.key, context.title.as_deref());
                    }
                }
            }
            self.next_poll = Some(Instant::now() + POLL_INTERVAL);
        }

        let should_poll =
            self.reading.is_none() && self.next_poll.is_none_or(|next| Instant::now() >= next);
        let mut requests = Requests::new();
        for (thread, known_key) in active {
            let key = known_key
                .or_else(|| self.context(thread).map(|context| &context.key))
                .cloned();
            let live_title = key.as_ref().and_then(|key| browser.live_context_title(key));
            if let Some(key) = &key {
                changed |= self.update_context(thread, key, live_title);
            }
            if live_title.is_none() && should_poll {
                requests
                    .entry(thread.source.clone())
                    .or_default()
                    .push((thread.clone(), key));
            }
        }
        if should_poll {
            self.connections
                .retain(|source, _| requests.contains_key(source));
        }
        if !requests.is_empty() {
            self.reading = Some(tokio::spawn(read_titles(
                std::mem::take(&mut self.connections),
                requests,
            )));
        }
        changed
    }

    fn update_context(&mut self, thread: &Thread, key: &SessionKey, title: Option<&str>) -> bool {
        if self.titles.get(thread).is_some_and(|context| {
            context.key == *key && title.is_none_or(|title| context.title.as_deref() == Some(title))
        }) {
            return false;
        }
        self.titles.insert(
            thread.clone(),
            Context {
                key: key.clone(),
                title: title.map(str::to_owned),
            },
        );
        true
    }

    fn stop(&mut self) {
        if let Some(task) = self.reading.take() {
            task.abort();
        }
        self.connections.clear();
        self.next_poll = None;
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stop();
    }
}

fn unique<T: Eq>(matches: impl IntoIterator<Item = T>) -> Result<Option<T>, ()> {
    let mut matches = matches.into_iter();
    let first = matches.next();
    if matches.any(|candidate| Some(&candidate) != first.as_ref()) {
        return Err(());
    }
    Ok(first)
}

async fn read_titles(mut connections: Connections, requests: Requests) -> (Connections, Titles) {
    let mut titles = BTreeMap::new();
    'source: for (source, threads) in requests {
        let mut rpc = match connections.remove(&source) {
            Some(rpc) => rpc,
            None => match timeout(
                Duration::from_secs(3),
                Rpc::start(&source.binary, &source.home),
            )
            .await
            {
                Ok(Ok(rpc)) => rpc,
                _ => continue,
            },
        };
        let recent = if threads.iter().any(|(_, key)| key.is_none()) {
            match rpc.recent_thread_ids().await {
                Ok(ids) => ids,
                Err(_) => continue,
            }
        } else {
            Vec::new()
        };
        for (thread, key) in threads {
            let key = key.or_else(|| {
                let prefix = &thread.prefix.native_id;
                let id = unique(recent.iter().filter(|id| id.starts_with(prefix))).ok()??;
                let mut key = thread.prefix.clone();
                key.native_id.clone_from(id);
                Some(key)
            });
            let Some(key) = key else { continue };
            match rpc.thread_title(&key.native_id).await {
                Ok(Some(title)) => {
                    titles.insert(
                        thread,
                        Context {
                            key,
                            title: Some(title),
                        },
                    );
                }
                Ok(None) => {}
                // A broken transport may have a partial reply. Reconnect on the next poll.
                Err(_) => continue 'source,
            }
        }
        connections.insert(source, rpc);
    }
    (connections, titles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortened_titles_require_a_unique_full_id() {
        let source = Source {
            binary: "/usr/bin/codex".into(),
            home: "/codex-home".into(),
        };
        let first = "01a20206-cc1c-7902-b7de-d47231234567";
        let second = "01a20206-cc1c-7902-b7de-d47231234568";
        let title = "01a20206-cc1c-7902-b7de-d4723...";
        let thread = source.thread(title).unwrap();
        let prefix = &thread.prefix.native_id;
        assert!(thread.matches_title(title));
        assert!(!thread.matches_title(prefix));
        assert!(thread.exact_key().is_none());
        assert!(source.thread(prefix).is_none());
        assert!(source.thread(first).unwrap().exact_key().is_some());
        assert_eq!(
            unique(
                [first, first]
                    .into_iter()
                    .filter(|id| id.starts_with(prefix))
            ),
            Ok(Some(first)),
        );
        assert_eq!(
            unique(
                [first, second]
                    .into_iter()
                    .filter(|id| id.starts_with(prefix))
            ),
            Err(()),
        );
    }
}
