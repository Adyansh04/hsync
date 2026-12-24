use crate::engine::ItemScan;
use crate::plan::{Action, Change, Row, rows};
use crate::util::under;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Selected,
    Push,
    Pull,
    Delete,
    Conflicts,
}

impl Filter {
    pub fn next(self) -> Self {
        match self {
            Filter::All => Filter::Selected,
            Filter::Selected => Filter::Push,
            Filter::Push => Filter::Pull,
            Filter::Pull => Filter::Delete,
            Filter::Delete => Filter::Conflicts,
            Filter::Conflicts => Filter::All,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Filter::All => "all",
            Filter::Selected => "marked",
            Filter::Push => "push",
            Filter::Pull => "pull",
            Filter::Delete => "deletions",
            Filter::Conflicts => "conflicts",
        }
    }

    fn keep(self, c: &Change) -> bool {
        match self {
            Filter::All => true,
            Filter::Selected => c.selected,
            Filter::Push => c.selected && c.action == Action::Push,
            Filter::Pull => c.selected && c.action == Action::Pull,
            Filter::Delete => c.status.is_deletion() || matches!(c.action, Action::DeleteLocal | Action::DeleteRemote),
            Filter::Conflicts => c.status.is_conflict(),
        }
    }
}

/// The change list of one tracked item, as shown in the right pane.
pub struct View {
    pub root: String,
    pub changes: Vec<Change>,
    pub warnings: Vec<String>,
    pub collapsed: HashSet<String>,
    pub filter: Filter,
    pub search: String,
    pub visible: Vec<usize>,
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub offset: usize,
}

impl View {
    pub fn new(root: &str, scan: ItemScan) -> View {
        let mut v = View {
            root: root.to_string(),
            changes: scan.changes,
            warnings: scan.warnings,
            collapsed: HashSet::new(),
            filter: Filter::All,
            search: String::new(),
            visible: vec![],
            rows: vec![],
            cursor: 0,
            offset: 0,
        };
        v.rebuild();
        v
    }

    /// Take over what the user set up before a rescan: choices for files that are still the
    /// same, folds, filter, search and the cursor. Returns the files whose picks had to go
    /// because they changed.
    pub fn restore(&mut self, old: View) -> Vec<String> {
        let at = old.rows.get(old.cursor).map(|r| old.path_of(r));
        let mut dropped = vec![];
        let mut before = old.changes.into_iter().peekable();
        for c in &mut self.changes {
            while before.next_if(|o| o.path < c.path).is_some() {}
            let Some(o) = before.next_if(|o| o.path == c.path) else { continue };
            if (&o.local, &o.remote, o.status) == (&c.local, &c.remote, c.status) {
                (c.action, c.selected, c.merged) = (o.action, o.selected, o.merged);
            } else if o.merged.is_some() {
                dropped.push(o.path);
            }
        }
        (self.collapsed, self.filter, self.search) = (old.collapsed, old.filter, old.search);
        (self.cursor, self.offset) = (old.cursor, old.offset);
        self.rebuild();
        if let Some(path) = at {
            self.go_to(&path);
        }
        dropped
    }

    fn path_of(&self, row: &Row) -> String {
        match row {
            Row::File { idx, .. } => self.changes[*idx].path.clone(),
            Row::Dir { path, .. } => format!("{}/{path}", self.root),
        }
    }

    /// Put the cursor on `path`, or else on the first change inside it.
    pub fn go_to(&mut self, path: &str) -> bool {
        let find = |fits: &dyn Fn(&str) -> bool| self.rows.iter().position(|r| fits(&self.path_of(r)));
        let row = find(&|p| p == path).or_else(|| find(&|p| under(p, path)));
        self.cursor = row.unwrap_or(self.cursor);
        row.is_some()
    }

    /// Move on to the next conflict without a decision, unfolding the folders it is in.
    pub fn next_conflict(&mut self) -> bool {
        let start = match self.rows.get(self.cursor) {
            Some(Row::File { idx, .. }) => idx + 1,
            Some(Row::Dir { first, .. }) => self.visible[*first],
            None => return false,
        };
        let open = |i: &&usize| self.changes[**i].unresolved();
        let next = self.visible.iter().filter(open).find(|i| **i >= start).or_else(|| self.visible.iter().find(open));
        let Some(path) = next.map(|&i| self.changes[i].path.clone()) else { return false };
        self.collapsed.retain(|dir| !under(&path, &format!("{}/{dir}", self.root)));
        self.rebuild();
        self.go_to(&path)
    }

    pub fn change_mut(&mut self, path: &str) -> Option<&mut Change> {
        let i = self.changes.binary_search_by(|c| c.path.as_str().cmp(path)).ok()?;
        Some(&mut self.changes[i])
    }

