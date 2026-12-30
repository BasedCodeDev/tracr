//! Live annotations over immutable Git geometry. This module performs no I/O.
use crate::{
    browser::Browser,
    domain::{RuntimeStatus, SessionKey, SessionSummary},
    git::{GraphRow, RefKind, RefLabel},
    git_discovery::Outcome,
    git_history::{History, Movement},
};
use ratatui::{style::Color, text::Line};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Selection {
    Commit(String),
    Session(SessionKey),
    WorkingChanges(PathBuf),
    Branch(Branch),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Branch {
    kind: RefKind,
    pub(crate) name: String,
    checkout: Option<PathBuf>,
}

impl Branch {
    fn from_label(label: &RefLabel) -> Self {
        Self {
            kind: label.kind.clone(),
            name: label.name.clone(),
            checkout: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Annotation {
    pub(crate) display: crate::domain::DisplayStatus,
    pub session: SessionSummary,
    pub status: RuntimeStatus,
    pub oid: String,
    pub root: PathBuf,
    pub label: Option<String>,
    pub(crate) branch: Option<String>,
    pub(crate) family: crate::subagents::Row,
}

pub(crate) struct WorktreeConversation {
    pub session: SessionSummary,
    pub status: RuntimeStatus,
    pub root: PathBuf,
    repository: PathBuf,
}

pub(crate) fn conversation_checkout<'a>(
    browser: &'a Browser,
    session: &SessionSummary,
) -> Option<(&'a crate::git::Directory, &'a PathBuf)> {
    let owner = browser.ownership.get(session.cwd.as_ref()?)?;
    if owner.generation != browser.git_generation {
        return None;
    }
    let Outcome::Repository {
        repository,
        root: Some(root),
    } = owner.effective()?
    else {
        return None;
    };
    let repo = browser.repositories.get(&repository.common_dir)?;
    repo.worktrees.iter().find(|w| !w.bare && &w.path == root)?;
    Some((repository, root))
}

fn worktree_conversations<'a>(
    browser: &'a Browser,
    retained: impl Iterator<Item = &'a SessionSummary>,
) -> impl Iterator<Item = WorktreeConversation> + 'a {
    browser
        .open_conversation_families(retained)
        .into_iter()
        .filter_map(|(session, status)| {
            let (repository, root) = conversation_checkout(browser, &session)?;
            Some(WorktreeConversation {
                session,
                status,
                root: root.clone(),
                repository: repository.common_dir.clone(),
            })
        })
}

pub fn annotations(browser: &Browser, history: &History) -> Vec<Annotation> {
    annotations_with_retained(browser, history, std::iter::empty())
}

fn annotations_with_retained<'a>(
    browser: &'a Browser,
    history: &History,
    retained: impl Iterator<Item = &'a SessionSummary>,
) -> Vec<Annotation> {
    let Some(id) = history.repository() else {
        return vec![];
    };
    let Some(repo) = browser.repositories.get(&id) else {
        return vec![];
    };
    let mut result = Vec::new();
    for WorktreeConversation {
        session,
        status,
        root,
        ..
    } in worktree_conversations(browser, retained).filter(|row| row.repository == id)
    {
        let Some(worktree) = repo.worktrees.iter().find(|w| w.path == root) else {
            continue;
        };
        let Some(oid) = &worktree.head else {
            continue;
        };
        let peers: Vec<_> = repo
            .worktrees
            .iter()
            .filter(|w| !w.bare && w.head.as_ref() == Some(oid))
            .collect();
        let name = |w: &crate::git::Worktree| {
            w.branch
                .as_deref()
                .map(|b| b.trim_start_matches("refs/heads/"))
                .unwrap_or("detached")
                .to_string()
        };
        let label = (peers.len() > 1).then(|| {
            let branch = name(worktree);
            if peers.iter().filter(|w| name(w) == branch).count() > 1 {
                // Full paths distinguish worktrees even when basenames coincide.
                format!("{branch}  {}", root.display())
            } else {
                branch
            }
        });
        result.push(Annotation {
            display: browser.display_status(&session.key, status),
            session,
            status,
            oid: oid.clone(),
            root,
            label,
            branch: worktree
                .branch
                .as_deref()
                .and_then(|name| name.strip_prefix("refs/heads/"))
                .map(str::to_owned),
            family: Default::default(),
        });
    }
    result.sort_by(|a, b| {
        a.oid
            .cmp(&b.oid)
            .then(a.display.open_priority().cmp(&b.display.open_priority()))
            .then(b.session.created_at.cmp(&a.session.created_at))
            .then(a.session.key.cmp(&b.session.key))
    });
    crate::subagents::layout(
        &result,
        |row| (&row.session, Some(row.root.as_path())),
        &browser.subagent_groups,
    )
    .into_iter()
    .map(|family| {
        let mut row = result[family.index].clone();
        row.family = family;
        row
    })
    .collect()
}

#[derive(Clone, Debug)]
pub enum Row {
    Graph(usize),
    WorkingChanges {
        anchor: usize,
        checkout: PathBuf,
        label: String,
        heading_rows: usize,
    },
    References {
        anchor: usize,
        line: Line<'static>,
        branch: Option<(Branch, usize)>,
    },
    Session {
        anchor: usize,
        annotation: usize,
        connector: Option<usize>,
        heading: Option<usize>,
        last: bool,
    },
}

