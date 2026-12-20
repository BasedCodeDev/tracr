//! Map configured keystrokes onto the existing context-sensitive handlers.
use super::*;
use crate::checkout_preview::settings::Snapshot;
use std::{collections::BTreeMap, path::PathBuf, sync::LazyLock};

type Scope = u64;
const FOLDER: Scope = 1;
const CHILD: Scope = 2;
const SESS: Scope = 4;
const GIT: Scope = 8;
const DETAILS: Scope = 16;
const OPEN: Scope = 32;
const SEARCH: Scope = 64;
const COMMIT: Scope = 128;
const INFO: Scope = 256;
const PICK: Scope = 512;
const SELECTED_TEXT: Scope = 1 << 23;
const CODING: Scope = 1024 | SELECTED_TEXT;
const OTHER: Scope = 2048;
const REPORT: Scope = 4096;
const HELP: Scope = 8192;
const SETUP: Scope = 1 << 15;
const REVIEW: Scope = 1 << 16;
const DISCARD: Scope = 1 << 17;
const RELEASE: Scope = 1 << 18;
const RECOVERY: Scope = 1 << 19;
const MOVE_RECOVERY: Scope = 1 << 20;
const WORKTREE_PICK: Scope = 1 << 21;
const PATH_LIST: Scope = 1 << 24;
const PATH_INPUT: Scope = 1 << 25;
const PATH_PICKER: Scope = PATH_LIST | PATH_INPUT;
const FOLDERS: Scope = FOLDER | CHILD;
const BROWSE: Scope = FOLDERS | SESS | GIT | DETAILS;
const ALL: Scope = !0;
const PICKER_KEY: &str = "Ctrl+Shift+`";
#[cfg(test)]
const LEGACY_PICKER_KEY: &str = "Alt+Shift+`";
const SESSIONS_TOGGLE: &str = "sessions.toggle";

fn scope(browser: &Browser, view: &View) -> Scope {
    match view.checkout_modal() {
        Some(Modal::CheckoutSetup) => return SETUP,
        Some(Modal::CheckoutReview) => return REVIEW,
        _ => {}
    }
    match view.workflow_modal() {
        Some(Modal::OpenSessions(_)) => OPEN,
        Some(Modal::Search) => SEARCH,
        Some(Modal::CommitInfo(_)) => COMMIT,
        Some(Modal::SessionInfo(_) | Modal::WorkingChanges(_)) => INFO,
        Some(Modal::Error(_)) => REPORT,
        Some(Modal::Help) => HELP,
        Some(Modal::WorktreePicker(_)) => WORKTREE_PICK,
        Some(Modal::ChooseFolder(m)) => {
            if m.picker.focus == 1 {
                PATH_LIST
            } else {
                PATH_INPUT
            }
        }
        Some(Modal::Harness(_)) => PICK,
        Some(Modal::Discard(_)) => DISCARD,
        Some(Modal::SessionRelease(_)) => RELEASE,
        Some(Modal::TerminalRecovery(_)) => RECOVERY,
        Some(Modal::FolderMove(m)) if m.plan.is_none() && !m.busy && m.picker.is_some() => {
            if m.picker.as_ref().is_some_and(|p| p.focus == 1) {
                PATH_LIST
            } else {
                PATH_INPUT
            }
        }
        Some(Modal::Relink(m)) if m.preview.is_none() && !m.busy && m.picker.is_some() => {
            if m.picker.as_ref().is_some_and(|p| p.focus == 1) {
                PATH_LIST
            } else {
                PATH_INPUT
            }
        }
        Some(Modal::FolderMove(m)) if m.recovery => MOVE_RECOVERY,
        Some(Modal::Relink(m)) if m.recovery && m.preview.is_some() => MOVE_RECOVERY,
        Some(_) => OTHER,
        None if view.checkout_preview.has_dialog() => SETUP,
        None if view.review_captures_input() => REVIEW,
        None if view.terminal_focused() && view.terminals.borrow().active.is_some() => {
            if view.terminals.borrow().active_selection().is_some() {
                SELECTED_TEXT
            } else {
                CODING & !SELECTED_TEXT
            }
        }
        None if view.git_details_focused => DETAILS,
        None => match view.context() {
            0 if view.folder_child(browser).is_some() => CHILD,
            0 => FOLDER,
            1 => SESS,
            _ => GIT,
        },
    }
}

struct Binding {
    id: &'static str,
    group: &'static str,
    label: &'static str,
    scope: Scope,
    defaults: Vec<String>,
    target: KeyEvent,
}

