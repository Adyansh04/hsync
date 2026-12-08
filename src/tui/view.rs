use crate::engine::ItemScan;
use crate::plan::{Action, Change, Row, rows};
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
            Filter::Selected => "selected",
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
