//! Portable, readable conversation history stored in an agent project.

use crate::providers::ProviderError;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

const VERSION: u32 = 1;
const HEADER: &str = "<!-- tracr-transcript ";
const ENTRY: &str = "<!-- tracr-message ";
const COMMENT_END: &str = " -->\n";
const TITLE: &str = "# Agent conversation\n\n";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MessageKey {
    pub turn_id: String,
    pub item_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Speaker {
    User,
    Assistant,
    Plan,
}

impl Speaker {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "User",
            Self::Assistant => "Assistant",
            Self::Plan => "Plan",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptEntry {
    pub key: MessageKey,
    pub speaker: Speaker,
    pub text: String,
}

/// A native history turn, including empty active turns needed to establish a capture boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleHistoryTurn {
    pub id: String,
    pub settled: bool,
    pub entries: Vec<TranscriptEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transcript {
    pub id: String,
    pub source_commit: Option<String>,
    pub working_directory: PathBuf,
    pub parent_id: Option<String>,
    pub entries: Vec<TranscriptEntry>,
}

#[derive(Deserialize)]
struct Header {
    version: u32,
    id: String,
    source_commit: Option<String>,
    working_directory: PathBuf,
    parent_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct EntryHeader {
    key: MessageKey,
    speaker: Speaker,
    bytes: usize,
}

fn validate_header(version: u32, id: &str, working_directory: &Path) -> Result<(), String> {
    if version != VERSION {
        return Err(format!("Unsupported transcript format version {version}"));
    }
    if id.is_empty() {
        return Err("Transcript ID is empty".into());
    }
    if working_directory
        .components()
        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err("Transcript working directory must be relative to its repository".into());
    }
    Ok(())
}

fn append_comment(
    output: &mut String,
    prefix: &str,
    metadata: &impl Serialize,
) -> Result<(), String> {
    let json = serde_json::to_string(metadata).map_err(|error| error.to_string())?;
    output.push_str(prefix);
    // Prevent user-controlled metadata from terminating an HTML comment.
    output.push_str(&json.replace('<', "\\u003c").replace('>', "\\u003e"));
    output.push_str(COMMENT_END);
    Ok(())
}

fn read_comment<'a, T: DeserializeOwned>(
    input: &'a str,
    prefix: &str,
) -> Result<(T, &'a str), String> {
    let body = input
        .strip_prefix(prefix)
        .ok_or_else(|| format!("Missing transcript metadata prefix {prefix:?}"))?;
    let (json, rest) = body
        .split_once('\n')
        .ok_or("Incomplete transcript metadata")?;
    let json = json
        .strip_suffix(COMMENT_END.trim_end_matches('\n'))
        .ok_or("Invalid transcript metadata boundary")?;
    let metadata = serde_json::from_str(json).map_err(|error| error.to_string())?;
    Ok((metadata, rest))
}

impl Transcript {
    pub fn render(&self) -> Result<String, String> {
        validate_header(VERSION, &self.id, &self.working_directory)?;
        let directory = self
            .working_directory
            .to_str()
            .ok_or("Transcript working directory is not UTF-8")?;
        let mut markdown = String::new();
        append_comment(
            &mut markdown,
            HEADER,
            &json!({
                "version": VERSION,
                "id": self.id,
                "source_commit": self.source_commit,
                "working_directory": directory,
                "parent_id": self.parent_id,
            }),
        )?;
        markdown.push('\n');
        markdown.push_str(TITLE);
        let mut keys = BTreeSet::new();
        for entry in &self.entries {
            if !keys.insert(&entry.key) {
                return Err("Duplicate transcript message identity".into());
            }
            append_comment(
                &mut markdown,
                ENTRY,
                &EntryHeader {
                    key: entry.key.clone(),
                    speaker: entry.speaker,
                    bytes: entry.text.len(),
                },
            )?;
            markdown.push_str("\n## ");
            markdown.push_str(entry.speaker.label());
            markdown.push_str("\n\n");
            markdown.push_str(&entry.text);
            markdown.push_str("\n\n");
        }
        Ok(markdown)
    }

    pub fn parse(markdown: &str) -> Result<Self, String> {
        let (header, rest): (Header, _) = read_comment(markdown, HEADER)?;
        validate_header(header.version, &header.id, &header.working_directory)?;
        let mut remaining = rest
            .strip_prefix('\n')
            .and_then(|rest| rest.strip_prefix(TITLE))
            .ok_or("Missing transcript heading")?;
        let mut entries = Vec::new();
        let mut keys = BTreeSet::new();
        while !remaining.is_empty() {
            let (entry, rest): (EntryHeader, _) = read_comment(remaining, ENTRY)?;
            let body = rest
                .strip_prefix("\n## ")
                .and_then(|rest| rest.strip_prefix(entry.speaker.label()))
                .and_then(|rest| rest.strip_prefix("\n\n"))
                .ok_or("Missing transcript message heading")?;
            // Byte lengths distinguish actual framing from delimiter-looking message text.
            let (text, rest) = body
                .split_at_checked(entry.bytes)
                .ok_or("Invalid transcript message length")?;
            remaining = rest
                .strip_prefix("\n\n")
                .ok_or("Missing transcript message boundary")?;
            if !keys.insert(entry.key.clone()) {
                return Err("Duplicate transcript message identity".into());
            }
            entries.push(TranscriptEntry {
                key: entry.key,
                speaker: entry.speaker,
                text: text.to_owned(),
            });
        }
        Ok(Self {
            id: header.id,
            source_commit: header.source_commit,
            working_directory: header.working_directory,
            parent_id: header.parent_id,
            entries,
        })
    }

    pub fn extend(&mut self, entries: impl IntoIterator<Item = TranscriptEntry>) -> usize {
        let before = self.entries.len();
        let mut keys: BTreeSet<_> = self.entries.iter().map(|entry| entry.key.clone()).collect();
        self.entries.extend(
            entries
                .into_iter()
                .filter(|entry| keys.insert(entry.key.clone())),
        );
        self.entries.len() - before
    }
}

pub(crate) fn visible_turns(value: &Value) -> Result<Vec<VisibleHistoryTurn>, ProviderError> {
    let turns = value
        .as_array()
        .ok_or_else(|| ProviderError::InvalidData("Missing history turns".into()))?;
    let mut history = Vec::with_capacity(turns.len());
    for turn in turns {
        let turn_id = turn["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ProviderError::InvalidData("Missing history turn ID".into()))?;
        let mut entries = Vec::new();
        let items = turn["items"]
            .as_array()
            .ok_or_else(|| ProviderError::InvalidData("Missing turn items".into()))?;
        for item in items {
            let (speaker, text) = match item["type"].as_str() {
                Some("userMessage") => {
                    let parts = item["content"].as_array().ok_or_else(|| {
                        ProviderError::InvalidData("Missing user message content".into())
                    })?;
                    let text = parts
                        .iter()
                        .filter(|part| part["type"] == "text")
                        .map(|part| {
                            part["text"].as_str().ok_or_else(|| {
                                ProviderError::InvalidData("Missing user message text".into())
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?
                        .join("\n");
                    (Speaker::User, text)
                }
                Some("agentMessage" | "plan") => {
                    let text = item["text"].as_str().ok_or_else(|| {
                        ProviderError::InvalidData("Missing assistant message text".into())
                    })?;
                    let speaker = if item["type"] == "plan" {
                        Speaker::Plan
                    } else {
                        Speaker::Assistant
                    };
                    (speaker, text.to_owned())
                }
                _ => continue,
            };
            if text.is_empty() {
                continue;
            }
            let item_id = item["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    ProviderError::InvalidData("Missing visible history item ID".into())
                })?;
            entries.push(TranscriptEntry {
                key: MessageKey {
                    turn_id: turn_id.into(),
                    item_id: item_id.into(),
                },
                speaker,
                text,
            });
        }
        history.push(VisibleHistoryTurn {
            id: turn_id.into(),
            settled: matches!(
                turn["status"].as_str(),
                Some("completed" | "interrupted" | "failed")
            ),
            entries,
        });
    }
    Ok(history)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser::Provider,
        config::SourceConfig,
        domain::{ProviderId, SessionKey, SourceId},
        providers::codex::CodexProvider,
    };

    fn transcript() -> Transcript {
        Transcript {
            id: "transcript-1".into(),
            source_commit: Some("123abcdef".into()),
            working_directory: PathBuf::from("examples/é-->"),
            parent_id: Some("previous".into()),
            entries: vec![],
        }
    }

    fn entry(turn_id: &str, item_id: &str, speaker: Speaker, text: &str) -> TranscriptEntry {
        TranscriptEntry {
            key: MessageKey {
                turn_id: turn_id.into(),
                item_id: item_id.into(),
            },
            speaker,
            text: text.into(),
        }
    }

    #[test]
    fn markdown_transcript_round_trips_metadata_and_literal_text() {
        let mut source = transcript();
        let literal =
            "  ü\r\n\n## Assistant\n\n<!-- tracr-message {} -->\n\n```rust\nx();\n```\n\n ";
        assert_eq!(
            source.extend([
                entry("one", "same", Speaker::User, literal),
                entry("two", "same", Speaker::Plan, "# Deliberate Markdown"),
                entry("one", "same", Speaker::User, literal),
            ]),
            2
        );
        let markdown = source.render().unwrap();
        assert!(markdown.contains(literal));
        let mut loaded = Transcript::parse(&markdown).unwrap();
        assert_eq!(loaded, source);
        assert_eq!(loaded.extend(source.entries), 0);
        assert!(Transcript::parse(&markdown[..markdown.len() - 1]).is_err());
        assert!(Transcript::parse(&markdown.replace("\"version\":1", "\"version\":2")).is_err());
        assert!(Transcript::parse(&markdown.replace("examples/", "../")).is_err());
        assert!(Transcript::parse(&markdown.replace("\"bytes\":", "\"bytes\":999999")).is_err());
    }

    #[tokio::test]
    async fn visible_history_keeps_native_order_in_paginated_and_legacy_modes() {
        let turns = json!([
            {
                "id": "first", "status": "completed",
                "items": [
                    {"id": "u", "type": "userMessage", "content": [
                        {"type":"text","text":"  hello  "},
                        {"type":"image","url":"private-attachment"}
                    ]},
                    {"id": "a1", "type": "agentMessage", "phase": "commentary", "text": " working "},
                    {"id": "cmd", "type": "commandExecution", "text": "private-tool-output"},
                    {"id": "p", "type": "plan", "text": " plan "},
                    {"id": "a2", "type": "agentMessage", "phase": "final_answer", "text": " finished\n"},
                ]
            },
            {
                "id": "second", "status": "inProgress",
                "items": [{"id":"draft", "type":"agentMessage", "text": "incomplete"}]
            },
            {"id": "third", "status": "inProgress", "items": []}
        ]);
        let expected = [
            VisibleHistoryTurn {
                id: "first".into(),
                settled: true,
                entries: vec![
                    entry("first", "u", Speaker::User, "  hello  "),
                    entry("first", "a1", Speaker::Assistant, " working "),
                    entry("first", "p", Speaker::Plan, " plan "),
                    entry("first", "a2", Speaker::Assistant, " finished\n"),
                ],
            },
            VisibleHistoryTurn {
                id: "second".into(),
                settled: false,
                entries: vec![entry("second", "draft", Speaker::Assistant, "incomplete")],
            },
            VisibleHistoryTurn {
                id: "third".into(),
                settled: false,
                entries: vec![],
            },
        ];
        let binary =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/app-server/fake.py");
        for legacy_history in [false, true] {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(
                home.path().join("fake.json"),
                json!({"visible_turns":turns, "legacy_history":legacy_history}).to_string(),
            )
            .unwrap();
            let source = SourceConfig {
                id: SourceId("transcript-test".into()),
                home: home.path().into(),
            };
            let key = SessionKey {
                provider: ProviderId("codex".into()),
                source_id: source.id.clone(),
                native_id: "transcript-session".into(),
            };
            let provider = Provider::Codex(Box::new(
                CodexProvider::connect(&binary, source).await.unwrap(),
            ));
            assert_eq!(provider.visible_history(&key).await.unwrap(), expected);
            if let Provider::Codex(provider) = provider {
                provider.close().await;
            }
        }
    }
}