pub enum CommitSection {
    References(Vec<Line<'static>>),
    Branch {
        branch: Branch,
        heading: Vec<Line<'static>>,
    },
    Checkout {
        branch: Option<Branch>,
        dirty_checkout: Option<PathBuf>,
        heading: Vec<Line<'static>>,
        sessions: Vec<usize>,
    },
    Sessions(Vec<usize>),
}

fn reference_rows(
    anchor: usize,
    lines: Vec<Line<'static>>,
    branch: Option<Branch>,
) -> impl Iterator<Item = Row> {
    lines
        .into_iter()
        .enumerate()
        .map(move |(offset, line)| Row::References {
            anchor,
            line,
            branch: branch.clone().map(|branch| (branch, offset)),
        })
}

/// Share the first connector rows with the final sessions in each commit block.
/// Branch headings and earlier sessions extend the lanes before routing begins.
pub fn compose_rows(
    rows: &[GraphRow],
    tails: &BTreeMap<usize, std::ops::Range<usize>>,
    session_oids: &[&str],
    sections: impl Fn(&GraphRow, &[usize]) -> Vec<CommitSection>,
) -> Vec<Row> {
    let mut attached: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, oid) in session_oids.iter().enumerate() {
        attached.entry(oid).or_default().push(index);
    }
    let mut result = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        result.push(Row::Graph(i));
        if let Some(oid) = rows[i].oid.as_deref() {
            let indices = attached.get(oid).map_or(&[][..], Vec::as_slice);
            let sections = sections(&rows[i], indices);
            let mut checkout_names = BTreeMap::new();
            for section in &sections {
                if let CommitSection::Checkout {
                    dirty_checkout: Some(path),
                    ..
                } = section
                {
                    *checkout_names
                        .entry(path.file_name().map(ToOwned::to_owned))
                        .or_insert(0) += 1;
                }
            }
            for section in sections {
                let (heading, sessions) = match section {
                    CommitSection::References(lines) => {
                        result.extend(reference_rows(i, lines, None));
                        continue;
                    }
                    CommitSection::Branch { branch, heading } => {
                        result.extend(reference_rows(i, heading, Some(branch)));
                        continue;
                    }
                    CommitSection::Checkout {
                        branch,
                        dirty_checkout,
                        heading,
                        sessions,
                    } => {
                        let start = result.len();
                        result.extend(reference_rows(i, heading, branch));
                        if let Some(checkout) = dirty_checkout {
                            let name = checkout.file_name();
                            let label =
                                if checkout_names.get(&name.map(ToOwned::to_owned)) == Some(&1) {
                                    name.unwrap_or(checkout.as_os_str())
                                } else {
                                    checkout.as_os_str()
                                };
                            result.push(Row::WorkingChanges {
                                anchor: i,
                                label: crate::browser::safe_text(&label.to_string_lossy()),
                                checkout,
                                heading_rows: result.len() - start,
                            });
                        }
                        (Some(start), sessions)
                    }
                    CommitSection::Sessions(sessions) => (None, sessions),
                };
                let len = sessions.len();
                for (position, annotation) in sessions.into_iter().enumerate() {
                    result.push(Row::Session {
                        anchor: i,
                        annotation,
                        connector: None,
                        heading,
                        last: position + 1 == len,
                    });
                }
            }
            let tail = tails.get(&i).cloned().unwrap_or(i + 1..i + 1);
            let shared = result
                .iter()
                .rev()
                .take(tail.len())
                .take_while(|row| matches!(row, Row::Session { .. }))
                .count();
            let start = result.len() - shared;
            for (row, index) in result[start..].iter_mut().zip(tail) {
                if let Row::Session { connector, .. } = row {
                    *connector = Some(index);
                }
            }
            i += shared;
        }
        i += 1;
    }
    result
}

type DirtyCheckouts = BTreeMap<PathBuf, Option<String>>;

fn session_tree_prefixes(rows: &[Row], annotations: &[Annotation]) -> Vec<String> {
    let section_key = |row: &Row| match row {
        Row::Session {
            anchor,
            heading,
            annotation,
            ..
        } => Some((*anchor, *heading, &annotations[*annotation].root)),
        _ => None,
    };
    let mut prefixes = vec![String::new(); annotations.len()];
    for section in
        rows.chunk_by(|a, b| section_key(a).is_some_and(|key| Some(key) == section_key(b)))
    {
        if !matches!(section[0], Row::Session { .. }) {
            continue;
        }
        let indices: Vec<_> = section
            .iter()
            .filter_map(|row| match row {
                Row::Session { annotation, .. } => Some(*annotation),
                _ => None,
            })
            .collect();
        let depths: Vec<_> = indices
            .iter()
            .map(|&index| annotations[index].family.depth + 1)
            .collect();
        for (index, prefix) in indices
            .into_iter()
            .zip(crate::subagents::tree_prefixes(&depths))
        {
            prefixes[index] = prefix;
        }
    }
    prefixes
}

#[derive(Default)]
pub struct Presentation {
    pub rows: Vec<Row>,
    pub annotations: Vec<Annotation>,
    tree_prefixes: Vec<String>,
    pub selected: usize,
    selectable: Vec<usize>,
    commit_positions: Vec<usize>,
    merge_positions: Vec<usize>,
    pending_merge: Option<Selection>,
    positions: BTreeMap<Selection, usize>,
    pub top: usize,
    selection: Option<Selection>,
    history_oid: Option<String>,
    anchor_oid: Option<String>,
    repository: Option<PathBuf>,
    geometry: (u64, usize, usize),
    pub width: Option<usize>,
    reference_layout: (Option<usize>, u64),
    viewport: Option<(usize, usize)>,
    reference_offset: usize,
    height: usize,
    detached_roots: BTreeMap<String, Vec<PathBuf>>,
    working_changes: BTreeMap<String, DirtyCheckouts>,
    pending_checkout_head: Option<String>,
}
impl Presentation {
    fn commit_sections(
        &self,
        history: &History,
        oid: &str,
        stash: bool,
        indices: &[usize],
        branch_colors: &BTreeMap<&str, (u8, Color)>,
    ) -> Vec<CommitSection> {
        let width = self.width.unwrap_or(usize::MAX);
        let annotations = &self.annotations;
        let detached_roots = self.detached_roots.get(oid).into_iter().flatten();
        let dirty = self.working_changes.get(oid).filter(|_| !stash);
        let labels = history.reference_labels(oid);
        let local_branches: std::collections::BTreeSet<_> = labels
            .iter()
            .filter(|label| label.kind == RefKind::Local)
            .map(|label| label.name.as_str())
            .collect();
        let mut attached: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut detached: BTreeMap<&Path, Vec<usize>> = detached_roots
            .map(|root| (root.as_path(), Vec::new()))
            .collect();
        let mut dirty_sessions: BTreeMap<&Path, Vec<usize>> = BTreeMap::new();
        let mut dirty_branches: BTreeMap<Option<&str>, Vec<&PathBuf>> = BTreeMap::new();
        for (path, branch) in dirty.into_iter().flatten() {
            dirty_branches
                .entry(branch.as_deref())
                .or_default()
                .push(path);
        }
        let mut unmatched = Vec::new();
        for &index in indices {
            let annotation = &annotations[index];
            if dirty.is_some_and(|dirty| dirty.contains_key(&annotation.root)) {
                dirty_sessions
                    .entry(&annotation.root)
                    .or_default()
                    .push(index);
                continue;
            }
            match annotation.branch.as_deref() {
                Some(branch) if local_branches.contains(branch) => {
                    attached.entry(branch).or_default().push(index)
                }
                None => detached
                    .entry(&annotations[index].root)
                    .or_default()
                    .push(index),
                _ => unmatched.push(index),
            }
        }

        let checkout_section =
            |path: &Path, branch: Option<Branch>, line, sessions| CommitSection::Checkout {
                branch,
                dirty_checkout: dirty
                    .filter(|dirty| dirty.contains_key(path))
                    .map(|_| path.to_path_buf()),
                heading: history.wrap_reference_labels(width, [line]),
                sessions,
            };
        let path_heading = |line: &Line<'static>, path: &Path| {
            let mut line = line.clone();
            line.spans.push(ratatui::text::Span::raw(format!(
                " {}",
                crate::browser::safe_text(&path.display().to_string())
            )));
            line
        };
        let mut groups = Vec::new();
        let mut other_refs = Vec::new();
        for label in labels {
            let local = (label.kind == RefKind::Local).then_some(label.name.as_str());
            let color = local
                .and_then(|name| branch_colors.get(name))
                .map(|&(_, color)| color);
            let line = history.reference_label(label, color);
            if let Some(paths) = local.and_then(|name| dirty_branches.remove(&Some(name))) {
                let other_sessions = local.is_some_and(|name| attached.contains_key(name));
                let qualify = paths.len() > 1 || other_sessions;
                for path in paths {
                    let heading = if qualify {
                        path_heading(&line, path)
                    } else {
                        line.clone()
                    };
                    let sessions = dirty_sessions.remove(path.as_path()).unwrap_or_default();
                    let has_sessions = !sessions.is_empty();
                    let mut branch = Branch::from_label(label);
                    branch.checkout = qualify.then(|| path.clone());
                    let section = checkout_section(path, Some(branch), heading, sessions);
                    groups.push((label.branch_display_order(), has_sessions, section));
                }
                if !other_sessions {
                    continue;
                }
            }
            let Some(sessions) = local.and_then(|name| attached.remove(name)) else {
                if label.is_branch() {
                    groups.push((
                        label.branch_display_order(),
                        false,
                        CommitSection::Branch {
                            branch: Branch::from_label(label),
                            heading: history.wrap_reference_labels(width, [line]),
                        },
                    ));
                } else {
                    other_refs.push(line);
                }
                continue;
            };
            groups.push((
                label.branch_display_order(),
                true,
                CommitSection::Checkout {
                    branch: Some(Branch::from_label(label)),
                    dirty_checkout: None,
                    heading: history.wrap_reference_labels(width, [line]),
                    sessions,
                },
            ));
        }
        let references = history.wrap_reference_labels(width, other_refs);
        if !references.is_empty() {
            groups.push((0, false, CommitSection::References(references)));
        }

