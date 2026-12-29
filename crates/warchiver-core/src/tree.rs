//! View-model for the archive browser: flat/filtered list or collapsible tree.
//! Pure logic (no UI types) so it is unit-tested and reusable by the file manager.

use crate::entry::{Entry, EntryKind};
use crate::safety::is_path_safe;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone)]
pub struct Row {
    /// Full path inside the archive (selection key).
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub kind: EntryKind,
    /// Path would be rejected by the sanitiser (shown with a warning badge).
    pub suspicious: bool,
}

fn clean(p: &str) -> String {
    p.replace('\\', "/").trim_matches('/').to_string()
}

pub fn build_rows(entries: &[Entry], expanded: &HashSet<String>, filter: &str, flat: bool) -> Vec<Row> {
    let needle = filter.to_lowercase();
    if flat || !needle.is_empty() {
        let mut rows: Vec<Row> = entries
            .iter()
            .filter(|e| needle.is_empty() || e.path.to_lowercase().contains(&needle))
            .map(|e| {
                let p = clean(&e.path);
                let name = p.rsplit('/').next().unwrap_or(&p).to_string();
                Row {
                    suspicious: !is_path_safe(&e.path),
                    path: p, name, depth: 0,
                    is_dir: e.kind == EntryKind::Dir, expanded: false,
                    size: e.size, modified: e.modified, kind: e.kind,
                }
            })
            .collect();
        rows.sort_by(|a, b| a.path.cmp(&b.path));
        return rows;
    }
    // tree: key by component vectors so children stay contiguous under their parent
    let mut nodes: BTreeMap<Vec<String>, Row> = BTreeMap::new();
    for e in entries {
        let p = clean(&e.path);
        if p.is_empty() {
            continue;
        }
        let comps: Vec<String> = p.split('/').filter(|c| !c.is_empty()).map(String::from).collect();
        for i in 1..comps.len() {
            let key = comps[..i].to_vec();
            nodes.entry(key.clone()).or_insert_with(|| Row {
                path: key.join("/"), name: key[i - 1].clone(), depth: i - 1, is_dir: true,
                expanded: false, size: None, modified: None, kind: EntryKind::Dir,
                suspicious: key.iter().any(|c| c == ".."),
            });
        }
        let is_dir = e.kind == EntryKind::Dir;
        let row = Row {
            path: comps.join("/"),
            name: comps[comps.len() - 1].clone(),
            depth: comps.len() - 1,
            is_dir, expanded: false,
            size: e.size, modified: e.modified, kind: e.kind,
            suspicious: !is_path_safe(&e.path),
        };
        nodes.insert(comps, row);
    }
    nodes
        .into_iter()
        .filter(|(k, _)| (1..k.len()).all(|i| expanded.contains(&k[..i].join("/"))))
        .map(|(_, mut r)| {
            r.expanded = r.is_dir && expanded.contains(&r.path);
            r
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn e(p: &str, k: EntryKind) -> Entry {
        Entry::new(p, k)
    }
    #[test]
    fn tree_collapses_and_expands() {
        let es = [e("a/b/c.txt", EntryKind::File), e("a.txt", EntryKind::File), e("z", EntryKind::File)];
        let mut open = HashSet::new();
        let names = |v: &[Row]| v.iter().map(|r| r.path.clone()).collect::<Vec<_>>();
        assert_eq!(names(&build_rows(&es, &open, "", false)), ["a", "a.txt", "z"]);
        open.insert("a".to_string());
        assert_eq!(names(&build_rows(&es, &open, "", false)), ["a", "a/b", "a.txt", "z"]);
        open.insert("a/b".to_string());
        assert_eq!(build_rows(&es, &open, "", false)[2].depth, 2);
    }
    #[test]
    fn filter_is_flat_and_flags_hostile() {
        let es = [e("x/Readme.md", EntryKind::File), e("../evil", EntryKind::File)];
        let r = build_rows(&es, &HashSet::new(), "e", false);
        assert_eq!(r.len(), 2);
        assert!(r.iter().any(|r| r.suspicious));
    }
}
