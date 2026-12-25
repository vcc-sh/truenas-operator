//! The holding-reference graph over kinds, shared by `build.rs` and its test.

use std::collections::{BTreeMap, BTreeSet};

/// A cycle among holding references, as the kinds along it with the first repeated at the end
/// (`["Group", "User", "Group"]`), or `None`. `edges` maps a kind to the kinds its holding
/// references name.
///
/// A kind that refers to itself (a `Dataset` under a `Dataset`) is not a cycle: the resources
/// form a tree, and a resource never waits on itself.
pub fn holding_cycle(edges: &BTreeMap<String, BTreeSet<String>>) -> Option<Vec<String>> {
    fn visit(
        kind: &str,
        edges: &BTreeMap<String, BTreeSet<String>>,
        path: &mut Vec<String>,
        done: &mut BTreeSet<String>,
    ) -> Option<Vec<String>> {
        if let Some(at) = path.iter().position(|k| k == kind) {
            let mut cycle = path[at..].to_vec();
            cycle.push(kind.to_string());
            return Some(cycle);
        }
        if done.contains(kind) {
            return None;
        }
        path.push(kind.to_string());
        for target in edges.get(kind).into_iter().flatten() {
            if target != kind
                && let Some(cycle) = visit(target, edges, path, done)
            {
                return Some(cycle);
            }
        }
        path.pop();
        done.insert(kind.to_string());
        None
    }

    let mut done = BTreeSet::new();
    edges
        .keys()
        .find_map(|kind| visit(kind, edges, &mut Vec::new(), &mut done))
}