    pub fn rebuild(&mut self) {
        let needle = self.search.to_lowercase();
        self.visible = (0..self.changes.len())
            .filter(|&i| {
                let c = &self.changes[i];
                self.filter.keep(c) && (needle.is_empty() || c.path.to_lowercase().contains(&needle))
            })
            .collect();
        self.rows = rows(&self.changes, &self.root, &self.visible, &self.collapsed);
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    /// Change indices under the cursor: one file, or everything inside a folder row.
    pub fn targets(&self) -> Vec<usize> {
        match self.rows.get(self.cursor) {
            Some(Row::File { idx, .. }) => vec![*idx],
            Some(Row::Dir { first, last, .. }) => self.visible[*first..*last].to_vec(),
            None => vec![],
        }
    }

    /// Select all of `idx`, or unselect them if they already are.
    pub fn toggle(&mut self, idx: &[usize]) {
        let all = idx.iter().all(|&i| self.changes[i].selected || self.changes[i].action == Action::None);
        for &i in idx {
            let c = &mut self.changes[i];
            c.selected = !all && c.action != Action::None;
        }
        self.rebuild();
    }

    pub fn toggle_fold(&mut self, path: String) {
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path);
        }
        self.rebuild();
    }

    pub fn fold_all(&mut self) {
        if self.collapsed.is_empty() {
            self.collapsed = self
                .rows
                .iter()
                .filter_map(|r| match r {
                    Row::Dir { path, depth: 0, .. } => Some(path.clone()),
                    _ => None,
                })
                .collect();
        } else {
            self.collapsed.clear();
        }
        self.cursor = 0;
        self.rebuild();
    }

    pub fn selected(&self) -> impl Iterator<Item = &Change> {
        self.changes.iter().filter(|c| c.selected && c.action != Action::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::Merge;
    use crate::plan::{Status, compute};
    use crate::scan::{Listing, Meta};
    use std::collections::BTreeMap;

    fn scan(files: &[(&str, i64)]) -> ItemScan {
        let meta = |mtime| Meta { kind: 'f', size: 1, mtime, link: String::new() };
        let local: Listing = files.iter().map(|(p, t)| (p.to_string(), meta(*t))).collect();
        let (remote, same) = (Listing::new(), HashSet::new());
        let changes = compute(&local, &remote, &BTreeMap::new(), "me", "peer", &same);
        ItemScan { changes, warnings: vec![], local, remote, same }
    }

    #[test]
    fn a_rescan_keeps_choices_for_unchanged_files() {
        let mut old = View::new("p", scan(&[("p/a/1", 1), ("p/a/2", 1), ("p/b", 1), ("p/c", 1)]));
        old.toggle(&[0, 2]);
        old.toggle(&[0, 2]);
        old.toggle(&[1]);
        for path in ["p/b", "p/c"] {
            old.change_mut(path).unwrap().merged = Some(Merge::new(None, "x\n", "y\n"));
        }
        assert!(old.go_to("p/c"));

        let mut new = View::new("p", scan(&[("p/0", 1), ("p/a/2", 1), ("p/b", 2), ("p/c", 1)]));
        assert_eq!(new.restore(old), ["p/b"], "changed since: its picks are gone");
        assert!(!new.change_mut("p/a/2").unwrap().selected);
        assert!(new.change_mut("p/b").unwrap().merged.is_none() && new.change_mut("p/c").unwrap().merged.is_some());
        assert_eq!(new.targets(), [3], "the cursor is still on p/c");
    }

    #[test]
    fn next_conflict_goes_round_and_unfolds() {
        let mut v = View::new("p", scan(&[("p/a/1", 1), ("p/a/2", 1), ("p/b/3", 1), ("p/c", 1)]));
        assert!(!v.next_conflict());
        for i in [1, 2] {
            (v.changes[i].status, v.changes[i].action) = (Status::Conflict, Action::None);
        }
        v.fold_all();
        for want in [1, 2, 1] {
            assert!(v.next_conflict());
            assert_eq!(v.targets(), [want]);
        }
    }

    #[test]
    fn the_cursor_stays_near_when_its_row_is_gone() {
        let mut old = View::new("p", scan(&[("p/a", 1), ("p/b", 1), ("p/c", 1)]));
        old.cursor = 1;
        let mut new = View::new("p", scan(&[("p/a", 1), ("p/c", 1)]));
        new.restore(old);
        assert_eq!(new.cursor, 1);
        assert!(new.go_to("p") && new.cursor == 0, "a folder leads to its first change");
        assert!(!new.go_to("elsewhere"));
    }
}
