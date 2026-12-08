#[path = "support/git_graph_fixtures.rs"]
mod fixtures;
#[path = "support/git_graph_oracle.rs"]
mod oracle;
use tracr::{
    git_layout::{Builder, layout},
    git_render::{BRIDGE, WORKING_CHANGES_NODE, render},
};
use unicode_width::UnicodeWidthChar;

#[test]
fn all_glyphs_are_single_terminal_cells() {
    for c in "●│─╭╮╰╯├┤→←┊".chars().chain([BRIDGE, WORKING_CHANGES_NODE]) {
        assert_eq!(c.width(), Some(1), "{c}");
    }
}

#[test]
fn working_changes_spur_preserves_neighboring_lanes() {
    use tracr::{
        git::{GraphRow, GraphSpan},
        git_render::working_changes_connection,
    };
    let row = |graph: &str| GraphRow {
        graph: graph.into(),
        graph_spans: vec![GraphSpan {
            text: graph.into(),
            color: Some(36),
        }],
        stash: None,
        oid: Some("head".into()),
        parents: Vec::new(),
        subject: String::new(),
    };
    let mut anchor = row("│   ●   │");
    let connection = |anchor: &GraphRow| -> String {
        working_changes_connection(anchor)
            .into_iter()
            .map(|span| span.text)
            .collect()
    };
    assert_eq!(connection(&anchor), "│     ○ │");
    anchor.parents.push("parent".into());
    assert_eq!(connection(&anchor), "│   ├─○ │");
}

#[test]
fn corpus_and_every_prefix_preserve_displayed_topology() {
    for (name, commits) in fixtures::fixtures() {
        let full = render(&layout(&commits).unwrap());
        for len in 0..=commits.len() {
            let model = layout(&commits[..len]).unwrap();
            let graph = render(&model);
            oracle::check(&commits[..len], &model, &graph).unwrap_or_else(|e| {
                panic!(
                    "{name}/{len}: {e}\n{}",
                    graph
                        .rows
                        .iter()
                        .chain(graph.boundary.iter())
                        .map(|r| r.text())
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            });
            assert_eq!(graph.rows, full.rows[..graph.rows.len()], "{name}/{len}");
            assert_eq!(graph, render(&model));
            for (oid, pos) in &graph.positions {
                assert_eq!(full.positions[oid], *pos);
            }
        }
    }
}

#[test]
fn large_prefixes_keep_styled_rows_and_positions() {
    let commits = fixtures::wide(600, 8);
    let full = render(&layout(&commits).unwrap());
    for count in [128, 256, 512] {
        let model = layout(&commits[..count]).unwrap();
        let graph = render(&model);
        oracle::check(&commits[..count], &model, &graph).unwrap();
        assert_eq!(graph.rows, full.rows[..graph.rows.len()]);
        for (oid, pos) in &graph.positions {
            assert_eq!(full.positions[oid], *pos);
        }
    }
}

#[test]
fn oracle_rejects_missing_edges_false_joins_and_wrong_mapping() {
    let (_, commits) = fixtures::fixtures()
        .into_iter()
        .find(|(n, _)| *n == "crossing")
        .unwrap();
    let model = layout(&commits).unwrap();
    let graph = render(&model);
    assert!(graph.rows.iter().any(|r| r.text().contains(BRIDGE)));
    let mut broken = graph.clone();
    for row in &mut broken.rows {
        for span in &mut row.spans {
            span.text = span.text.replace(BRIDGE, "├");
        }
    }
    assert!(oracle::check(&commits, &model, &broken).is_err());
    let mut broken = graph.clone();
    broken.rows[1].spans.clear();
    assert!(oracle::check(&commits, &model, &broken).is_err());
    let mut broken = graph;
    *broken.positions.values_mut().next().unwrap() = 999;
    assert!(oracle::check(&commits, &model, &broken).is_err());
}

#[test]
#[ignore = "local release performance probe"]
fn rendering_cost_probe() {
    for (count, width) in [(128, 4), (512, 4), (2048, 4), (10000, 4), (2048, 128)] {
        let commits = fixtures::wide(count, width);
        let model = layout(&commits).unwrap();
        let mut times = Vec::new();
        for _ in 0..7 {
            let start = std::time::Instant::now();
            let graph = render(std::hint::black_box(&model));
            times.push(start.elapsed());
            std::hint::black_box(graph);
        }
        times.sort();
        let graph = render(&model);
        let storage: usize = graph
            .rows
            .iter()
            .chain(graph.boundary.iter())
            .map(|r| {
                std::mem::size_of_val(r)
                    + r.spans
                        .iter()
                        .map(|s| std::mem::size_of_val(s) + s.text.len())
                        .sum::<usize>()
            })
            .sum();
        println!(
            "commits={count} lanes={width} rows={} width={} median={:?} row_bytes={storage} (excludes capacity, OIDs, map, model)",
            graph.rows.len() + usize::from(graph.boundary.is_some()),
            graph.width,
            times[3]
        );
    }
}

#[test]
fn generated_dags_preserve_every_edge_and_boundary() {
    let mut seed = 0x12345678u64;
    for case in 0..128 {
        let commits: Vec<_> = (0..20)
            .map(|i| {
                let mut parents = Vec::new();
                for p in i + 1..24 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    if seed >> 60 < 3 {
                        parents.push(p.to_string());
                    }
                }
                if case % 2 == 0 {
                    parents.reverse();
                }
                tracr::git_layout::Commit {
                    oid: i.to_string(),
                    parents,
                }
            })
            .collect();
        let mut spine = std::collections::HashSet::new();
        let mut next = Some(commits[case % commits.len()].oid.as_str());
        while let Some(oid) = next {
            spine.insert(oid.to_owned());
            next = commits
                .iter()
                .find(|c| c.oid == oid)
                .and_then(|c| c.parents.first())
                .map(String::as_str);
        }
        let mut pinned = tracr::git_layout::Builder::with_mainline(spine.clone());
        for commit in &commits {
            pinned.append(commit).unwrap();
        }
        let pinned_full = render(&pinned.into_layout());
        for count in [1, 4, 12, 20] {
            let mut pinned = tracr::git_layout::Builder::with_mainline(spine.clone());
            for commit in &commits[..count] {
                pinned.append(commit).unwrap();
            }
            let model = pinned.into_layout();
            let graph = render(&model);
            oracle::check(&commits[..count], &model, &graph)
                .unwrap_or_else(|e| panic!("pinned case {case}, prefix {count}: {e}"));
            assert_eq!(graph.rows, pinned_full.rows[..graph.rows.len()]);
        }
        let full = render(&layout(&commits).unwrap());
        for count in [1, 4, 12, 20] {
            let model = layout(&commits[..count]).unwrap();
            let graph = render(&model);
            oracle::check(&commits[..count], &model, &graph)
                .unwrap_or_else(|e| panic!("case {case}, prefix {count}: {e}"));
            assert_eq!(graph.rows, full.rows[..graph.rows.len()]);
        }
    }
}