fn catalog() -> Vec<Binding> {
    let mut rows = vec![];
    let mut add = |group, scope, id, label, keys: &str| {
        let defaults: Vec<String> = keys.split('|').map(str::to_owned).collect();
        let target = parse(&defaults[0]).expect("valid built-in shortcut");
        rows.push(Binding {
            id,
            group,
            label,
            scope,
            defaults,
            target,
        });
    };
    for (id, label, keys) in [
        (
            "workspace.open",
            "Projects mode",
            "Alt+1|Ctrl+Shift+1|Alt+Shift+1",
        ),
        (
            "workspace.sessions",
            "Sessions mode",
            "Alt+2|Ctrl+Shift+2|Alt+Shift+2",
        ),
        (
            "workspace.git",
            "Git mode",
            "Alt+3|Ctrl+Shift+3|Alt+Shift+3",
        ),
    ] {
        add("Global", BROWSE | CODING | OPEN, id, label, keys);
    }
    add(
        "Global",
        BROWSE | CODING,
        "session.background",
        "Open Search results",
        "Ctrl+b",
    );
    add("Global", ALL, "preview.open", "Open checkout preview", "F5");
    add(
        "Coding",
        CODING,
        "preview.setup",
        "Configure checkout preview",
        "Shift+F5",
    );
    add(
        "Coding",
        SELECTED_TEXT,
        "terminal.copy",
        "Copy selected terminal text",
        "Alt+c|Ctrl+Shift+c",
    );
    add(
        "Browsing",
        BROWSE | OPEN,
        "actions.open",
        "Help / actions",
        "?",
    );
    add("Browsing", BROWSE, "app.quit", "Quit tracr", "q|Ctrl+c");
    add(
        "Browsing",
        BROWSE,
        "sessions.refresh",
        "Refresh sessions",
        "r",
    );
    add(
        "Browsing",
        BROWSE,
        "panel.next",
        "Focus next control",
        "Tab",
    );
    add(
        "Browsing",
        BROWSE,
        "panel.previous",
        "Focus previous control",
        "Shift+Tab",
    );
    add(
        "Browsing",
        FOLDERS | SESS,
        "search.open",
        "Search sessions",
        "/",
    );
    add(
        "Browsing",
        FOLDERS | SESS,
        "archives.toggle",
        "Show or hide archived sessions",
        "a",
    );
    add(
        "Browsing",
        FOLDERS | SESS,
        "relocation.recover",
        "Inspect/recover relocation",
        "u",
    );
    add(
        "Browsing",
        FOLDERS | SESS,
        "session.create",
        "Create new session",
        "n",
    );
    add(
        "Browsing",
        CHILD | SESS | OPEN,
        "session.info",
        "Session information",
        "i",
    );
    add(
        "Browsing",
        CHILD | SESS | GIT | OPEN,
        "session.stop",
        "Stop session",
        "Delete|x|Shift+u",
    );
    add(
        "Browsing",
        FOLDERS | GIT,
        "worktree.create",
        "Create worktree",
        "w",
    );
    add(
        "Projects",
        FOLDER,
        "worktree.info",
        "Worktree information",
        "i",
    );
    add(
        "Projects",
        FOLDER,
        "worktree.discard",
        "Discard worktree…",
        "Delete",
    );
    add(
        "Projects",
        FOLDER,
        "folder.stop",
        "Stop sessions…",
        "Shift+u",
    );
    add("Projects", FOLDERS, "folder.move", "Move folder", "m");
    add(
        "Projects",
        FOLDERS,
        "folder.focus",
        "Zoom into or out of selected folder",
        "z",
    );
    add(
        "Projects",
        FOLDERS,
        "folder.left",
        "Collapse folder / select parent",
        "Left|h",
    );
    add("Projects", FOLDER, "folder.expand", "Expand folder", "l");
    add(
        "Projects",
        FOLDERS,
        "folder.right",
        "Expand folder / focus Sessions",
        "Right",
    );
    add(
        "Projects",
        FOLDERS,
        "folder.enter",
        "Open workspace",
        "Enter",
    );
    add(
        "Projects",
        FOLDERS,
        "folder.collapse",
        "Collapse or expand Projects pane",
        "b",
    );
    add(
        "Projects",
        FOLDERS | SESS,
        "discard.recover",
        "Review unfinished discard",
        "Shift+d",
    );
    add("Sessions", SESS, "session.resume", "Open session", "Enter");
    add("Sessions", SESS | GIT, "session.move", "Move session", "m");
    add(
        "Sessions",
        CHILD | SESS | GIT,
        "session.fork-worktree",
        "Fork into worktree",
        "Shift+f",
    );
    add(
        "Sessions",
        SESS,
        "session.archive",
        "Archive session",
        "Shift+a",
    );
    add(
        "Sessions",
        SESS,
        "session.delete",
        "Delete session…",
        "Shift+Delete",
    );
    add("Sessions", SESS, "sessions.drawer", "Focus drawer", "Left");
    add(
        "Git",
        GIT,
        "git.info",
        "Show information for selection",
        "i",
    );
    add(
        "Git",
        GIT,
        "git.open",
        "Select worktree folder / open session",
        "Enter",
    );
    add(
        "Git",
        GIT,
        "git.previous-merge",
        "Previous merge or unmerged branch",
        "Ctrl+Up",
    );
    add(
        "Git",
        GIT,
        "git.next-merge",
        "Next merge commit",
        "Ctrl+Down",
    );
    add("Git", GIT, "git.follow", "Follow selected worktree", "f");
    add(
        "Git",
        GIT,
        "git.collapse",
        "Collapse or expand Git history",
        "b",
    );
    add("Git", GIT, "git.left", "Scroll left", "Left|h");
    add("Git", GIT, "git.right", "Scroll right", "l");
    add(
        "Git",
        GIT,
        "git.details",
        "Focus session or commit details",
        "Right",
    );
    add(
        "Git",
        DETAILS,
        "details.return",
        "Focus Git history",
        "Backspace|i",
    );
    add(
        "Navigation",
        BROWSE,
        "panel.back",
        "Hide workspace mode",
        "Esc",
    );
    add(
        "Navigation",
        BROWSE,
        "panel.up",
        "Focus previous vertical panel or row",
        "Alt+Up",
    );
    add(
        "Navigation",
        BROWSE,
        "panel.down",
        "Focus next vertical panel or row",
        "Alt+Down",
    );
    add(
        "Navigation",
        BROWSE,
        "panel.left",
        "Focus left panel",
        "Alt+Left",
    );
    add(
        "Navigation",
        BROWSE,
        "panel.right",
        "Focus right panel",
        "Alt+Right",
    );
    add(
        "Navigation",
        FOLDERS | SESS | GIT | OPEN,
        "list.up",
        "Previous item / scroll up",
        "Up|k",
    );
    add(
        "Navigation",
        FOLDERS | SESS | GIT | OPEN,
        "list.down",
        "Next item / scroll down",
        "Down|j",
    );
    for (id, label, key) in [
        ("list.page-up", "Previous page", "PageUp"),
        ("list.page-down", "Next page", "PageDown"),
        ("list.first", "First item", "Home"),
        ("list.last", "Last item", "End"),
    ] {
        add(
            "Navigation",
            BROWSE
                | PICK
                | WORKTREE_PICK
                | OPEN
                | SEARCH
                | INFO
                | COMMIT
                | REPORT
                | HELP
                | RELEASE
                | DISCARD
                | PATH_LIST,
            id,
            label,
            key,
        );
    }
    add(
        "Projects",
        FOLDERS,
        "folders.previous-session-folder",
        "Previous folder with open sessions",
        "Ctrl+Up",
    );
    add(
        "Projects",
        FOLDERS,
        "folders.next-session-folder",
        "Next folder with open sessions",
        "Ctrl+Down",
    );
    add(
        "Activity panel",
        OPEN,
        "open.section",
        "Switch between projects and session history",
        "Tab|Shift+Tab",
    );
    add(
        "Activity panel",
        OPEN,
        "open.previous-folder",
        "Previous folder",
        "Ctrl+Up",
    );
    add(
        "Activity panel",
        OPEN,
        "open.next-folder",
        "Next folder",
        "Ctrl+Down",
    );
    add(
        "Activity panel",
        OPEN,
        "open.close",
        "Close Activity panel",
        "Esc",
    );
    add(
        "Activity panel",
        OPEN,
        "open.select",
        "Open selected session",
        "Enter",
    );
    add(
        "Search",
        SEARCH,
        "search.deep",
        "Toggle deep search",
        "Ctrl+d",
    );
    add(
        "Dialogs",
        DETAILS | COMMIT | INFO | REPORT | RELEASE,
        "report.copy",
        "Copy details",
        "c",
    );
    add(
        "Dialogs",
        DETAILS | COMMIT,
        "commit.hash",
        "Copy commit hash",
        "y",
    );
    add(
        "Dialogs",
        DETAILS | COMMIT,
        "commit.previous",
        "Previous details tab",
        "Left",
    );
    add(
        "Dialogs",
        DETAILS | COMMIT,
        "commit.next",
        "Next details tab",
        "Right",
    );
    for (id, key, label) in [
        ("commit.tab1", "1", "First details tab"),
        ("commit.tab2", "2", "Second details tab"),
        ("commit.tab3", "3", "Third details tab"),
    ] {
        add("Dialogs", DETAILS | COMMIT, id, label, key);
    }
    add(
        "Dialogs",
        DETAILS | COMMIT,
        "details.up",
        "Scroll details up",
        "Up|k",
    );
    add(
        "Dialogs",
        DETAILS | COMMIT,
        "details.down",
        "Scroll details down",
        "Down|j",
    );
    add(
        "Sessions",
        SESS,
        "sessions.back",
        "Select Folders",
        "Backspace",
    );
    add(
        "Dialogs",
        SETUP,
        "preview.reload",
        "Reload checkout preview settings",
        "Ctrl+r",
    );
    add(
        "Dialogs",
        SETUP,
        "preview.clear",
        "Clear checkout preview override",
        "Ctrl+d",
    );
    add(
        "Dialogs",
        DISCARD,
        "discard.copy",
        "Copy discard report",
        "c",
    );
    add(
        "Dialogs",
        MOVE_RECOVERY,
        "move.recover",
        "Recover move",
        "u",
    );
    add(
        "Dialogs",
        INFO | COMMIT,
        "info.close",
        "Close information",
        "Esc|i",
    );
    add(
        "Dialogs",
        REPORT
            | RELEASE
            | RECOVERY
            | PICK
            | WORKTREE_PICK
            | SEARCH
            | DISCARD
            | OTHER
            | HELP
            | SETUP
            | PATH_PICKER
            | MOVE_RECOVERY,
        "dialog.cancel",
        "Close or cancel",
        "Esc",
    );
    add(
        "Dialogs",
        REPORT | INFO | RELEASE | RECOVERY | PICK | SEARCH | HELP | REVIEW | PATH_PICKER,
        "dialog.up",
        "Previous item / scroll up",
        "Up",
    );
    add(
        "Dialogs",
        REPORT | INFO | RELEASE | RECOVERY | PICK | SEARCH | HELP | REVIEW | PATH_PICKER,
        "dialog.down",
        "Next item / scroll down",
        "Down",
    );
    add(
        "Worktrees",
        WORKTREE_PICK,
        "pick.up",
        "Previous worktree",
        "Up|k",
    );
    add(
        "Worktrees",
        WORKTREE_PICK,
        "pick.down",
        "Next worktree",
        "Down|j",
    );
    add(
        "Dialogs",
        RECOVERY | REVIEW | SETUP | PATH_INPUT,
        "dialog.page-up",
        "Previous page",
        "PageUp",
    );
    add(
        "Dialogs",
        RECOVERY | REVIEW | SETUP | PATH_INPUT,
        "dialog.page-down",
        "Next page",
        "PageDown",
    );
    add("Actions", HELP, "actions.close", "Close Actions", "?");
    add(
        "Destination picker",
        PATH_LIST,
        "destination.folders",
        "Collapse or select folders",
        "Left",
    );
    add(
        "Destination picker",
        PATH_LIST,
        "destination.worktrees",
        "Expand or select worktrees",
        "Right",
    );
    // A configured workspace toggle still dispatches its original internal key.
    rows.push(Binding {
        id: "drawer.toggle",
        group: "Global",
        label: "Toggle Workspace menu",
        scope: ALL,
        defaults: vec![],
        target: parse("Alt+`").unwrap(),
    });
    rows.push(Binding {
        id: SESSIONS_TOGGLE,
        group: "Global",
        label: "Open Activity mode",
        scope: BROWSE | CODING | OPEN,
        defaults: ["Alt+`", PICKER_KEY, "Alt+Shift+`"]
            .map(str::to_owned)
            .into(),
        target: parse(PICKER_KEY).unwrap(),
    });
    // Keep existing browse-only overrides usable without a shipped shortcut.
    rows.push(Binding {
        id: "sessions.open",
        group: "Browsing",
        label: "Activity panel",
        scope: BROWSE,
        defaults: vec![],
        target: parse(PICKER_KEY).unwrap(),
    });
    rows.sort_by_key(|r| (r.group != "Global", r.group));
    rows
}

