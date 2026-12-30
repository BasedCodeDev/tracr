#[doc(hidden)]
pub mod activity_animation;
mod activity_input;
pub mod app;
mod completion;
pub mod config;
pub mod domain;
mod platform;
pub mod providers;
mod shared;

pub mod browser;
pub mod capture;
mod scrollbar;
#[doc(hidden)]
pub mod startup_trace;
pub mod tui;

#[cfg_attr(windows, path = "resume_windows.rs")]
pub mod resume;

pub mod state;

pub mod relocation;

pub mod path_picker;

mod clipboard;
pub mod commit_info;

pub mod relocation_profile;

pub mod family_inventory;
pub mod folder_move;

mod folder_move_ui;

pub mod error_dialog;

pub mod info_content;

pub mod worktrees;

pub mod git;

pub mod git_discovery;

pub mod git_history;

pub mod git_sessions;

pub mod git_watch;
pub mod project;
mod project_transcripts;
pub mod workspace;

pub mod git_layout;

pub mod git_render;

mod session_release_ui;
pub mod worktree_create;
pub(crate) mod worktree_discard;
mod worktree_discard_ui;

mod worktree_create_ui;

pub mod modal;

#[doc(hidden)]
pub mod dev_reload;

pub mod terminal_recovery;

pub(crate) mod working_changes;
pub mod worktree_status;

pub mod inline_terminal;

#[doc(hidden)]
pub mod terminal_host;
pub mod terminal_input;

mod terminal_selection;

pub mod search;
pub mod transcript;
pub mod worktree_report;

#[doc(hidden)]
pub mod checkout_preview;
pub mod family_child;
mod move_processes;
pub mod move_session;
pub mod move_worktree;
mod session_archive;
pub(crate) mod session_focus;
pub use session_focus::preview_focus;
pub mod session_preview;
pub mod skill;
mod subagents;

pub mod family_relink;