#[test]
fn compact_linear_rows_and_shared_merge_forks() {
    let cases = fixtures::fixtures();
    let (_, linear) = cases.iter().find(|(name, _)| *name == "linear").unwrap();
    let linear = render(&layout(linear).unwrap());
    assert_eq!(linear.rows.len(), 5); // four commits and the root's separation row
    assert_eq!(linear.width, 1);
    assert!(linear.boundary.is_none());
    let (_, octopus) = cases.iter().find(|(name, _)| *name == "octopus").unwrap();
    let graph = render(&layout(octopus).unwrap());
    assert!(!graph.rows.iter().any(|r| r.text().contains(BRIDGE)));
    assert_eq!(graph.rows[2].text(), "│   ├←──╮");
    assert_eq!(graph.rows[3].text(), "│   │   ├←──╮");
    let (_, disconnected) = cases
        .iter()
        .find(|(name, _)| *name == "disconnected")
        .unwrap();
    let graph = render(&layout(disconnected).unwrap());
    assert_eq!(graph.rows[2].text(), "");
    assert!(graph.rows[2].oid.is_none());
}

#[test]
fn mainline_join_arrow_points_toward_newer_side_branch() {
    let (_, commits) = fixtures::fixtures()
        .into_iter()
        .find(|(name, _)| *name == "merge")
        .unwrap();
    let [merge, side, main, root] = commits.as_slice() else {
        panic!("expected four commits in the merge fixture");
    };
    let mut builder =
        Builder::with_mainline([merge, main, root].map(|commit| commit.oid.clone()).into());
    for commit in [merge, side, main, root] {
        builder.append(commit).unwrap();
    }
    let graph = render(builder.snapshot());
    let root_position = graph.positions[root.oid.as_str()];
    assert_eq!(graph.rows[root_position - 1].text(), "├──→╯");
    oracle::check(&commits, builder.snapshot(), &graph).unwrap();
}

#[test]
fn cancellation_interrupts_wide_routing_without_returning_partial_output() {
    let commits = fixtures::wide(600, 128);
    let model = layout(&commits).unwrap();
    let checks = std::cell::Cell::new(0);
    let result = tracr::git_render::render_cancellable(&model, || {
        checks.set(checks.get() + 1);
        checks.get() > 40
    });
    assert!(result.is_none());
    assert_eq!(checks.get(), 41);
}

