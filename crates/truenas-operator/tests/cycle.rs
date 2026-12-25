//! The build's check that holding references cannot deadlock a delete (`build/cycle.rs`).

use std::collections::{BTreeMap, BTreeSet};

#[path = "../build/cycle.rs"]
mod cycle;

fn graph(edges: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<String>> {
    edges
        .iter()
        .map(|(from, to)| (from.to_string(), to.iter().map(|t| t.to_string()).collect()))
        .collect()
}

#[test]
fn a_tree_of_references_has_no_cycle() {
    let edges = graph(&[
        ("SmbShare", &["Dataset"]),
        ("Snapshot", &["Dataset"]),
        ("ReplicationTask", &["Dataset", "SnapshotTask"]),
        ("SnapshotTask", &["Dataset"]),
        ("User", &["Group"]),
    ]);
    assert_eq!(cycle::holding_cycle(&edges), None);
}

#[test]
fn a_kind_under_itself_is_not_a_cycle() {
    let edges = graph(&[("Dataset", &["Dataset"]), ("SmbShare", &["Dataset"])]);
    assert_eq!(cycle::holding_cycle(&edges), None);
}

#[test]
fn two_kinds_holding_each_other_are_named() {
    // The overlay's own case, were `Group.users` to hold.
    let edges = graph(&[("Group", &["User"]), ("User", &["Group"])]);
    assert_eq!(
        cycle::holding_cycle(&edges),
        Some(vec!["Group".into(), "User".into(), "Group".into()])
    );
}

#[test]
fn a_longer_cycle_is_found_behind_a_kind_that_leads_into_it() {
    let edges = graph(&[("A", &["B"]), ("B", &["C"]), ("C", &["D"]), ("D", &["B"])]);
    assert_eq!(
        cycle::holding_cycle(&edges),
        Some(vec!["B".into(), "C".into(), "D".into(), "B".into()])
    );
}
