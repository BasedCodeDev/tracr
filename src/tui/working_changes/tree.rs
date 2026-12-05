use super::{Extent, File, Group, clean, extent_label};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Section {
    Tracked,
    Untracked,
    Ignored,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum RowKey {
    Section(Section),
    Directory(Section, PathBuf),
    File(PathBuf),
    IgnoredFile(PathBuf),
}

impl RowKey {
    pub(super) fn heading(&self) -> bool {
        matches!(self, Self::Directory(..) | Self::Section(_))
    }
    fn initially_open(&self) -> bool {
        matches!(
            self,
            Self::Directory(Section::Tracked | Section::Untracked, _)
                | Self::Section(Section::Tracked | Section::Untracked)
        )
    }
}

pub(super) struct TreeRow {
    pub key: RowKey,
    pub file: Option<usize>,
    pub guide: String,
    pub title: String,
    pub changes: String,
}

pub(super) type Children = Result<Vec<(PathBuf, bool)>, String>;

#[derive(Default)]
pub(super) struct Tree {
    overrides: BTreeSet<RowKey>,
    pub inventory: BTreeMap<PathBuf, Children>,
    pub visible_ignored_dirs: BTreeSet<PathBuf>,
}

impl Tree {
    pub fn expanded(&self, key: &RowKey) -> bool {
        key.initially_open() != self.overrides.contains(key)
    }

    pub fn set_expanded(&mut self, key: &RowKey, open: bool) {
        if key.initially_open() != open {
            self.overrides.insert(key.clone());
        } else {
            self.overrides.remove(key);
        }
    }

    pub fn rows(&mut self, files: &[File]) -> Vec<TreeRow> {
        let mut tracked = Directory::default();
        let mut untracked = Directory::default();
        for (i, file) in files.iter().enumerate() {
            let dir = if file.patches.iter().any(|p| p.group != Group::Untracked) {
                &mut tracked
            } else {
                &mut untracked
            };
            dir.insert(i, file);
        }
        let mut visible = BTreeSet::new();
        let mut rows = Vec::new();
        for (section, label, dir) in [
            (Section::Tracked, "Tracked", tracked),
            (Section::Untracked, "Untracked", untracked),
            (Section::Ignored, "Ignored", Directory::default()),
        ] {
            let key = RowKey::Section(section);
            let expanded = self.expanded(&key);
            rows.push(TreeRow {
                key,
                file: None,
                guide: String::new(),
                title: heading(label, expanded),
                changes: String::new(),
            });
            if expanded {
                if section == Section::Ignored {
                    self.ignored(Path::new(""), 0, files, &mut visible, &mut rows);
                } else {
                    dir.emit(files, section, Path::new(""), 0, self, &mut rows);
                }
            }
        }
        self.visible_ignored_dirs = visible;
        rows
    }

    fn ignored(
        &self,
        parent: &Path,
        depth: usize,
        files: &[File],
        visible: &mut BTreeSet<PathBuf>,
        rows: &mut Vec<TreeRow>,
    ) {
        visible.insert(parent.to_owned());
        let entries = match self.inventory.get(parent) {
            Some(Ok(entries)) => entries,
            status => {
                let message = match status {
                    Some(Err(error)) => error.as_str(),
                    _ => "Loading…",
                };
                rows.last_mut()
                    .unwrap()
                    .title
                    .push_str(&format!(" · {message}"));
                return;
            }
        };
        for (path, directory) in entries {
            // Status can report D and !! for a staged deletion whose ignored
            // copy still exists. The changed row already represents that file.
            if !directory && files.binary_search_by(|file| file.path.cmp(path)).is_ok() {
                continue;
            }
            let name = clean(Path::new(path.file_name().unwrap_or_default()));
            let (key, title, changes) = if *directory {
                let key = RowKey::Directory(Section::Ignored, path.clone());
                let title = heading(&format!("{name}/"), self.expanded(&key));
                (key, title, String::new())
            } else {
                (RowKey::IgnoredFile(path.clone()), name, "—".to_string())
            };
            let expanded = *directory && self.expanded(&key);
            rows.push(TreeRow {
                key,
                file: None,
                guide: "  ".repeat(depth),
                title,
                changes,
            });
            if expanded {
                self.ignored(path, depth + 1, files, visible, rows);
            }
        }
    }
}

fn heading(name: &str, expanded: bool) -> String {
    format!("{} {name}", if expanded { '▾' } else { '▸' })
}

#[derive(Default)]
struct Directory {
    children: BTreeMap<PathBuf, Directory>,
    files: Vec<usize>,
    count: usize,
    add: u64,
    del: u64,
    binary: usize,
    other: usize,
}

impl Directory {
    fn insert(&mut self, index: usize, file: &File) {
        let mut dir = self;
        for part in file.path.parent().into_iter().flat_map(Path::components) {
            dir = dir.children.entry(part.as_os_str().into()).or_default();
            dir.count += 1;
            match file.extent {
                Extent::Lines(a, d) => {
                    dir.add += a;
                    dir.del += d;
                }
                Extent::Binary => dir.binary += 1,
                _ => dir.other += 1,
            }
        }
        dir.files.push(index);
    }

    fn emit(
        &self,
        files: &[File],
        section: Section,
        parent: &Path,
        depth: usize,
        tree: &Tree,
        rows: &mut Vec<TreeRow>,
    ) {
        for (name, child) in &self.children {
            let path = parent.join(name);
            let key = RowKey::Directory(section, path.clone());
            let expanded = tree.expanded(&key);
            let mut changes = format!("+{} −{}", child.add, child.del);
            if child.binary > 0 {
                changes += &format!(" · {} binary", child.binary);
            }
            if child.other > 0 {
                changes += &format!(" · {} other", child.other);
            }
            let title = heading(
                &format!(
                    "{}/ · {} {}",
                    clean(name),
                    child.count,
                    if child.count == 1 { "file" } else { "files" }
                ),
                expanded,
            );
            rows.push(TreeRow {
                key,
                file: None,
                guide: "  ".repeat(depth),
                title,
                changes,
            });
            if expanded {
                child.emit(files, section, &path, depth + 1, tree, rows);
            }
        }
        for (n, &i) in self.files.iter().enumerate() {
            let file = &files[i];
            let guide = if depth == 0 {
                String::new()
            } else {
                format!(
                    "{}{}",
                    "  ".repeat(depth - 1),
                    if n + 1 == self.files.len() {
                        "└─ "
                    } else {
                        "├─ "
                    }
                )
            };
            rows.push(TreeRow {
                key: RowKey::File(file.path.clone()),
                file: Some(i),
                guide,
                title: clean(Path::new(file.path.file_name().unwrap_or_default())),
                changes: extent_label(file),
            });
        }
    }
}