#[test]
fn reference_and_session_rows_preserve_topology_across_every_fixture_and_prefix() {
    use tracr::{
        git::GraphRow,
        git_render::RenderedRow,
        git_sessions::{CommitSection, Row, compose_rows},
    };
    for (name, commits) in fixtures::fixtures() {
        for len in 1..=commits.len() {
            let commits = &commits[..len];
            let model = layout(commits).unwrap();
            let original = render(&model);
            let tails = original.commit_tail_ranges();
            let rows: Vec<_> = original
                .rows
                .iter()
                .chain(original.boundary.iter())
                .map(|r| GraphRow {
                    stash: None,
                    graph: r.text(),
                    graph_spans: r.spans.clone(),
                    oid: r.oid.as_ref().map(ToString::to_string),
                    parents: r
                        .oid
                        .as_ref()
                        .and_then(|oid| commits.iter().find(|c| c.oid == oid.as_ref()))
                        .map(|c| c.parents.clone())
                        .unwrap_or_default(),
                    subject: String::new(),
                })
                .collect();
            for count in [0, 1, 3, 8] {
                let session_oids: Vec<_> = commits
                    .iter()
                    .flat_map(|c| std::iter::repeat_n(c.oid.as_str(), count))
                    .collect();
                let reference_count = usize::from(count > 0) * 2;
                let sections = |_: &GraphRow, sessions: &[usize]| {
                    let heading = || ratatui::text::Line::from("[branch]");
                    match sessions {
                        [] => vec![],
                        [only] => vec![CommitSection::Checkout {
                            branch: None,
                            dirty_checkout: None,
                            heading: vec![heading(), heading()],
                            sessions: vec![*only],
                        }],
                        [first, rest @ ..] => vec![
                            CommitSection::Checkout {
                                branch: None,
                                dirty_checkout: None,
                                heading: vec![heading()],
                                sessions: vec![*first],
                            },
                            CommitSection::Checkout {
                                branch: None,
                                dirty_checkout: None,
                                heading: vec![heading()],
                                sessions: rest.to_vec(),
                            },
                        ],
                    }
                };
                let presented = compose_rows(&rows, &tails, &session_oids, sections);
                let final_group_len = count - usize::from(count > 1);
                let shared: usize = tails
                    .values()
                    .map(|tail| final_group_len.min(tail.len()))
                    .sum();
                assert_eq!(
                    presented.len(),
                    rows.len() + session_oids.len() + commits.len() * reference_count - shared
                );
                let mut graph = original.clone();
                graph.rows.clear();
                graph.positions.clear();
                graph.boundary = None;
                for row in presented {
                    let (spans, oid) = match row {
                        Row::WorkingChanges { .. } => unreachable!("fixture has no checkout"),
                        Row::Graph(i) => {
                            let row = &rows[i];
                            if let Some(oid) = &row.oid {
                                graph
                                    .positions
                                    .insert(oid.as_str().into(), graph.rows.len());
                            }
                            if i == original.rows.len() {
                                // Open ancestry stays a separate, final boundary.
                                graph.boundary = original.boundary.clone();
                                continue;
                            }
                            (row.graph_spans.clone(), row.oid.as_deref().map(Into::into))
                        }
                        Row::Session {
                            anchor,
                            connector,
                            annotation,
                            ..
                        } => {
                            assert!(connector.is_none_or(|i| i < original.rows.len()));
                            if count > 1 && annotation % count == 0 {
                                assert!(connector.is_none());
                            }
                            (
                                connector
                                    .map(|i| rows[i].graph_spans.clone())
                                    .unwrap_or_else(|| {
                                        tracr::git_render::annotation_continuation(&rows[anchor])
                                    }),
                                None,
                            )
                        }
                        Row::References { anchor, .. } => (
                            tracr::git_render::annotation_continuation(&rows[anchor]),
                            None,
                        ),
                    };
                    graph.rows.push(RenderedRow { spans, oid });
                }
                oracle::check(commits, &model, &graph)
                    .unwrap_or_else(|e| panic!("{name}/{len}/{count}: {e}"));
            }
        }
    }
}

#[test]
fn pinned_mainline_preserves_topology_and_every_prefix() {
    use std::collections::HashSet;
    use tracr::git_layout::{Builder, LaneColor};
    for (name, commits) in fixtures::fixtures() {
        for tip in &commits {
            let mut spine = HashSet::new();
            let mut next = Some(tip.oid.as_str());
            while let Some(oid) = next {
                spine.insert(oid.to_owned());
                next = commits
                    .iter()
                    .find(|c| c.oid == oid)
                    .and_then(|c| c.parents.first())
                    .map(String::as_str);
            }
            let mut builder = Builder::with_mainline(spine.clone());
            for commit in &commits {
                builder.append(commit).unwrap();
            }
            let full = render(&builder.into_layout());
            let mut builder = Builder::with_mainline(spine.clone());
            for (i, commit) in commits.iter().enumerate() {
                builder.append(commit).unwrap();
                let model = builder.snapshot();
                let graph = render(model);
                oracle::check(&commits[..=i], model, &graph).unwrap_or_else(|error| {
                    panic!(
                        "{name}/{} prefix {i}: {error}\n{}",
                        tip.oid,
                        graph
                            .rows
                            .iter()
                            .chain(graph.boundary.iter())
                            .map(|r| format!("{} {:?}", r.text(), r.oid))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                });
                assert_eq!(
                    graph.rows,
                    full.rows[..graph.rows.len()],
                    "{name}/{}",
                    tip.oid
                );
                for row in &model.rows {
                    assert_eq!(row.node.column == 0, spine.contains(row.node.oid.as_ref()));
                    assert_eq!(row.node.color == LaneColor::Cyan, row.node.column == 0);
                    for lane in row.incoming.iter().chain(&row.outgoing) {
                        assert_eq!(lane.color == LaneColor::Cyan, lane.column == 0);
                    }
                }
            }
        }
    }
}