static ROWS: LazyLock<Vec<Binding>> = LazyLock::new(catalog);
type Overrides = BTreeMap<String, Vec<String>>;

fn parse(s: &str) -> Option<KeyEvent> {
    let mut rest = s;
    let mut mods = KeyModifiers::NONE;
    while let Some((prefix, tail)) = rest.split_once('+') {
        if prefix.is_empty() {
            break;
        }
        mods |= match prefix.to_ascii_lowercase().as_str() {
            "ctrl" => KeyModifiers::CONTROL,
            "shift" => KeyModifiers::SHIFT,
            "alt" => KeyModifiers::ALT,
            "super" => KeyModifiers::SUPER,
            "hyper" => KeyModifiers::HYPER,
            "meta" => KeyModifiers::META,
            _ => return None,
        };
        rest = tail;
    }
    let code = match rest.to_ascii_lowercase().as_str() {
        "esc" => KeyCode::Esc,
        "enter" => KeyCode::Enter,
        "tab" if mods.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
        "tab" => KeyCode::Tab,
        "space" => KeyCode::Char(' '),
        "backspace" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        "insert" => KeyCode::Insert,
        "up" | "↑" => KeyCode::Up,
        "down" | "↓" => KeyCode::Down,
        "left" | "←" => KeyCode::Left,
        "right" | "→" => KeyCode::Right,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        f if f.starts_with('f') && f.len() > 1 => KeyCode::F(f[1..].parse().ok()?),
        _ if rest.chars().count() == 1 => {
            let mut c = rest.chars().next()?;
            if mods.contains(KeyModifiers::SHIFT) {
                c = c.to_ascii_uppercase();
            } else if !mods.is_empty() {
                c = c.to_ascii_lowercase();
            }
            KeyCode::Char(c)
        }
        _ => return None,
    };
    Some(KeyEvent::new(code, mods))
}

pub(super) fn sessions_toggle_key(key: KeyEvent) -> bool {
    let key = super::workspace_keyboard::normalize_mode_key(key, None);
    key.code == KeyCode::Char('`')
        && (key.modifiers == KeyModifiers::ALT | KeyModifiers::SHIFT
            || key.modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT)
}

fn name(key: KeyEvent) -> Option<String> {
    let key = super::workspace_keyboard::normalize_mode_key(key, None);
    let mut mods = key.modifiers;
    let base = match key.code {
        KeyCode::Char(' ') => "Space".into(),
        KeyCode::Char(c) if c.is_ascii_alphabetic() => {
            if c.is_ascii_uppercase() {
                mods.insert(KeyModifiers::SHIFT);
            }
            c.to_ascii_lowercase().to_string()
        }
        KeyCode::Char(c) if !c.is_control() => {
            if c.is_ascii_punctuation() && c != '`' {
                mods.remove(KeyModifiers::SHIFT);
            }
            c.to_string()
        }
        KeyCode::BackTab => {
            mods.insert(KeyModifiers::SHIFT);
            "Tab".into()
        }
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Backspace
        | KeyCode::Enter
        | KeyCode::Left
        | KeyCode::Right
        | KeyCode::Up
        | KeyCode::Down
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::PageUp
        | KeyCode::PageDown
        | KeyCode::Tab
        | KeyCode::Delete
        | KeyCode::Insert
        | KeyCode::Esc => format!("{:?}", key.code),
        _ => return None,
    };
    let mut label = String::new();
    for (flag, prefix) in [
        (KeyModifiers::CONTROL, "Ctrl+"),
        (KeyModifiers::ALT, "Alt+"),
        (KeyModifiers::SHIFT, "Shift+"),
        (KeyModifiers::SUPER, "Super+"),
        (KeyModifiers::META, "Meta+"),
        (KeyModifiers::HYPER, "Hyper+"),
    ] {
        if mods.contains(flag) {
            label.push_str(prefix);
        }
    }
    label.push_str(&base);
    Some(label)
}