        for (branch, paths) in dirty_branches {
            let Some(branch) = branch else { continue };
            // Discovery can report a checkout before its corresponding ref is loaded.
            // Keep its heading visible, but its branch is selectable once Git reports the ref.
            for path in paths {
                let label = crate::git::RefLabel {
                    kind: RefKind::Local,
                    name: branch.to_owned(),
                };
                let line = history
                    .reference_label(&label, branch_colors.get(branch).map(|&(_, color)| color));
                groups.push((
                    label.branch_display_order(),
                    true,
                    checkout_section(
                        path,
                        None,
                        path_heading(&line, path),
                        dirty_sessions.remove(path.as_path()).unwrap_or_default(),
                    ),
                ));
            }
        }
        groups.sort_by_key(|&(branch_order, deferred, _)| (branch_order, deferred));
        let mut sections: Vec<_> = groups.into_iter().map(|(_, _, section)| section).collect();
        for (root, sessions) in detached {
            let heading = path_heading(&Line::from("[Detached HEAD]"), root);
            sections.push(checkout_section(
                root,
                None,
                heading,
                dirty_sessions.remove(root).unwrap_or(sessions),
            ));
        }
        if !unmatched.is_empty() {
            sections.push(CommitSection::Sessions(unmatched));
        }
        sections
    }

    /// Reuse the effective width until either the geometry or the layout inputs
    /// change. Probing both widths on every frame rebuilds all graph indices twice.
    pub(crate) fn fit<'a, I: Iterator<Item = &'a SessionSummary>>(
        &mut self,
        browser: &'a Browser,
        history: &History,
        retained: impl Fn() -> I,
        width: usize,
        height: usize,
    ) -> (usize, std::ops::Range<usize>) {
        let viewport = Some((width, height));
        if self.viewport != viewport {
            self.width = Some(width);
        }
        self.sync_with_retained(browser, history, retained());
        if self.viewport != viewport {
            if self.width != Some(width) {
                self.width = Some(width);
                self.sync_with_retained(browser, history, retained());
            }
            if self.rows.len() > height && width > 0 {
                self.width = Some(width - 1);
                self.sync_with_retained(browser, history, retained());
            }
            self.viewport = viewport;
        }
        (self.width.unwrap_or(width), self.range(height))
    }

    pub fn sync(&mut self, browser: &Browser, history: &History) {
        self.sync_with_retained(browser, history, std::iter::empty());
    }

    pub(crate) fn sync_with_retained<'a>(
        &mut self,
        browser: &'a Browser,
        history: &History,
        retained: impl Iterator<Item = &'a SessionSummary>,
    ) {
        let repository = history.repository();
        let history_oid = history
            .rows
            .get(history.selected)
            .and_then(|r| r.oid.clone());
        let geometry = (
            history.revision(),
            history.rows.as_ptr() as usize,
            history.rows.len(),
        );
        let annotations = annotations_with_retained(browser, history, retained);
        let repo = repository
            .as_ref()
            .and_then(|id| browser.repositories.get(id));
        let mut detached_roots: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        let mut working_changes: BTreeMap<String, DirtyCheckouts> = BTreeMap::new();
        for worktree in repo
            .into_iter()
            .flat_map(|repo| &repo.worktrees)
            .filter(|w| !w.bare)
        {
            let Some(head) = &worktree.head else {
                continue;
            };
            if worktree.branch.is_none() {
                detached_roots
                    .entry(head.clone())
                    .or_default()
                    .push(worktree.path.clone());
            }
            if browser
                .worktree_status
                .get(&worktree.path)
                .is_some_and(|status| {
                    status
                        .as_ref()
                        .is_ok_and(crate::worktree_status::Counts::dirty)
                })
            {
                working_changes.entry(head.clone()).or_default().insert(
                    worktree.path.clone(),
                    worktree
                        .branch
                        .as_deref()
                        .and_then(|name| name.strip_prefix("refs/heads/"))
                        .map(str::to_owned),
                );
            }
        }
        let old_offset = self.cursor().saturating_sub(self.top);
        let old_selection = self.selection.clone();
        let old_anchor = self.anchor_oid.clone();
        let repository_changed = self.repository != repository;
        if repository_changed || history.following {
            self.pending_merge = None;
            self.pending_checkout_head = None;
            self.selection = history_oid.clone().map(Selection::Commit);
        } else if let Some(Selection::WorkingChanges(checkout)) = &self.selection {
            if !working_changes
                .values()
                .any(|checkouts| checkouts.contains_key(checkout))
            {
                self.pending_checkout_head = browser
                    .clean_worktree_heads
                    .get(checkout)
                    .cloned()
                    .or_else(|| {
                        repo?
                            .worktrees
                            .iter()
                            .find(|w| &w.path == checkout)?
                            .head
                            .clone()
                    });
                self.selection = None;
            }
        } else if self.pending_checkout_head.is_none()
            && self.history_oid != history_oid
            && !matches!(
                self.selection,
                Some(Selection::Session(_) | Selection::Branch(_))
            )
        {
            self.selection = history_oid.clone().map(Selection::Commit);
        }
        let reference_layout = (self.width, history.reference_revision);
        let rebuild = repository_changed
            || self.geometry != geometry
            || self.annotations != annotations
            || self.detached_roots != detached_roots
            || self.working_changes != working_changes
            || self.reference_layout != reference_layout;
        if rebuild {
            self.annotations = annotations;
            self.detached_roots = detached_roots;
            self.working_changes = working_changes;
            let oids: Vec<_> = self.annotations.iter().map(|a| a.oid.as_str()).collect();
            let mut branch_colors = BTreeMap::new();
            for annotation in &self.annotations {
                if let (Some(branch), Some(color)) = (
                    annotation.branch.as_deref(),
                    crate::tui::aggregate_color(annotation.display),
                ) {
                    let rank = annotation.display.open_priority();
                    let entry = branch_colors.entry(branch).or_insert((rank, color));
                    if rank < entry.0 {
                        *entry = (rank, color);
                    }
                }
            }
            self.rows = compose_rows(&history.rows, &history.tails, &oids, |row, indices| {
                let oid = row.oid.as_deref().expect("commit annotation anchor");
                self.commit_sections(history, oid, row.stash.is_some(), indices, &branch_colors)
            });
            self.tree_prefixes = session_tree_prefixes(&self.rows, &self.annotations);
            self.positions = self
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| self.key(row, history).map(|key| (key, i)))
                .collect();
            self.selectable = self
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| self.key(row, history).map(|_| i))
                .collect();
            self.commit_positions = self
                .rows
                .iter()
                .enumerate()
                .filter_map(|(position, row)| match row {
                    Row::Graph(i)
                        if history.rows[*i].oid.is_some() && history.rows[*i].stash.is_none() =>
                    {
                        Some(position)
                    }
                    _ => None,
                })
                .collect();
            self.merge_positions = self.commit_positions.iter().copied().filter(|&position| {
                matches!(self.rows[position], Row::Graph(i) if history.rows[i].parents.len() > 1)
            }).collect();
            self.geometry = geometry;
            self.reference_layout = reference_layout;
            self.viewport = None;
            self.repository = repository;
        }
        let locate = |key: &Selection| self.positions.get(key).copied();
        // When the status update arrives before the refreshed graph, retain
        // the new HEAD target while the previous anchor remains visible.
        if let Some(oid) = &self.pending_checkout_head
            && locate(&Selection::Commit(oid.clone())).is_some()
        {
            self.selection = self.pending_checkout_head.take().map(Selection::Commit);
        }
        self.selected = self
            .selection
            .as_ref()
            .and_then(locate)
            .or_else(|| {
                let Selection::Branch(branch) = self.selection.as_ref()? else {
                    return None;
                };
                self.positions
                    .iter()
                    .find_map(|(key, &position)| match key {
                        Selection::Branch(other)
                            if other.kind == branch.kind && other.name == branch.name =>
                        {
                            Some(position)
                        }
                        _ => None,
                    })
            })
            .or_else(|| {
                let Selection::Session(key) = self.selection.as_ref()? else {
                    return None;
                };
                browser
                    .conversation_ancestors(key)
                    .into_iter()
                    .find_map(|parent| locate(&Selection::Session(parent)))
            })
            .or_else(|| {
                old_anchor
                    .as_ref()
                    .and_then(|oid| locate(&Selection::Commit(oid.clone())))
            })
            .or_else(|| {
                history_oid
                    .as_ref()
                    .and_then(|oid| locate(&Selection::Commit(oid.clone())))
            })
            .or_else(|| self.commit_positions.first().copied())
            .unwrap_or(0);
        // HEAD can update before its new commit arrives in the loaded graph.
        // Keep the checkout selection while waiting for that row to reappear.
        if !matches!(self.selection, Some(Selection::WorkingChanges(_))) {
            self.selection = self
                .rows
                .get(self.selected)
                .and_then(|row| self.key(row, history));
        }
        if rebuild || self.selection != old_selection {
            self.reference_offset = if self.selection == old_selection {
                self.reference_offset
                    .min(self.reference_end() - self.selected)
            } else {
                0
            };
            self.top = self.cursor().saturating_sub(old_offset);
        }
        self.anchor_oid = self
            .graph_anchor()
            .and_then(|i| history.rows.get(i))
            .and_then(|r| r.oid.clone());
        self.history_oid = history_oid;
    }
    pub(crate) fn tree_prefix(&self, annotation: usize) -> &str {
        &self.tree_prefixes[annotation]
    }
    pub(crate) fn key(&self, row: &Row, history: &History) -> Option<Selection> {
        match row {
            Row::Graph(i) => history.rows.get(*i)?.oid.clone().map(Selection::Commit),
            Row::WorkingChanges { checkout, .. } => {
                Some(Selection::WorkingChanges(checkout.clone()))
            }
            Row::References {
                branch: Some((branch, 0)),
                ..
            } => Some(Selection::Branch(branch.clone())),
            Row::References { .. } => None,
            Row::Session { annotation, .. } => Some(Selection::Session(
                self.annotations[*annotation].session.key.clone(),
            )),
        }
    }
    pub(crate) fn mouse_key(&self, row: &Row, history: &History) -> Option<(Selection, usize)> {
        match row {
            Row::References {
                branch: Some((branch, offset)),
                ..
            } => Some((Selection::Branch(branch.clone()), *offset)),
            row => self.key(row, history).map(|key| (key, 0)),
        }
    }

    pub(crate) fn branch_name(&self) -> Option<&str> {
        match self.rows.get(self.selected)? {
            Row::References {
                branch: Some((branch, 0)),
                ..
            } => Some(&branch.name),
            _ => None,
        }
    }
    pub fn session(&self) -> Option<&Annotation> {
        match self.rows.get(self.selected)? {
            Row::Session { annotation, .. } => self.annotations.get(*annotation),
            _ => None,
        }
    }
    pub fn anchor(&self) -> Option<usize> {
        if matches!(
            self.rows.get(self.selected),
            Some(Row::WorkingChanges { .. })
        ) {
            None
        } else {
            self.graph_anchor()
        }
    }
    fn graph_anchor(&self) -> Option<usize> {
        match self.rows.get(self.selected)? {
            Row::Graph(i) => Some(*i),
            Row::References { anchor, .. }
            | Row::Session { anchor, .. }
            | Row::WorkingChanges { anchor, .. } => Some(*anchor),
        }
    }
    pub(crate) fn sync_history_anchor(&mut self, history: &mut History) {
        if let Some(anchor) = self.graph_anchor() {
            history.selected = anchor;
            self.history_oid = self.anchor_oid.clone();
        }
    }
    pub(crate) fn working_changes(&self) -> Option<&Path> {
        match (self.selection.as_ref(), self.rows.get(self.selected)) {
            (Some(Selection::WorkingChanges(path)), Some(Row::WorkingChanges { checkout, .. }))
                if path == checkout =>
            {
                Some(path)
            }
            _ => None,
        }
    }
    pub fn cursor(&self) -> usize {
        self.selected + self.reference_offset
    }
    fn reference_end(&self) -> usize {
        let branch_selected = self.branch_name().is_some();
        self.rows
            .iter()
            .skip(self.selected + 1)
            .take_while(|row| match row {
                Row::References {
                    branch: Some((_, offset)),
                    ..
                } => branch_selected && *offset > 0,
                Row::References { branch: None, .. } => !branch_selected,
                _ => false,
            })
            .count()
            + self.selected
    }

    /// Count real commits strictly above the final composed viewport, not sessions or routing.
    pub(crate) fn commits_above(&self, start: usize) -> Option<usize> {
        (!self.commit_positions.is_empty()).then(|| {
            self.commit_positions
                .partition_point(|position| *position < start)
        })
    }

    pub fn range(&mut self, height: usize) -> std::ops::Range<usize> {
        self.height = height;
        self.top = self.top.min(self.rows.len().saturating_sub(height));
        let cursor = self.cursor();
        let mut first = cursor;
        let mut bottom = cursor;
        if self.reference_offset == 0 {
            match self.rows.get(self.selected) {
                Some(Row::Session {
                    heading: Some(heading),
                    ..
                }) if cursor - heading < height => {
                    first = *heading;
                }
                Some(Row::WorkingChanges { heading_rows, .. }) if *heading_rows < height => {
                    first = cursor - heading_rows;
                }
                Some(row @ (Row::Graph(_) | Row::References { .. })) => {
                    // Keep the commit and its leading references together when they fit.
                    let end = if matches!(row, Row::Graph(_)) {
                        cursor
                            + self.rows[cursor + 1..]
                                .iter()
                                .take_while(|row| matches!(row, Row::References { .. }))
                                .count()
                    } else {
                        self.reference_end()
                    };
                    if end - self.selected < height {
                        bottom = end;
                    }
                }
                _ => {}
            }
        }
        self.top = self
            .top
            .min(first)
            .max((bottom + 1).saturating_sub(height.max(1)));
        self.top..(self.top + height).min(self.rows.len())
    }
    /// Jump in display order, including when the cursor starts on an annotation.
    pub(crate) fn jump_to_merge(&mut self, older: bool, history: &mut History) {
        self.pending_merge = None;
        let cursor = self.cursor();
        let target = if older {
            self.merge_positions
                .get(self.merge_positions.partition_point(|&i| i <= cursor))
        } else {
            self.merge_positions[..self.merge_positions.partition_point(|&i| i < cursor)]
                .last()
                .or_else(|| {
                    let above = self.commit_positions.partition_point(|&i| i < cursor);
                    let &position = self.commit_positions[..above].last()?;
                    let Row::Graph(index) = self.rows[position] else {
                        return None;
                    };
                    let oid = history.previous_open_branch(index)?;
                    self.positions.get(&Selection::Commit(oid.to_owned()))
                })
        };
        if let Some(&target) = target {
            self.reference_offset = 0;
            self.select_position(target, history);
        } else if older
            && !history.exhausted
            && history.error.is_none()
            && let Some(anchor) = self.graph_anchor()
        {
            history.select_row(anchor);
            self.pending_merge = self.selection.clone();
            history.scroll_to_boundary(true);
        }
    }

    pub(crate) fn continue_merge_jump(&mut self, history: &mut History, in_history: bool) {
        if self.pending_merge.is_none() {
            return;
        }
        if !in_history || self.pending_merge != self.selection || history.error.is_some() {
            self.pending_merge = None;
        } else if !history.loading() {
            self.jump_to_merge(true, history);
        }
    }

    pub fn navigate(&mut self, movement: Movement, history: &mut History) {
        self.pending_merge = None;
        let selectable = &self.selectable;
        if selectable.is_empty() {
            return;
        }
        let current = selectable
            .partition_point(|i| *i < self.selected)
            .min(selectable.len() - 1);
        let page = history.page.get().max(1);
        let end = self.reference_end();
        let reading_refs = match movement {
            Movement::Down
                if self.height > 0 && end > self.cursor() && end >= self.top + self.height =>
            {
                let next_page_end = self.top + self.height * 2 - 1;
                self.reference_offset = end.min(next_page_end) - self.selected;
                true
            }
            Movement::Up if self.reference_offset > 0 => {
                self.reference_offset = 0;
                true
            }
            _ => false,
        };
        let target = if reading_refs {
            self.selected
        } else {
            let target = match movement {
                Movement::Up => selectable[current.saturating_sub(1)],
                Movement::Down => selectable[(current + 1).min(selectable.len() - 1)],
                Movement::Home => selectable[0],
                Movement::End => *selectable.last().unwrap(),
                Movement::PageUp => {
                    selectable[selectable
                        .partition_point(|i| *i <= self.selected.saturating_sub(page))
                        .saturating_sub(1)]
                }
                Movement::PageDown => {
                    selectable[selectable
                        .partition_point(|i| *i < self.selected.saturating_add(page))
                        .min(selectable.len() - 1)]
                }
            };
            if target != self.selected || !matches!(movement, Movement::Down) {
                self.reference_offset = 0;
            }
            target
        };
        self.select_position(target, history);
    }
    pub(crate) fn select_key(&mut self, key: &Selection, history: &mut History) -> bool {
        self.select_mouse_key(key, 0, history)
    }

    pub(crate) fn select_mouse_key(
        &mut self,
        key: &Selection,
        offset: usize,
        history: &mut History,
    ) -> bool {
        let Some(&target) = self.positions.get(key) else {
            return false;
        };
        self.select_position(target, history);
        self.reference_offset = offset.min(self.reference_end() - self.selected);
        true
    }
    fn select_position(&mut self, target: usize, history: &mut History) {
        self.pending_merge = None;
        self.selected = target;
        self.selection = self.key(&self.rows[target], history);
        self.pending_checkout_head = None;
        if let Some(anchor) = self.graph_anchor() {
            history.select_row(anchor);
        }
        self.history_oid = history
            .rows
            .get(history.selected)
            .and_then(|r| r.oid.clone());
        self.anchor_oid = self.history_oid.clone();
    }
    pub fn follow(&mut self) {
        self.pending_merge = None;
        self.selection = None;
        self.history_oid = None;
        self.pending_checkout_head = None;
        self.reference_offset = 0;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        browser::{SourceSpec, Update},
        domain::{ProviderId, SourceId},
        git::{Directory, GraphRow, Repository, Worktree},
    };

    fn is_last_session(view: &Presentation, index: usize) -> bool {
        view.rows.iter().any(|row| {
            matches!(
                row,
                Row::Session { annotation, last: true, .. } if *annotation == index
            )
        })
    }

    pub fn add_session(
        browser: &mut Browser,
        name: &str,
        cwd: &str,
        root: &str,
        oid_repo: &str,
        status: RuntimeStatus,
        created: i64,
    ) -> SessionKey {
        let key = SessionKey {
            provider: ProviderId("codex".into()),
            source_id: SourceId("test".into()),
            native_id: name.into(),
        };
        browser.apply(Update::Page {
            source: 0,
            generation: browser.generation,
            warnings: vec![],
            sessions: vec![SessionSummary {
                key: key.clone(),
                title: name.into(),
                cwd: Some(cwd.into()),
                created_at: created,
                updated_at: created,
                archived: false,
                can_accept_direct_input: None,
                source_kind: None,
                attached_to_thread_id: None,
                subagent: None,
                git: None,
            }],
        });
        browser.sources[0].live.insert(key.clone(), status);
        browser.apply_ownership(
            browser.git_generation,
            cwd.into(),
            Outcome::Repository {
                repository: Directory {
                    common_dir: oid_repo.into(),
                    git_dir: oid_repo.into(),
                },
                root: Some(root.into()),
            },
        );
        key
    }

    pub async fn fixture() -> (Browser, History) {
        let mut browser = Browser::new(vec![SourceSpec::Fixture("/fixture".into())]);
        browser.install_repository(Repository {
            remote_name: Some("project".into()),
            common_dir: "/repo/.git".into(),
            git_dir: "/repo/.git".into(),
            worktrees: [("/repo", "main"), ("/worktree", "feature")]
                .into_iter()
                .map(|(path, branch)| Worktree {
                    path: path.into(),
                    head: Some("head".into()),
                    branch: Some(format!("refs/heads/{branch}")),
                    bare: false,
                    locked: false,
                    branch_status: None,
                    prunable: false,
                })
                .collect(),
        });
        let mut history = History::default();
        history.tick(Some("/repo/.git".into()), 0, false, 4).await;
        history.rows = ["head", "older"]
            .into_iter()
            .map(|oid| GraphRow {
                stash: None,
                graph: "●".into(),
                graph_spans: vec![crate::git::GraphSpan {
                    text: "●".into(),
                    color: Some(36),
                }],
                oid: Some(oid.into()),
                parents: if oid == "head" {
                    vec!["older".into()]
                } else {
                    vec![]
                },
                subject: oid.into(),
            })
            .collect();
        history.exhausted = true;
        (browser, history)
    }

    #[tokio::test]
    async fn clean_node_falls_back_to_current_head_across_staggered_refreshes() {
        use crate::git::CommitRecord;
        use crate::worktree_status::Counts;

        let (mut browser, mut history) = fixture().await;
        let root = PathBuf::from("/worktree");
        let unborn = PathBuf::from("/unborn");
        let repo = browser
            .repositories
            .get_mut(Path::new("/repo/.git"))
            .unwrap();
        repo.worktrees[1].head = Some("older".into());
        let unborn_worktree = Worktree {
            path: unborn.clone(),
            head: None,
            ..repo.worktrees[1].clone()
        };
        repo.worktrees.push(unborn_worktree);
        let dirty = Ok(Counts {
            staged: 1,
            ..Counts::default()
        });
        browser.worktree_status.insert(root.clone(), dirty.clone());
        browser
            .worktree_status
            .insert(unborn.clone(), dirty.clone());
        let key = Selection::WorkingChanges(root.clone());
        let mut presentation = Presentation::default();
        presentation.sync(&browser, &history);
        assert_eq!(presentation.working_changes.len(), 1);
        assert!(!presentation.select_key(&Selection::WorkingChanges(unborn), &mut history));
        assert!(presentation.select_key(&key, &mut history));

        // Discarding changes leaves the old commit as HEAD.
        browser
            .worktree_status
            .insert(root.clone(), Ok(Counts::default()));
        presentation.sync(&browser, &history);
        assert!(presentation.working_changes().is_none());
        assert_eq!(presentation.anchor(), Some(1));

        browser.worktree_status.insert(root.clone(), dirty);
        presentation.sync(&browser, &history);
        assert!(presentation.select_key(&key, &mut history));
        // The monitor sees the new HEAD before the inventory or graph sees it.
        browser
            .worktree_status
            .insert(root.clone(), Ok(Counts::default()));
        browser
            .clean_worktree_heads
            .insert(root, "committed".into());
        presentation.sync(&browser, &history);
        assert!(presentation.working_changes().is_none());
        presentation.sync_history_anchor(&mut history);
        assert_eq!(history.rows[history.selected].oid.as_deref(), Some("older"));

        history.replace_records_for_test(vec![
            CommitRecord {
                oid: "committed".into(),
                parents: vec!["older".into()],
                subject: "committed".into(),
                stash: None,
            },
            CommitRecord {
                oid: "head".into(),
                parents: vec!["older".into()],
                subject: "head".into(),
                stash: None,
            },
            CommitRecord {
                oid: "older".into(),
                parents: Vec::new(),
                subject: "older".into(),
                stash: None,
            },
        ]);
        presentation.sync(&browser, &history);
        presentation.sync_history_anchor(&mut history);
        assert_eq!(
            history.rows[history.selected].oid.as_deref(),
            Some("committed")
        );
        assert!(presentation.working_changes().is_none());
        assert!(!presentation.select_key(&key, &mut history));
    }

    #[tokio::test]
    async fn counter_excludes_sessions_connectors_and_stashes_and_refreshes() {
        let (mut browser, mut history) = fixture().await;
        add_session(
            &mut browser,
            "active",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let mut connector = history.rows[0].clone();
        connector.oid = None;
        let mut stash = history.rows[0].clone();
        stash.oid = Some("stash".into());
        stash.stash = Some(crate::git::Stash {
            selectors: vec!["stash@{0}".into()],
            base: "head".into(),
        });
        history.rows.insert(1, connector);
        history.rows.insert(2, stash);
        let mut presentation = Presentation::default();
        presentation.sync(&browser, &history);
        // head, session, connector, stash, older
        assert_eq!(presentation.rows.len(), 5);
        for (start, expected) in [0, 1, 1, 1, 1, 2].into_iter().enumerate() {
            assert_eq!(presentation.commits_above(start), Some(expected));
        }
        presentation.selected = 4;
        let range = presentation.range(2);
        assert_eq!(range, 3..5);
        assert_eq!(presentation.commits_above(range.start), Some(1));
        assert_eq!(presentation.range(10), 0..5);
        assert_eq!(presentation.commits_above(presentation.top), Some(0));
        let positions = presentation.commit_positions.as_ptr();
        presentation.sync(&browser, &history);
        assert_eq!(positions, presentation.commit_positions.as_ptr());
        history.rows.clear();
        presentation.sync(&browser, &history);
        assert_eq!(presentation.commits_above(0), None);
    }

    #[tokio::test]
    async fn shared_parent_gap_disappears_and_session_navigation_survives_updates() {
        use crate::{
            git::CommitRecord,
            tui::{View, draw, handle_key},
        };
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (mut browser, mut history) = fixture().await;
        crate::tui::select_git_fixture(&mut browser, "/repo/.git");
        history.replace_records_for_test(vec![
            CommitRecord {
                stash: None,
                oid: "left".into(),
                parents: vec!["base".into()],
                subject: "left tip".into(),
            },
            CommitRecord {
                stash: None,
                oid: "right".into(),
                parents: vec!["base".into()],
                subject: "right tip".into(),
            },
            CommitRecord {
                stash: None,
                oid: "base".into(),
                parents: vec![],
                subject: "shared base".into(),
            },
        ]);
        let repo = browser
            .repositories
            .get_mut(std::path::Path::new("/repo/.git"))
            .unwrap();
        repo.worktrees[0].head = Some("left".into());
        repo.worktrees[1].head = Some("right".into());
        add_session(
            &mut browser,
            "session-left",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let key = add_session(
            &mut browser,
            "session-right",
            "/worktree",
            "/worktree",
            "/repo/.git",
            RuntimeStatus::Running,
            1,
        );
        let right = history
            .rows
            .iter()
            .position(|r| r.oid.as_deref() == Some("right"))
            .unwrap();
        let connector = history.tails[&right].start;
        let original = history.rows.clone();
        let revision = history.revision();
        let mut view = View {
            drawer_open: true,
            drawer_git: true,
            dialog_area: true,
            history,
            git_focus: true,
            ..View::default()
        };
        for _ in 0..3 {
            handle_key(
                &mut browser,
                &mut view,
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            );
        }
        {
            let presentation = view.git_sessions.borrow();
            assert_eq!(presentation.session().unwrap().session.key, key);
            assert!(
                matches!(presentation.rows[presentation.selected], Row::Session { connector: Some(i), .. } if i == connector)
            );
            assert!(
                matches!(presentation.rows[presentation.selected + 1], Row::Graph(i) if view.history.rows[i].oid.as_deref() == Some("base"))
            );
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &browser, &view)).unwrap();
        let buffer = terminal.backend().buffer();
        let lines: Vec<String> = (0..40)
            .map(|y| (0..120).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let session_row = lines
            .iter()
            .rposition(|s| s.contains("session-right"))
            .unwrap();
        assert!(lines[session_row + 1].contains("shared base"));
        let plain: String = view
            .history
            .session_spans(right, Some(connector))
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(lines[session_row].contains(plain.trim_end()));
        let extra = add_session(
            &mut browser,
            "newer-right",
            "/worktree",
            "/worktree",
            "/repo/.git",
            RuntimeStatus::Waiting {
                approval: true,
                input: false,
            },
            2,
        );
        {
            let mut presentation = view.git_sessions.borrow_mut();
            presentation.sync(&browser, &view.history);
            assert_eq!(presentation.session().unwrap().session.key, key);
            assert!(
                matches!(presentation.rows[presentation.selected], Row::Session { connector: Some(i), .. } if i == connector)
            );
            assert!(matches!(
                presentation.rows[presentation.selected - 1],
                Row::Session {
                    connector: None,
                    ..
                }
            ));
            browser.sources[0]
                .live
                .insert(key.clone(), RuntimeStatus::Unloaded);
            presentation.sync(&browser, &view.history);
            assert!(presentation.session().is_none());
            assert_eq!(presentation.anchor(), Some(right));
            assert!(presentation.rows.iter().any(|r| matches!(r, Row::Session { connector: Some(i), annotation, .. } if *i == connector && presentation.annotations[*annotation].session.key == extra)));
        }
        assert_eq!(view.history.rows, original);
        assert_eq!(view.history.revision(), revision);
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        );
        handle_key(
            &mut browser,
            &mut view,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(view.relink_selection, Some(extra));
        assert!(view.drawer_open && view.git_focus);
    }

    #[tokio::test]
    async fn ownership_states_age_order_and_ambiguous_labels() {
        let (mut browser, history) = fixture().await;
        use RuntimeStatus::*;
        for (name, root, status, created) in [
            ("old-running", "/repo", Running, 1),
            ("new-running", "/worktree", Running, 9),
            (
                "waiting",
                "/repo",
                Waiting {
                    approval: true,
                    input: false,
                },
                2,
            ),
            ("error", "/worktree", Error, 1),
            ("idle", "/repo", Idle, 10),
            ("unloaded", "/repo", Unloaded, 20),
            ("unknown", "/repo", Unknown, 30),
        ] {
            add_session(
                &mut browser,
                name,
                &format!("{root}/{name}"),
                root,
                "/repo/.git",
                status,
                created,
            );
        }
        add_session(
            &mut browser,
            "nested",
            "/repo/nested",
            "/repo/nested",
            "/repo/nested/.git",
            Running,
            40,
        );
        add_session(
            &mut browser,
            "unmapped",
            "/repo/unmapped",
            "/not-registered",
            "/repo/.git",
            Running,
            50,
        );
        let result = annotations(&browser, &history);
        assert_eq!(
            result
                .iter()
                .map(|s| s.session.title.as_str())
                .collect::<Vec<_>>(),
            ["waiting", "error", "new-running", "old-running", "idle"]
        );
        assert_eq!(result[0].label.as_deref(), Some("main"));
        assert_eq!(result[2].label.as_deref(), Some("feature"));
        browser.query = "does not match".into();
        browser.folder = crate::browser::FolderFilter::Unknown;
        assert_eq!(result, annotations(&browser, &history));
        let repo = browser
            .repositories
            .get_mut(std::path::Path::new("/repo/.git"))
            .unwrap();
        repo.worktrees[1].head = Some("older".into());
        repo.worktrees[1].branch = None;
        assert!(
            annotations(&browser, &history)
                .iter()
                .all(|a| a.label.is_none())
        );
        assert!(
            annotations(&browser, &history)
                .iter()
                .filter(|a| a.root == std::path::Path::new("/worktree"))
                .all(|a| a.oid == "older")
        );
        let mut archived = browser
            .all()
            .into_iter()
            .find(|s| s.title == "waiting")
            .unwrap();
        archived.archived = true;
        archived.updated_at += 1;
        browser.apply(Update::Page {
            source: 0,
            generation: browser.generation,
            sessions: vec![archived],
            warnings: vec![],
        });
        assert!(
            !annotations(&browser, &history)
                .iter()
                .any(|a| a.session.title == "waiting")
        );
        browser.include_archived = true;
        assert!(
            annotations(&browser, &history)
                .iter()
                .any(|a| a.session.title == "waiting")
        );

        let repo = browser
            .repositories
            .get_mut(std::path::Path::new("/repo/.git"))
            .unwrap();
        repo.worktrees.push(crate::git::Worktree {
            path: "/other-worktree".into(),
            ..repo.worktrees[1].clone()
        });
        let result = annotations(&browser, &history);
        let detached = result.iter().find(|a| a.session.title == "error").unwrap();
        assert_eq!(detached.label.as_deref(), Some("detached  /worktree"));
    }

    #[tokio::test]
    async fn branch_labels_follow_live_activity_in_their_worktrees() {
        use crate::git::{RefKind, RefLabel};
        use ratatui::style::Color;
        let (mut browser, mut history) = fixture().await;
        let running = add_session(
            &mut browser,
            "running",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Running,
            1,
        );
        let waiting = add_session(
            &mut browser,
            "waiting",
            "/repo/src",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Waiting {
                input: true,
                approval: false,
            },
            2,
        );
        add_session(
            &mut browser,
            "feature",
            "/worktree",
            "/worktree",
            "/repo/.git",
            RuntimeStatus::Running,
            3,
        );
        history.set_worktrees(
            browser.repositories.get(std::path::Path::new("/repo/.git")),
            &browser,
        );
        history.set_references(BTreeMap::from([(
            "head".into(),
            [
                (RefKind::Local, "main"),
                (RefKind::Local, "feature"),
                (RefKind::Local, "unattached"),
                (RefKind::Remote, "origin/main"),
                (RefKind::Tag, "main"),
            ]
            .into_iter()
            .map(|(kind, name)| RefLabel {
                kind,
                name: name.into(),
            })
            .collect(),
        )]));
        let mut view = Presentation {
            width: Some(80),
            ..Default::default()
        };
        let color = |view: &Presentation, text: &str| {
            view.rows
                .iter()
                .filter_map(|row| match row {
                    Row::References { line, .. } => Some(&line.spans),
                    _ => None,
                })
                .flatten()
                .find(|span| span.content == text)
                .and_then(|span| span.style.fg)
        };
        view.sync(&browser, &history);
        assert_eq!(color(&view, "[main]"), Some(Color::Rgb(255, 165, 0)));
        assert_eq!(
            color(&view, "feature"),
            Some(crate::activity_animation::RUNNING)
        );
        assert_eq!(color(&view, "◇"), Some(crate::git_render::WORKTREE_COLOR));
        assert_eq!(
            color(&view, "[unattached]"),
            Some(crate::git_render::BRANCH_COLOR)
        );
        assert_eq!(color(&view, "[remote: origin/main]"), Some(Color::Cyan));
        assert_eq!(color(&view, "[tag: main]"), Some(Color::Yellow));

        browser.sources[0]
            .live
            .insert(waiting, RuntimeStatus::Unloaded);
        view.sync(&browser, &history);
        assert_eq!(
            color(&view, "[main]"),
            Some(crate::activity_animation::RUNNING)
        );
        browser.sources[0]
            .live
            .insert(running.clone(), RuntimeStatus::Idle);
        view.sync(&browser, &history);
        assert_eq!(color(&view, "[main]"), Some(Color::Rgb(255, 255, 170)));
        browser.sources[0]
            .live
            .insert(running, RuntimeStatus::Unloaded);
        view.sync(&browser, &history);
        assert_eq!(
            color(&view, "[main]"),
            Some(crate::git_render::BRANCH_COLOR)
        );
    }

    #[tokio::test]
    async fn reference_reflow_preserves_sessions_and_graph_lanes() {
        use crate::git::{RefKind, RefLabel};
        let (mut browser, mut history) = fixture().await;
        browser
            .repositories
            .get_mut(std::path::Path::new("/repo/.git"))
            .unwrap()
            .worktrees[0]
            .branch = Some("refs/heads/feature/branch".into());
        let key = add_session(
            &mut browser,
            "attached",
            "/repo/src",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let mut view = Presentation {
            width: Some(40),
            ..Default::default()
        };
        view.sync(&browser, &history);
        view.navigate(Movement::Down, &mut history);
        assert_eq!(view.session().unwrap().session.key, key);

        history.set_references(BTreeMap::from([(
            "head".into(),
            vec![RefLabel {
                kind: RefKind::Local,
                name: "feature/branch".into(),
            }],
        )]));
        view.sync(&browser, &history);
        assert_eq!(view.session().unwrap().session.key, key);
        assert!(view.range(2).contains(&1));
        assert!(
            matches!(&view.rows[1], Row::References { anchor: 0, line, .. } if line.to_string() == "[feature/branch]")
        );
        assert_eq!(history.continuation_spans(0)[0].content, "│");

        view.width = Some(10);
        view.sync(&browser, &history);
        assert!(view.selected > 2);
        assert_eq!(view.session().unwrap().session.key, key);

        view.navigate(Movement::Home, &mut history);
        let mut range = view.range(2);
        for _ in 0..view.rows.len() {
            view.navigate(Movement::Down, &mut history);
            let next = view.range(2);
            assert!(range.end >= next.start);
            range = next;
            if view.session().is_some() {
                break;
            }
        }
        assert_eq!(view.session().unwrap().session.key, key);
        assert!(range.contains(&view.selected));
    }

    #[tokio::test]
    async fn live_reordering_head_movement_and_removal_preserve_identity_and_geometry() {
        let (mut browser, mut history) = fixture().await;
        let first = add_session(
            &mut browser,
            "first",
            "/repo/src",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Running,
            1,
        );
        let second = add_session(
            &mut browser,
            "second",
            "/worktree",
            "/worktree",
            "/repo/.git",
            RuntimeStatus::Idle,
            2,
        );
        let original = history.rows.clone();
        let revision = history.revision();
        let allocation = history.rows.as_ptr();
        let mut view = Presentation::default();
        view.sync(&browser, &history);
        assert!(!is_last_session(&view, 0));
        assert!(is_last_session(&view, 1));
        view.navigate(Movement::Down, &mut history);
        assert_eq!(view.session().unwrap().session.key, first);
        view.top = view.selected;
        browser.sources[0].live.insert(
            second,
            RuntimeStatus::Waiting {
                approval: false,
                input: true,
            },
        );
        view.sync(&browser, &history);
        assert_eq!(view.session().unwrap().session.key, first);
        assert_eq!(view.top, view.selected);
        let Row::Session { annotation, .. } = view.rows[view.selected] else {
            panic!("expected selected session")
        };
        assert!(is_last_session(&view, annotation));
        browser
            .repositories
            .get_mut(std::path::Path::new("/repo/.git"))
            .unwrap()
            .worktrees[0]
            .head = Some("older".into());
        view.sync(&browser, &history);
        assert_eq!(view.session().unwrap().session.key, first);
        assert_eq!(view.anchor(), Some(1));
        // Each commit now owns a single session, so both branches terminate.
        assert!(is_last_session(&view, 0));
        assert!(is_last_session(&view, 1));
        browser.sources[0]
            .live
            .insert(first, RuntimeStatus::Unloaded);
        view.sync(&browser, &history);
        assert!(view.session().is_none());
        assert_eq!(view.selection, Some(Selection::Commit("older".into())));
        assert_eq!(history.rows, original);
        assert_eq!(history.rows.as_ptr(), allocation);
        assert_eq!(history.revision(), revision);
        assert!(!history.needs_poll());
        browser.sources[0].live.clear();
        view.sync(&browser, &history);
        assert_eq!(view.rows.len(), history.rows.len());
    }

    #[tokio::test]
    async fn session_heavy_pages_follow_and_unloaded_anchors() {
        let (mut browser, mut history) = fixture().await;
        for i in 0..12 {
            add_session(
                &mut browser,
                &format!("session-{i}"),
                "/repo",
                "/repo",
                "/repo/.git",
                RuntimeStatus::Running,
                i,
            );
        }
        let mut view = Presentation::default();
        view.sync(&browser, &history);
        history.page.set(4);
        view.navigate(Movement::PageDown, &mut history);
        assert_eq!(view.selected, 4);
        assert!(view.session().is_some());
        assert!(view.range(4).contains(&view.selected));
        let range = view.range(4);
        let Row::Session { annotation, .. } = view.rows[range.end - 1] else {
            panic!("expected a clipped session group")
        };
        assert!(!is_last_session(&view, annotation));
        assert!(is_last_session(&view, 11));
        view.navigate(Movement::End, &mut history);
        assert_eq!(view.selection, Some(Selection::Commit("older".into())));
        view.navigate(Movement::Up, &mut history);
        assert!(view.session().is_some());
        view.navigate(Movement::Home, &mut history);
        assert_eq!(view.selected, 0);
        view.navigate(Movement::Down, &mut history);
        history.following = true;
        view.sync(&browser, &history);
        assert_eq!(view.selected, 0);
        browser
            .repositories
            .get_mut(std::path::Path::new("/repo/.git"))
            .unwrap()
            .worktrees[0]
            .head = Some("not-loaded".into());
        view.sync(&browser, &history);
        assert_eq!(view.rows.len(), 2);
    }
}
