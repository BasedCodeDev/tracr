use crate::domain::{SessionKey, SessionSummary};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub count: usize,
    pub expanded: bool,
}

impl Group {
    pub fn disclosure(self) -> &'static str {
        if self.expanded { "▾" } else { "▸" }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Row {
    pub index: usize,
    pub depth: usize,
    pub group: Group,
}

impl Row {
    pub fn indent(self) -> usize {
        self.depth * 4
    }

    pub fn in_family(self) -> bool {
        self.depth > 0 || self.group.count > 0
    }
}

pub(crate) fn layout<'a, T>(
    items: &'a [T],
    describe: impl Fn(&'a T) -> (&'a SessionSummary, Option<&'a Path>),
    overrides: &BTreeMap<SessionKey, bool>,
) -> Vec<Row> {
    layout_with(items, describe, overrides, |child, parent| {
        child.is_some() && child == parent
    })
}

/// All sessions here already belong to the same filtered workspace result set.
pub(crate) fn workspace_layout(items: &[SessionSummary]) -> Vec<Row> {
    layout_with(
        items,
        |session| (session, None),
        &BTreeMap::new(),
        |_, _| true,
    )
}

fn layout_with<'a, T>(
    items: &'a [T],
    describe: impl Fn(&'a T) -> (&'a SessionSummary, Option<&'a Path>),
    overrides: &BTreeMap<SessionKey, bool>,
    related_roots: impl Fn(Option<&Path>, Option<&Path>) -> bool,
) -> Vec<Row> {
    let items: Vec<_> = items.iter().map(describe).collect();
    if !items
        .iter()
        .any(|(session, _)| session.subagent.is_some() || session.attached_to_thread_id.is_some())
    {
        return (0..items.len())
            .map(|index| Row {
                index,
                ..Row::default()
            })
            .collect();
    }
    let indices: BTreeMap<_, _> = items
        .iter()
        .enumerate()
        .map(|(i, (session, _))| (&session.key, i))
        .collect();
    let parents: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, (session, root))| {
            let parent = *indices.get(&session.display_parent_key()?)?;
            (parent != i && related_roots(*root, items[parent].1)).then_some(parent)
        })
        .collect();
    let mut children = vec![Vec::new(); items.len()];
    let mut roots = Vec::new();
    for (i, parent) in parents.iter().enumerate() {
        if let Some(parent) = parent {
            children[*parent].push(i);
        } else {
            roots.push(i);
        }
    }
    let mut reachable = vec![false; items.len()];
    let mut stack = roots.clone();
    while let Some(index) = stack.pop() {
        reachable[index] = true;
        stack.extend(children[index].iter().copied());
    }
    let mut visible = Vec::new();
    let mut stack: Vec<_> = roots.into_iter().rev().map(|index| (index, 0)).collect();
    while let Some((index, depth)) = stack.pop() {
        let has_children = !children[index].is_empty();
        let expanded = has_children && overrides.get(&items[index].0.key).copied().unwrap_or(true);
        visible.push(Row {
            index,
            depth,
            group: Group {
                count: children[index].len(),
                expanded,
            },
        });
        if expanded {
            stack.extend(
                children[index]
                    .iter()
                    .rev()
                    .map(|&child| (child, depth + 1)),
            );
        }
    }
    // A cyclic or otherwise malformed lineage must leave every affected session accessible.
    visible.extend(reachable.iter().enumerate().filter_map(|(index, seen)| {
        (!seen).then_some(Row {
            index,
            ..Row::default()
        })
    }));
    visible
}

pub(crate) fn tree_prefixes(depths: &[usize]) -> Vec<String> {
    tree_prefixes_with_padding(depths, "")
}

pub(crate) fn activity_tree_prefixes(depths: &[usize]) -> Vec<String> {
    // Allow four cells per level, matching the Sessions list.
    tree_prefixes_with_padding(depths, " ")
}

fn tree_prefixes_with_padding(depths: &[usize], padding: &str) -> Vec<String> {
    let mut later_sibling = vec![false; depths.len()];
    let mut sibling_depths = Vec::new();
    for (index, &depth) in depths.iter().enumerate().rev() {
        while sibling_depths
            .last()
            .is_some_and(|sibling| *sibling > depth)
        {
            sibling_depths.pop();
        }
        later_sibling[index] = sibling_depths.last() == Some(&depth);
        if !later_sibling[index] {
            sibling_depths.push(depth);
        }
    }
    let mut ancestors = Vec::new();
    depths
        .iter()
        .enumerate()
        .map(|(index, &depth)| {
            ancestors.resize(depth + 1, false);
            ancestors[depth] = later_sibling[index];
            let mut prefix = String::new();
            if depth > 0 {
                for &continues in ancestors.iter().take(depth.min(20)).skip(1) {
                    prefix.push_str(padding);
                    prefix.push_str(if continues { "│  " } else { "   " });
                }
                prefix.push_str(padding);
                prefix.push_str(if later_sibling[index] {
                    "├─ "
                } else {
                    "└─ "
                });
            }
            prefix
        })
        .collect()
}