#[derive(Default)]
pub struct Bindings {
    path: Option<PathBuf>,
    overrides: Overrides,
}
impl Bindings {
    fn read(doc: &toml_edit::DocumentMut) -> Result<Overrides, String> {
        let mut out = Overrides::new();
        if let Some(item) = doc.get("keybindings") {
            for (id, value) in item
                .as_table_like()
                .ok_or("Expected [keybindings] table")?
                .iter()
            {
                if matches!(
                    id,
                    "attention.next"
                        | "attention.done"
                        | "attention.queue"
                        | "git.local-zoom"
                        | "git.return"
                        | "workspace.history"
                ) {
                    continue;
                }
                if !ROWS.iter().any(|r| r.id == id) {
                    return Err(format!("Unknown shortcut action {id}"));
                }
                let mut keys = Vec::new();
                for v in value
                    .as_array()
                    .ok_or_else(|| format!("{id}: expected a list of keys"))?
                    .iter()
                {
                    let key = v
                        .as_str()
                        .and_then(parse)
                        .and_then(name)
                        .ok_or_else(|| format!("{id}: invalid shortcut {v}"))?;
                    if keys.contains(&key) {
                        return Err(format!("{id}: duplicate {key}"));
                    }
                    keys.push(key);
                }
                out.insert(id.into(), keys);
            }
        }
        for (i, row) in ROWS.iter().enumerate() {
            for other in &ROWS[..i] {
                if row.scope & other.scope != 0
                    && let Some(key) = effective(&out, row).iter().find(|key| {
                        effective(&out, other).contains(key)
                            && !mode_default_yields(&out, row, other, key)
                            && !mode_default_yields(&out, other, row, key)
                    })
                {
                    return Err(format!("{} and {} both use {key}", row.id, other.id));
                }
            }
        }
        Ok(out)
    }
    pub(super) fn load(path: PathBuf) -> Result<Self, String> {
        let snapshot = Snapshot::read(path.clone()).map_err(|e| e.to_string())?;
        Ok(Self {
            overrides: Self::read(&snapshot.document()?)?,
            path: Some(path),
        })
    }
    pub(crate) fn defaults_at(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            ..Self::default()
        }
    }
    pub(crate) fn from_config(path: PathBuf, text: &str) -> Result<Self, String> {
        let doc = text
            .parse()
            .map_err(|e: toml_edit::TomlError| e.to_string())?;
        Ok(Self {
            overrides: Self::read(&doc)?,
            path: Some(path),
        })
    }
    fn save(&mut self, new: Overrides) -> Result<(), String> {
        let snap = Snapshot::read(
            self.path
                .clone()
                .ok_or("Repair your Tracr config before saving shortcuts.")?,
        )
        .map_err(|e| e.to_string())?;
        let mut doc = snap.document()?;
        let disk = Self::read(&doc)?;
        for row in ROWS.iter() {
            if new.get(row.id) == self.overrides.get(row.id) {
                continue;
            }
            if disk.get(row.id) != self.overrides.get(row.id) {
                return Err(format!(
                    "{} changed on disk. Reopen Tracr to reload.",
                    row.label
                ));
            }
            if let Some(keys) = new.get(row.id) {
                let array: toml_edit::Array = keys.iter().map(String::as_str).collect();
                let slot = &mut doc["keybindings"][row.id];
                let mut value = toml_edit::Value::Array(array);
                if let Some(old) = slot.as_value() {
                    *value.decor_mut() = old.decor().clone();
                }
                *slot = toml_edit::Item::Value(value);
            } else if let Some(table) = doc
                .get_mut("keybindings")
                .and_then(|i| i.as_table_like_mut())
            {
                table.remove(row.id);
            }
        }
        let updated = Self::read(&doc)?;
        snap.write(doc)?;
        self.overrides = updated;
        Ok(())
    }
    pub(super) fn translate(
        &self,
        browser: &Browser,
        view: &View,
        key: KeyEvent,
    ) -> Option<KeyEvent> {
        if let KeyCode::Char(c) = key.code
            && !c.is_control()
            && (key.modifiers - KeyModifiers::SHIFT).is_empty()
            && (matches!(view.search_control, 0 | 4) || c == '?')
            && view.workspace_search_input()
        {
            return Some(key);
        }
        if self.overrides.is_empty() {
            return Some(view.default_workspace_key(key));
        }
        let Some(label) = name(key) else {
            return Some(key);
        };
        let scope = scope(browser, view);
        let mut released = false;
        for row in ROWS.iter().filter(|r| r.scope & scope != 0) {
            if let Some(keys) = self.overrides.get(row.id) {
                if keys.contains(&label) {
                    return Some(KeyEvent {
                        kind: key.kind,
                        state: key.state,
                        ..row.target
                    });
                }
                released |= row.defaults.contains(&label);
            }
        }
        (!released).then(|| view.default_workspace_key(key))
    }
    pub(super) fn hint(&self, id: &str, fallback: &str) -> String {
        self.overrides
            .get(id)
            .map(|k| k.join(" / "))
            .unwrap_or_else(|| fallback.into())
    }
    fn sessions_toggle_hint(&self, context: Scope) -> String {
        let row = ROWS.iter().find(|row| row.id == SESSIONS_TOGGLE).unwrap();
        effective(&self.overrides, row)
            .iter()
            .filter(|key| {
                !ROWS.iter().any(|other| {
                    other.scope & context != 0
                        && mode_default_yields(&self.overrides, row, other, key)
                })
            })
            .cloned()
            .collect::<Vec<_>>()
            .join(" / ")
    }
    pub(super) fn open_sessions_menu_hint(&self, browser: &Browser, view: &View) -> String {
        let browse = self.hint("sessions.open", "");
        let toggle = self.sessions_toggle_hint(scope_for_menu(browser, view));
        join_shortcuts(browse, toggle)
    }
    pub(super) fn open_sessions_close_hint(&self) -> String {
        self.hint("open.close", "Esc")
    }
    // Static footer copy contains a mixture of prose and individual key names.
    // Expand only complete key tokens which have an override in this context.
    pub(super) fn footer(&self, browser: &Browser, view: &View, text: &str) -> String {
        self.footer_in(scope(browser, view), text)
    }
    pub(super) fn coding_footer(&self, text: &str) -> String {
        self.footer_in(CODING, text)
    }
    pub(super) fn details_footer(&self, text: &str) -> String {
        self.footer_in(DETAILS, text)
    }
    fn footer_in(&self, context: Scope, text: &str) -> String {
        if self.overrides.is_empty() {
            return text.to_owned();
        }
        let mut output = String::new();
        let mut token = String::new();
        let flush = |token: &mut String, output: &mut String| {
            if let Some(key) = parse(token).and_then(name)
                && let Some(keys) = ROWS
                    .iter()
                    .filter(|r| r.scope & context != 0 && r.defaults.contains(&key))
                    .find_map(|row| self.overrides.get(row.id))
            {
                output.push_str(keys.first().map_or("Unbound", String::as_str));
            } else {
                output.push_str(token);
            }
            token.clear();
        };
        for ch in text.chars() {
            if ch.is_whitespace() || matches!(ch, '/' | '·' | '–' | '(' | ')') {
                flush(&mut token, &mut output);
                output.push(ch);
            } else {
                token.push(ch);
            }
        }
        flush(&mut token, &mut output);
        output
    }
    pub(super) fn menu_hint(&self, browser: &Browser, view: &View, hint: &str) -> String {
        if self.overrides.is_empty() {
            return hint.into();
        }
        let context = scope_for_menu(browser, view);
        let mut names = Vec::new();
        for part in hint.split(" / ") {
            let key = parse(part).and_then(name);
            if let Some(row) = ROWS.iter().find(|r| {
                r.scope & context != 0 && key.as_ref().is_some_and(|k| r.defaults.contains(k))
            }) && let Some(keys) = self.overrides.get(row.id)
            {
                for k in keys {
                    if !names.contains(k) {
                        names.push(k.clone());
                    }
                }
            } else {
                names.push(part.into());
            }
        }
        names.join(" / ")
    }
}
pub(super) fn folder_shortcuts(hint: &str) -> String {
    hint.split(" / ")
        .filter(|part| {
            !parse(part).is_some_and(|key| {
                matches!(key.code, KeyCode::Char(c) if super::project_filter::text_char(c, false))
                    && (key.modifiers - KeyModifiers::SHIFT).is_empty()
            })
        })
        .collect::<Vec<_>>()
        .join(" / ")
}

