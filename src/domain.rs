use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};

macro_rules! identifier {
    ($name:ident) => {
        #[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[serde(transparent)]
        pub struct $name(pub String);
    };
}
identifier!(ProviderId);
identifier!(SourceId);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionKey {
    pub provider: ProviderId,
    pub source_id: SourceId,
    pub native_id: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct GitMetadata {
    pub branch: Option<String>,
    pub origin_url: Option<String>,
    pub commit: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SessionSummary {
    pub key: SessionKey,
    pub title: String,
    pub cwd: Option<PathBuf>,
    /// Unix seconds, matching the provider's recorded timestamps.
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub can_accept_direct_input: Option<bool>,
    pub source_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_to_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<Subagent>,
    pub git: Option<GitMetadata>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Subagent {
    pub parent_id: Option<String>,
    pub task: Option<String>,
    pub nickname: Option<String>,
}

impl SessionSummary {
    pub(crate) fn context_title(&self) -> Option<&str> {
        // Codex falls back to a shortened ID when it has neither a name nor a prompt preview.
        (!self.title.trim().is_empty()
            && self.title != "Untitled session"
            && !self.title.chars().eq(self.key.native_id.chars().take(12)))
        .then_some(self.title.as_str())
    }

    // Side chats share the display tree but have different lifecycle rules from agents.
    pub(crate) fn display_parent_key(&self) -> Option<SessionKey> {
        match &self.attached_to_thread_id {
            Some(id) => Some(SessionKey {
                native_id: id.clone(),
                ..self.key.clone()
            }),
            None => self.parent_key(),
        }
    }

    pub(crate) fn parent_key(&self) -> Option<SessionKey> {
        let native_id = self.subagent.as_ref()?.parent_id.as_ref()?;
        Some(SessionKey {
            native_id: native_id.clone(),
            ..self.key.clone()
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FolderStatus {
    Available,
    Unlinked,
    Inaccessible { reason: String },
    Unknown,
}

/// Do not infer deletion from permission failures or an unusable path.
pub fn classify_folder(path: Option<&Path>) -> FolderStatus {
    let Some(path) = path.filter(|p| p.is_absolute()) else {
        return FolderStatus::Unknown;
    };
    match std::fs::read_dir(path) {
        Ok(_) => FolderStatus::Available,
        Err(error) => classify_folder_error(error),
    }
}

pub fn classify_folder_error(error: io::Error) -> FolderStatus {
    if error.kind() == io::ErrorKind::NotFound {
        FolderStatus::Unlinked
    } else {
        FolderStatus::Inaccessible {
            reason: error.to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Capability {
    Supported,
    Unsupported { reason: String },
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub list: Capability,
    pub read: Capability,
    pub resume: Capability,
    pub relocation: Capability,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_classification_distinguishes_missing_and_permission_errors() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(classify_folder(Some(temp.path())), FolderStatus::Available);
        assert_eq!(
            classify_folder(Some(&temp.path().join("absent"))),
            FolderStatus::Unlinked
        );
        assert_eq!(classify_folder(None), FolderStatus::Unknown);
        assert_eq!(
            classify_folder(Some(Path::new("relative"))),
            FolderStatus::Unknown
        );
        assert!(matches!(
            classify_folder_error(io::Error::from(io::ErrorKind::PermissionDenied)),
            FolderStatus::Inaccessible { .. }
        ));
        let file = temp.path().join("file");
        std::fs::write(&file, "text").unwrap();
        assert!(matches!(
            classify_folder(Some(&file)),
            FolderStatus::Inaccessible { .. }
        ));
    }
}

/// A prepared launch. Paths and arguments are passed directly, never through a shell.
#[derive(Clone, Debug)]
pub struct LaunchCommand {
    pub executable: PathBuf,
    pub args: Vec<std::ffi::OsString>,
    pub cwd: PathBuf,
    pub env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

#[derive(Clone, Debug)]
pub struct ResumeCommand {
    pub launch: LaunchCommand,
    pub session: SessionSummary,
}
impl std::ops::Deref for ResumeCommand {
    type Target = LaunchCommand;
    fn deref(&self) -> &Self::Target {
        &self.launch
    }
}

pub fn resume_blocker(session: &SessionSummary) -> Option<&'static str> {
    if session.archived {
        Some("Unarchive this session in Codex before resuming.")
    } else if session.can_accept_direct_input == Some(false) {
        Some("Codex reports that this session cannot accept direct input.")
    } else {
        None
    }
}

/// Ephemeral provider runtime state, deliberately separate from session history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RuntimeStatus {
    #[default]
    Unknown,
    Idle,
    Unloaded,
    Running,
    Waiting {
        approval: bool,
        input: bool,
    },
    Error,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DisplayStatus {
    pub runtime: RuntimeStatus,
    pub finished: bool,
    pub reviewing: bool,
}

impl DisplayStatus {
    pub fn label(self) -> Option<&'static str> {
        if self.reviewing {
            Some("Reviewing")
        } else if self.finished {
            Some("Finished")
        } else {
            self.runtime.label()
        }
    }

    pub(crate) fn open_priority(self) -> u8 {
        match self.runtime {
            RuntimeStatus::Waiting { .. } => 0,
            RuntimeStatus::Error => 1,
            _ if self.reviewing => 2,
            _ if self.finished => 3,
            RuntimeStatus::Running => 4,
            RuntimeStatus::Idle => 5,
            _ => 6,
        }
    }
}

impl RuntimeStatus {
    pub(crate) fn compact_label(self) -> &'static str {
        match self {
            Self::Waiting {
                approval: true,
                input: false,
            } => "Approval",
            Self::Waiting {
                approval: false,
                input: true,
            } => "Input",
            Self::Waiting { .. } => "Waiting",
            _ => self.label().unwrap_or_default(),
        }
    }

    pub fn from_codex(status: Option<&serde_json::Value>) -> Self {
        use serde_json::Value;
        match status.and_then(|s| s.get("type")).and_then(Value::as_str) {
            Some("idle") => Self::Idle,
            Some("notLoaded") => Self::Unloaded,
            Some("systemError") => Self::Error,
            Some("active") => {
                let Some(flags) = status
                    .and_then(|s| s.get("activeFlags"))
                    .and_then(Value::as_array)
                else {
                    return Self::Unknown;
                };
                let approval = flags
                    .iter()
                    .any(|f| f.as_str() == Some("waitingOnApproval"));
                let input = flags
                    .iter()
                    .any(|f| f.as_str() == Some("waitingOnUserInput"));
                if approval || input {
                    Self::Waiting { approval, input }
                } else if flags.is_empty() {
                    Self::Running
                } else {
                    Self::Unknown
                }
            }
            _ => Self::Unknown,
        }
    }
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Unknown => Some("Status unknown"),
            Self::Idle => Some("Idle"),
            Self::Unloaded => Some("Unloaded"),
            Self::Error => Some("Error"),
            Self::Running => Some("Running"),
            Self::Waiting {
                approval: true,
                input: true,
            } => Some("Waiting for approval/input"),
            Self::Waiting { approval: true, .. } => Some("Waiting for approval"),
            Self::Waiting { input: true, .. } => Some("Waiting for input"),
            Self::Waiting { .. } => Some("Waiting"),
        }
    }
}
