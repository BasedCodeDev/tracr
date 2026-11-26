use crate::domain::{RuntimeStatus, SessionKey, SessionSummary};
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

pub(crate) fn layout<'a, T>(
    items: &'a [T],
    describe: impl Fn(&'a T) -> (&'a SessionSummary, RuntimeStatus, Option<&'a Path>),
    overrides: &BTreeMap<SessionKey, bool>,
) -> Vec<Row> {
    let items: Vec<_> = items.iter().map(describe).collect();
    if !items
        .iter()
        .any(|(session, _, _)| session.subagent.is_some())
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
        .map(|(i, (session, _, _))| (&session.key, i))
        .collect();
    let parents: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, (session, _, root))| {
            let parent = *indices.get(&session.parent_key()?)?;
            (parent != i && root.is_some() && *root == items[parent].2).then_some(parent)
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
    let mut ordered = Vec::new();
    let mut stack = roots.iter().rev().copied().collect::<Vec<_>>();
    let mut active: Vec<_> = items
        .iter()
        .map(|(_, status, _)| {
            matches!(
                status,
                RuntimeStatus::Running | RuntimeStatus::Waiting { .. }
            )
        })
        .collect();
    while let Some(index) = stack.pop() {
        ordered.push(index);
        stack.extend(children[index].iter().rev().copied());
    }
    let mut reachable = vec![false; items.len()];
    let mut expand = vec![false; items.len()];
    for index in ordered.into_iter().rev() {
        reachable[index] = true;
        expand[index] = overrides
            .get(&items[index].0.key)
            .copied()
            .unwrap_or_else(|| children[index].iter().any(|&child| active[child]));
        if let Some(parent) = parents[index] {
            active[parent] |= active[index];
        }
    }
    let mut visible = Vec::new();
    let mut stack: Vec<_> = roots.into_iter().rev().map(|index| (index, 0)).collect();
    while let Some((index, depth)) = stack.pop() {
        visible.push(Row {
            index,
            depth,
            group: Group {
                count: children[index].len(),
                expanded: expand[index],
            },
        });
        if expand[index] {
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