fn scope_for_menu(browser: &Browser, v: &View) -> Scope {
    match v.context() {
        0 if v.folder_child(browser).is_some() => CHILD,
        0 => FOLDER,
        1 => SESS,
        _ if v.git_details_focused => DETAILS,
        _ => GIT,
    }
}
fn effective<'a>(map: &'a Overrides, row: &'a Binding) -> &'a Vec<String> {
    map.get(row.id).unwrap_or(&row.defaults)
}

// Existing explicit bindings take precedence over the newly shipped default.
fn mode_default_yields(map: &Overrides, mode: &Binding, other: &Binding, key: &str) -> bool {
    (mode.id == SESSIONS_TOGGLE || mode.id.starts_with("workspace."))
        && !map.contains_key(mode.id)
        && map
            .get(other.id)
            .is_some_and(|keys| keys.iter().any(|k| k == key))
}

fn join_shortcuts(first: String, second: String) -> String {
    [first, second]
        .into_iter()
        .filter(|keys| !keys.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

#[derive(Default)]
enum Screen {
    #[default]
    Browse,
    Choose(usize),
    Capture(usize, Option<usize>),
    Conflict(usize, Overrides, Vec<String>),
}

#[derive(Default)]
pub struct Editor {
    preferred_group: &'static str,
    query: String,
    selected: usize,
    screen: Screen,
    message: String,
    back_button: std::cell::Cell<Rect>,
    hits: std::cell::RefCell<Vec<(Rect, usize)>>,
    page: std::cell::Cell<usize>,
    offset: std::cell::Cell<usize>,
    pub(super) mouse_top: Option<usize>,
}
impl Editor {
    pub(super) fn open(view: &View) -> Self {
        let preferred_group = match view.context() {
            0 => "Projects",
            1 => "Sessions",
            _ => "Git",
        };
        Self {
            preferred_group,
            ..Default::default()
        }
    }
    fn filtered(&self, b: &Bindings) -> Vec<usize> {
        let query = self.query.to_lowercase();
        let mut result: Vec<_> = ROWS
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                let text = format!(
                    "{} {} {}",
                    r.group,
                    r.label,
                    effective(&b.overrides, r).join(" ")
                )
                .to_lowercase();
                query.split_whitespace().all(|term| text.contains(term))
            })
            .map(|(i, _)| i)
            .collect();
        result.sort_by_key(|i| ROWS[*i].group != self.preferred_group);
        result
    }
    fn choose(&mut self, row: usize) {
        self.screen = Screen::Choose(row);
        self.selected = 0;
        self.offset.set(0);
        self.message.clear();
    }
    fn browse(&mut self, b: &Bindings, row: usize) {
        self.screen = Screen::Browse;
        self.selected = self.filtered(b).iter().position(|&i| i == row).unwrap_or(0);
        self.offset.set(self.selected);
    }
    fn save(&mut self, b: &mut Bindings, row: usize, changes: Overrides) {
        match b.save(changes) {
            Ok(()) => {
                self.browse(b, row);
                self.message = format!("Saved {}", ROWS[row].label);
            }
            Err(err) => {
                self.choose(row);
                self.message = match &b.path {
                    Some(path) => format!("{}: {err}", path.display()),
                    None => err,
                };
            }
        }
    }
    fn propose(&mut self, b: &mut Bindings, row: usize, keys: Vec<String>) {
        let target = &ROWS[row];
        let mut changes = b.overrides.clone();
        let mut owners = vec![];
        for other in ROWS
            .iter()
            .filter(|r| r.id != target.id && r.scope & target.scope != 0)
        {
            let old = effective(&changes, other);
            if old.iter().any(|k| keys.contains(k)) {
                let kept: Vec<_> = old.iter().filter(|k| !keys.contains(k)).cloned().collect();
                owners.push(format!(
                    "{} ({}){}",
                    other.label,
                    other.group,
                    if kept.is_empty() {
                        " — becomes unbound"
                    } else {
                        ""
                    }
                ));
                changes.insert(other.id.into(), kept);
            }
        }
        if keys == target.defaults {
            changes.remove(target.id);
        } else {
            changes.insert(target.id.into(), keys);
        }
        if owners.is_empty() {
            self.save(b, row, changes);
        } else {
            self.selected = 0;
            self.offset.set(0);
            self.screen = Screen::Conflict(row, changes, owners);
        }
    }
    fn choices(keys: &[String]) -> Vec<String> {
        let mut labels = vec![];
        for (i, k) in keys.iter().enumerate() {
            let slot = if i == 0 { "primary" } else { "alternate" };
            labels.push(format!("Replace {slot}   {k}"));
            labels.push(format!("Remove {slot}    {k}"));
        }
        labels.push(
            if keys.is_empty() {
                "Set primary"
            } else {
                "Add alternate"
            }
            .into(),
        );
        labels.push("Restore defaults".into());
        labels
    }
    pub(super) fn input(&mut self, b: &mut Bindings, event: Event) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        let key = match event {
            Event::Mouse(m)
                if m.kind == MouseEventKind::Down(MouseButton::Left)
                    && self.back_button.get().contains((m.column, m.row).into()) =>
            {
                if matches!(self.screen, Screen::Browse) {
                    return true;
                }
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
            }
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let hit = self
                    .hits
                    .borrow()
                    .iter()
                    .find(|(area, _)| area.contains((m.column, m.row).into()))
                    .map(|(area, i)| (*area, *i));
                let Some((area, i)) = hit else {
                    return false;
                };
                self.selected = i;
                if matches!(self.screen, Screen::Browse)
                    && m.column < area.right().saturating_sub(9)
                {
                    return false;
                }
                if matches!(self.screen, Screen::Capture(..)) && i == 0 {
                    return self.capture(b, "Esc".into());
                }
                KeyEvent::new(
                    if matches!(self.screen, Screen::Capture(..)) {
                        KeyCode::Esc
                    } else {
                        KeyCode::Enter
                    },
                    KeyModifiers::NONE,
                )
            }
            Event::Key(k) if k.kind == KeyEventKind::Press => k,
            _ => return false,
        };
        self.mouse_top = None;
        self.message.clear();
        let backtick_back = key.code == KeyCode::Char('`')
            && key.modifiers.is_empty()
            && matches!(self.screen, Screen::Choose(_) | Screen::Conflict(..));
        if key.code == KeyCode::Esc || backtick_back {
            match self.screen {
                Screen::Browse if self.query.is_empty() => return true,
                Screen::Browse => {
                    self.query.clear();
                    self.selected = 0;
                }
                Screen::Choose(i) => self.browse(b, i),
                Screen::Conflict(i, ..) | Screen::Capture(i, ..) => self.choose(i),
            }
            return false;
        }
        if matches!(self.screen, Screen::Capture(..)) {
            if let Some(label) = name(key) {
                return self.capture(b, label);
            }
            self.message = "Press a character, navigation key, or function key.".into();
            return false;
        }
        let count = match &self.screen {
            Screen::Browse => self.filtered(b).len(),
            Screen::Choose(i) => Self::choices(effective(&b.overrides, &ROWS[*i])).len(),
            Screen::Conflict(..) => 2,
            Screen::Capture(..) => unreachable!(),
        };
        match key.code {
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => {
                self.selected = list_index(key.code, self.selected, count, self.page.get().max(1))
            }
            KeyCode::Enter => match &self.screen {
                Screen::Browse => {
                    if let Some(&i) = self.filtered(b).get(self.selected) {
                        self.choose(i);
                    }
                }
                Screen::Conflict(i, changes, _) => {
                    let i = *i;
                    if self.selected == 1 {
                        self.save(b, i, changes.clone());
                    } else {
                        self.choose(i);
                    }
                }
                Screen::Choose(i) => {
                    let i = *i;
                    let mut keys = effective(&b.overrides, &ROWS[i]).clone();
                    if self.selected == keys.len() * 2 + 1 {
                        self.propose(b, i, ROWS[i].defaults.clone());
                    } else if self.selected % 2 == 1 {
                        keys.remove(self.selected / 2);
                        self.propose(b, i, keys);
                    } else {
                        self.screen = Screen::Capture(
                            i,
                            (self.selected / 2 < keys.len()).then_some(self.selected / 2),
                        );
                    }
                }
                _ => {}
            },
            KeyCode::Backspace if matches!(self.screen, Screen::Browse) => {
                self.query.pop();
                self.selected = 0;
            }
            KeyCode::Char(c)
                if matches!(self.screen, Screen::Browse)
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.query.push(c);
                self.selected = 0;
            }
            KeyCode::Char('e') if matches!(self.screen, Screen::Choose(_)) => {
                if let Screen::Choose(i) = self.screen {
                    let len = effective(&b.overrides, &ROWS[i]).len();
                    if self.selected % 2 == 0 && self.selected <= 2 * len {
                        self.screen = Screen::Capture(
                            i,
                            (self.selected / 2 < len).then_some(self.selected / 2),
                        );
                        return self.capture(b, "Esc".into());
                    }
                }
            }
            _ => {}
        }
        false
    }
    fn capture(&mut self, b: &mut Bindings, label: String) -> bool {
        let Screen::Capture(i, index) = self.screen else {
            return false;
        };
        let mut keys = effective(&b.overrides, &ROWS[i]).clone();
        if keys.contains(&label) {
            self.choose(i);
            self.message = format!("{label} is already bound to this command.");
            return false;
        }
        if let Some(index) = index {
            keys[index] = label;
        } else {
            keys.push(label);
        }
        self.propose(b, i, keys);
        false
    }
    pub(super) fn draw(
        &self,
        frame: &mut Frame<'_>,
        b: &Bindings,
        mouse: &mut super::mouse::HitMap,
    ) {
        use ratatui::widgets::Paragraph;
        let inner = crate::modal::shell(frame, "Keyboard shortcuts", 100, 32);
        self.hits.borrow_mut().clear();
        self.back_button.set(Rect::default());
        if inner.width < 34 || inner.height < 6 {
            frame.render_widget(Paragraph::new("Enlarge terminal · Esc back"), inner);
            return;
        }
        let regions = crate::modal::regions(inner);
        let mut area = regions.body;
        let mut hits = self.hits.borrow_mut();
        let mut lines = vec![];
        let mut group_headers = BTreeMap::new();
        let header = match &self.screen {
            Screen::Browse => {
                let mut last_group = "";
                for i in self.filtered(b) {
                    let r = &ROWS[i];
                    if last_group != r.group {
                        group_headers.insert(lines.len(), r.group);
                        last_group = r.group;
                    }
                    let keys = effective(&b.overrides, r);
                    lines.push((
                        r.label.to_owned(),
                        keys.get(1..).unwrap_or_default().join(", "),
                        keys.first().cloned().unwrap_or_else(|| "Unbound".into()),
                    ));
                }
                format!("Filter   {}", self.query)
            }
            Screen::Choose(i) => {
                lines.extend(
                    Self::choices(effective(&b.overrides, &ROWS[*i]))
                        .into_iter()
                        .map(|s| (s, String::new(), String::new())),
                );
                format!("Change   {}", ROWS[*i].label)
            }
            Screen::Conflict(_, _, owners) => {
                lines.extend(
                    ["Cancel", "Move key"].map(|s| (s.into(), String::new(), String::new())),
                );
                format!("Currently assigned to {}", owners.join(", "))
            }
            Screen::Capture(i, index) => {
                let slot = if index == &Some(0) || effective(&b.overrides, &ROWS[*i]).is_empty() {
                    "primary"
                } else {
                    "alternate"
                };
                frame.render_widget(
                    Paragraph::new(format!("{}\nPress the new {slot} key", ROWS[*i].label))
                        .wrap(Wrap { trim: false }),
                    area,
                );
                let buttons = Layout::horizontal([Constraint::Length(14), Constraint::Length(10)])
                    .split(regions.actions);
                for (n, label) in ["[Use Escape]", "[Cancel]"].iter().enumerate() {
                    frame.render_widget(Paragraph::new(*label), buttons[n]);
                    hits.push((buttons[n], n));
                }
                frame.render_widget(Paragraph::new(&*self.message), regions.status);
                frame.render_widget(Paragraph::new("Esc cancels capture"), regions.hints);
                return;
            }
        };
        let title = Paragraph::new(header).wrap(Wrap { trim: false });
        let h = (title.line_count(area.width) as u16).min(area.height.saturating_sub(1));
        frame.render_widget(title, Rect { height: h, ..area });
        area.y += h;
        area.height -= h;
        let browse = matches!(self.screen, Screen::Browse);
        let cols = Layout::horizontal([
            Constraint::Fill(2),
            Constraint::Fill(1),
            Constraint::Fill(1),
            Constraint::Length(9),
        ])
        .split(area);
        if browse && area.height > 0 {
            for (col, title) in cols
                .iter()
                .zip(["Description", "Alternates", "Primary", ""])
            {
                frame.render_widget(
                    Paragraph::new(title).style(Style::default().fg(Color::Cyan)),
                    Rect { height: 1, ..*col },
                );
            }
            area.y += 1;
            area.height -= 1;
        }
        let height = |line: &(String, String, String)| -> u16 {
            if !browse {
                return 1;
            }
            [&line.0, &line.1, &line.2]
                .iter()
                .zip(cols.iter())
                .map(|(s, c)| {
                    Paragraph::new(s.as_str())
                        .wrap(Wrap { trim: false })
                        .line_count(c.width.saturating_sub(1).max(1)) as u16
                })
                .max()
                .unwrap_or(1)
                .max(1)
        };
        let mut start = self.offset.get().min(self.selected);
        let mut occupied = 0;
        for i in (start..=self.selected.min(lines.len().saturating_sub(1))).rev() {
            if let Some(line) = lines.get(i) {
                occupied += u32::from(height(line)) + u32::from(group_headers.contains_key(&i));
                if occupied > u32::from(area.height) {
                    start = (i + 1).min(self.selected);
                    break;
                }
            }
        }
        self.offset.set(start);
        let heights: Vec<_> = lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                usize::from(height(line)) + usize::from(group_headers.contains_key(&i))
            })
            .collect();
        let total = heights.iter().sum::<usize>();
        let top = self
            .mouse_top
            .map(|n| n.min(total.saturating_sub(area.height.into())))
            .unwrap_or_else(|| heights[..start.min(lines.len())].iter().sum());
        let mut logical_y = 0;
        for (i, line) in lines.iter().enumerate() {
            let bottom = logical_y + heights[i];
            if logical_y >= top + usize::from(area.height) {
                break;
            }
            if bottom <= top {
                logical_y = bottom;
                continue;
            }
            if let Some(group) = group_headers.get(&i) {
                if logical_y >= top {
                    frame.render_widget(
                        Paragraph::new(*group).style(Style::default().fg(Color::Cyan)),
                        Rect {
                            y: area.y + (logical_y - top) as u16,
                            height: 1,
                            ..area
                        },
                    );
                }
                logical_y += 1;
            }
            let y = area.y + logical_y.saturating_sub(top) as u16;
            let skip = top.saturating_sub(logical_y) as u16;
            let row = Rect {
                y,
                height: height(line).saturating_sub(skip).min(area.bottom() - y),
                ..area
            };
            logical_y = bottom;
            if row.is_empty() {
                continue;
            }
            let style = if i == self.selected {
                Style::default().fg(Color::Black).bg(Color::Cyan)
            } else {
                Style::default()
            };
            if browse {
                for (c, s) in cols.iter().zip([
                    line.0.as_str(),
                    if line.1.is_empty() { "—" } else { &line.1 },
                    &line.2,
                    "[Change]",
                ]) {
                    frame.render_widget(
                        Paragraph::new(s)
                            .style(style)
                            .wrap(Wrap { trim: false })
                            .scroll((skip, 0)),
                        Rect {
                            x: c.x,
                            width: c.width.saturating_sub(1),
                            ..row
                        },
                    );
                }
            } else {
                frame.render_widget(Paragraph::new(line.0.as_str()).style(style), row);
            }
            hits.push((row, i));
        }
        mouse.bar(
            frame,
            super::mouse::ListViewport::new(
                area,
                scrollbar::border_track(area, area),
                super::mouse::Surface::Bindings,
            ),
            total,
            usize::from(area.height),
            top,
        );
        if lines.is_empty() {
            frame.render_widget(Paragraph::new("No matching shortcuts"), area);
        }
        self.page.set(hits.len().max(1));
        frame.render_widget(
            Paragraph::new(self.message.as_str()).wrap(Wrap { trim: false }),
            regions.status,
        );
        let back = Rect {
            width: 8,
            ..regions.actions
        };
        self.back_button.set(back);
        frame.render_widget(
            Paragraph::new(if browse { "[Close]" } else { "[Back]" }),
            back,
        );
        let hint = match self.screen {
            Screen::Browse => "↑↓ select · Enter change · Type to filter · Esc close",
            Screen::Choose(_) => "Enter select · E assign Escape · Esc back",
            _ => "Enter select · Esc cancel",
        };
        frame.render_widget(Paragraph::new(hint), regions.hints);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn index(id: &str) -> usize {
        ROWS.iter().position(|r| r.id == id).unwrap()
    }
    #[test]
    fn retired_bindings_do_not_invalidate_other_overrides() {
        let bindings = Bindings::from_config(
            PathBuf::from("tracr.toml"),
            r#"
[keybindings]
"attention.next" = ["F12"]
"attention.done" = ["F7"]
"attention.queue" = ["Shift+F5"]
"git.local-zoom" = ["z"]
"git.return" = ["Backspace"]
"session.background" = ["F12"]
"#,
        )
        .unwrap();
        assert_eq!(
            bindings.overrides,
            Overrides::from([("session.background".into(), vec!["F12".into()])])
        );
    }

    #[test]
    fn two_instances_preserve_unrelated_edits_and_detect_stale_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tracr/config.toml");
        let mut first = Bindings::load(path.clone()).unwrap();
        let mut second = Bindings::load(path.clone()).unwrap();
        let changes = Overrides::from([("drawer.toggle".into(), vec!["Ctrl+Space".into()])]);
        first.save(changes.clone()).unwrap();
        second
            .save(Overrides::from([(
                "session.stop".into(),
                vec!["Delete".into(), "x".into(), "Shift+u".into(), "F9".into()],
            )]))
            .unwrap();
        assert_eq!(second.overrides["drawer.toggle"], ["Ctrl+Space"]);
        let mut stale = Bindings::load(path.clone()).unwrap();
        first.save(Overrides::new()).unwrap();
        let mut next = stale.overrides.clone();
        next.insert("drawer.toggle".into(), vec!["F10".into()]);
        assert!(stale.save(next).is_err());
        assert_eq!(stale.overrides["drawer.toggle"], ["Ctrl+Space"]);
        assert_eq!(Bindings::load(path).unwrap().overrides.len(), 1);
    }
    #[test]
    fn moving_an_alias_requires_confirmation_and_persists_both_actions() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = Bindings::load(dir.path().join("config.toml")).unwrap();
        let mut editor = Editor::default();
        let drawer = index("drawer.toggle");
        editor.propose(&mut b, drawer, vec!["x".into()]);
        assert!(matches!(editor.screen, Screen::Conflict(..)));
        editor.input(&mut b, Event::Key(parse("Enter").unwrap()));
        assert!(b.overrides.is_empty());
        editor.propose(&mut b, drawer, vec!["x".into()]);
        editor.input(&mut b, Event::Key(parse("Down").unwrap()));
        editor.input(&mut b, Event::Key(parse("Enter").unwrap()));
        let reloaded = Bindings::load(b.path.clone().unwrap()).unwrap();
        assert_eq!(reloaded.overrides["session.stop"], ["Delete", "Shift+u"]);
        assert_eq!(reloaded.overrides["drawer.toggle"], ["x"]);
    }
    #[test]
    fn default_keys_round_trip_and_have_no_overlapping_owners() {
        Bindings::read(&toml_edit::DocumentMut::new()).unwrap();
        for row in ROWS.iter() {
            for key in &row.defaults {
                assert_eq!(name(parse(key).unwrap()).as_ref(), Some(key));
            }
        }
        assert_eq!(name(parse("Ctrl+B").unwrap()).unwrap(), "Ctrl+b");
    }

    #[test]
    fn picker_defaults_respect_origin_and_foreground_dialogs() {
        let mut browser = Browser::new(vec![]);
        let shortcuts = [
            (
                KeyEvent::new(KeyCode::Char('~'), KeyModifiers::ALT),
                LEGACY_PICKER_KEY,
            ),
            (parse(LEGACY_PICKER_KEY).unwrap(), LEGACY_PICKER_KEY),
            (
                KeyEvent::new(
                    KeyCode::Char('~'),
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                ),
                PICKER_KEY,
            ),
            (parse(PICKER_KEY).unwrap(), PICKER_KEY),
        ];
        for (shortcut, label) in shortcuts {
            assert_eq!(name(shortcut).as_deref(), Some(label));
            for tab in [None, Some(0), Some(1), Some(2)] {
                let mut view = View::default();
                super::seed_workspace(&browser, &mut view);
                view.terminals.get_mut().active = Some(1);
                if let Some(tab) = tab {
                    view.show_workspace_tab(tab);
                }

                let old_keys = ["g", "o", "Shift+o", "Alt+g"];
                for key in old_keys {
                    handle_key(&mut browser, &mut view, parse(key).unwrap());
                    assert!(view.open_sessions.is_none());
                }
                for close in [KeyCode::Esc.into(), KeyCode::Char('`').into()] {
                    handle_key(&mut browser, &mut view, shortcut);
                    assert!(view.open_sessions.is_some());
                    for key in old_keys {
                        handle_key(&mut browser, &mut view, parse(key).unwrap());
                        assert!(view.open_sessions.is_some());
                    }
                    handle_key(&mut browser, &mut view, close);
                    assert!(view.open_sessions.is_none());
                    assert!(!view.drawer_open);
                    assert_eq!(view.terminals.borrow().active, Some(1));
                }
                view.help = true;
                handle_key(&mut browser, &mut view, shortcut);
                assert!(view.help && view.open_sessions.is_none());
            }
        }
    }

    #[test]
    fn mode_shortcut_remaps_respect_existing_bindings_and_released_defaults() {
        let mut browser = Browser::new(vec![]);
        let mut view = View::default();
        view.terminals.get_mut().active = Some(7);
        view.bindings = Bindings::from_config(
            "config.toml".into(),
            r#"[keybindings]
"workspace.sessions" = ["Alt+g"]
"drawer.toggle" = ["Ctrl+Shift+1"]
"#,
        )
        .unwrap();
        let original = parse("Ctrl+Shift+2").unwrap();
        assert_eq!(view.bindings.translate(&browser, &view, original), None);
        handle_key(&mut browser, &mut view, original);
        assert!(view.terminal_focused());
        handle_key(&mut browser, &mut view, parse("Alt+g").unwrap());
        assert!(view.drawer_open && view.context() == 0);
        assert_eq!(view.message.as_deref(), Some("Open a workspace first."));

        super::seed_workspace(&browser, &mut view);
        handle_key(&mut browser, &mut view, parse("Alt+g").unwrap());
        assert!(view.drawer_open && view.context() == 1);
        handle_key(&mut browser, &mut view, parse("Ctrl+Shift+1").unwrap());
        assert!(view.terminal_focused());
    }

    #[tokio::test]
    async fn open_sessions_shortcut_respects_event_kind_and_existing_bindings() {
        let (mut browser, _) = crate::git_sessions::tests::fixture().await;
        let mut view = View::default();
        super::seed_workspace(&browser, &mut view);
        let shortcut = parse(PICKER_KEY).unwrap();
        handle_key(&mut browser, &mut view, shortcut);
        assert!(view.open_sessions.is_some());
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            handle_key(&mut browser, &mut view, KeyEvent { kind, ..shortcut });
            assert!(view.open_sessions.is_some());
        }
        handle_key(&mut browser, &mut view, shortcut);
        assert!(view.open_sessions.is_some());
        handle_key(&mut browser, &mut view, KeyCode::Esc.into());
        assert!(view.open_sessions.is_none());
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            handle_key(&mut browser, &mut view, KeyEvent { kind, ..shortcut });
            assert!(view.open_sessions.is_none());
        }

        assert!(view.chooser_open());
        view.select_workspace_mode(&mut browser, 1);
        handle_key(&mut browser, &mut view, KeyCode::Tab.into());
        view.bindings = Bindings::from_config(
            "config.toml".into(),
            "[keybindings]\n\"sessions.refresh\" = [\"Alt+~\"]\n\"sessions.open\" = [\"g\"]",
        )
        .unwrap();
        let legacy = parse(LEGACY_PICKER_KEY).unwrap();
        assert_eq!(view.bindings.translate(&browser, &view, legacy), parse("r"));
        assert!(
            !view
                .bindings
                .open_sessions_menu_hint(&browser, &view)
                .contains(LEGACY_PICKER_KEY)
        );
        handle_key(&mut browser, &mut view, parse("g").unwrap());
        assert!(view.open_sessions.is_some());
        handle_key(&mut browser, &mut view, shortcut);
        assert!(view.open_sessions.is_some());
    }
}
