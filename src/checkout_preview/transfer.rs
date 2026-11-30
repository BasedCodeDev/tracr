//! Review state that can move between two views of the same hosted session.
use super::{Recipe, settings::Scope};
use crate::domain::{RuntimeStatus, SessionKey};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReviewTransfer {
    pub terminal: u64,
    pub key: SessionKey,
    pub turn: Option<String>,
    pub(crate) step: ReviewStep,
    pub(super) scroll: u16,
    pub(super) notes: ReviewNotes,
    pub(super) runtime: Option<(RuntimeStatus, bool)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum ReviewNotes {
    Loading,
    Ready(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ReviewStep {
    Revision,
    Preparing,
    Confirm(Recipe, Position),
    Edit(EditorDraft),
    Failure(String, Position),
    Running,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Position {
    pub(super) focus: usize,
    pub(super) scroll: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EditorDraft {
    pub(super) command: String,
    pub(super) caret: usize,
    pub(super) scope: Scope,
    pub(super) focus: usize,
    pub(super) clear: bool,
    pub(super) settings_version: u64,
}
