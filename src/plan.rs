//! Deciding, per file, what differs and which way it should go.
use crate::merge::Merge;
use crate::scan::{Listing, Meta};
use crate::util::under;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Push,
    Pull,
    /// Write the merged text to both machines.
    Merge,
    DeleteLocal,
    DeleteRemote,
    /// Not decided yet (a conflict), or nothing possible (a file here, a folder there).
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NewLocal,
    NewRemote,
    ChangedLocal,
    ChangedRemote,
    /// Differs, with no sync history to tell who changed it.
    Differs,
    Conflict,
    DeletedRemote,
    DeletedLocal,
    /// Deleted on one machine, modified on the other.
    DeleteConflict,
    TypeMismatch,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::NewLocal => "new here",
            Status::NewRemote => "new there",
            Status::ChangedLocal => "changed here",
            Status::ChangedRemote => "changed there",
            Status::Differs => "differs",
            Status::Conflict => "CONFLICT",
            Status::DeletedRemote => "deleted there",
            Status::DeletedLocal => "deleted here",
            Status::DeleteConflict => "CONFLICT del",
            Status::TypeMismatch => "file vs folder",
        }
    }
    pub fn is_conflict(self) -> bool {
        matches!(self, Status::Conflict | Status::DeleteConflict | Status::TypeMismatch)
    }
    pub fn is_deletion(self) -> bool {
        matches!(self, Status::DeletedRemote | Status::DeletedLocal)
    }
}

#[derive(Clone, Debug)]
pub struct Change {
    pub path: String,
    pub local: Option<Meta>,
    pub remote: Option<Meta>,
    pub status: Status,
    pub suggested: Action,
    pub action: Action,
    pub selected: bool,
    /// Picks made so far for a conflict. Applied once the action is `Merge`.
    pub merged: Option<Merge>,
}

impl Change {
    pub fn valid(&self, a: Action) -> bool {
        match a {
            Action::Push => self.local.is_some() && self.status != Status::TypeMismatch,
            Action::Pull => self.remote.is_some() && self.status != Status::TypeMismatch,
            Action::Merge => self.merged.as_ref().is_some_and(|m| m.undecided() == 0),
            Action::DeleteLocal => self.local.is_some() && self.remote.is_none(),
            Action::DeleteRemote => self.remote.is_some() && self.local.is_none(),
            Action::None => true,
        }
    }
    /// Set an action if it is possible for this file, and select it.
    pub fn set(&mut self, a: Action) -> bool {
        if a != Action::None && self.valid(a) {
            self.action = a;
            self.selected = true;
            true
        } else {
            false
        }
    }
    pub fn reset(&mut self) {
        self.action = self.suggested;
        self.selected = default_selected(self.status, self.suggested);
    }
    /// A conflict nobody has decided yet.
    pub fn unresolved(&self) -> bool {
        self.status.is_conflict() && self.action == Action::None
    }
    /// Bytes this change sends over the network.
    pub fn bytes(&self) -> u64 {
        match self.action {
            Action::Push => self.local.as_ref().map_or(0, |m| m.size),
            Action::Pull => self.remote.as_ref().map_or(0, |m| m.size),
            Action::Merge => self.merged.as_ref().and_then(Merge::text).map_or(0, |t| t.len() as u64),
            _ => 0,
        }
    }
}

fn default_selected(status: Status, suggested: Action) -> bool {
    suggested != Action::None && !status.is_conflict() && !status.is_deletion()
}

fn newer(l: &Meta, r: &Meta) -> Action {
    if r.mtime > l.mtime { Action::Pull } else { Action::Push }
}

/// All folders that contain at least one listed file.
fn dirs_of(list: &Listing) -> HashSet<String> {
    let mut d = HashSet::new();
    for p in list.keys() {
        let mut s = p.as_str();
        while let Some(i) = s.rfind('/') {
            s = &s[..i];
            if !d.insert(s.to_string()) {
                break;
            }
        }
    }
    d
}

/// True if some parent folder of `p` is a file in `list`.
fn under_file(p: &str, list: &Listing) -> bool {
    let mut s = p;
    while let Some(i) = s.rfind('/') {
        s = &s[..i];
        if list.contains_key(s) {
            return true;
        }
    }
    false
}

/// Compare both listings against the last-sync baseline. Paths in `same_content`
/// have identical bytes despite different timestamps. Returns only what differs.
pub fn compute(
    local: &Listing,
    remote: &Listing,
    baseline: &BTreeMap<String, BTreeMap<String, Meta>>,
    me: &str,
    peer: &str,
    same_content: &HashSet<String>,
) -> Vec<Change> {
    let ldirs = dirs_of(local);
    let rdirs = dirs_of(remote);
    let mut paths: Vec<&String> = local.keys().chain(remote.keys()).collect();
    paths.sort();
    paths.dedup();
    let mut out = vec![];
    for p in paths {
        let l = local.get(p);
        let r = remote.get(p);
        let base = baseline.get(p);
        let lb = base.and_then(|b| b.get(me));
        let rb = base.and_then(|b| b.get(peer));
        let lchanged = |m: &Meta| lb.is_none_or(|b| !b.same_as(m));
        let rchanged = |m: &Meta| rb.is_none_or(|b| !b.same_as(m));

        let blocked =
            (l.is_some() && (rdirs.contains(p) || under_file(p, remote))) || (r.is_some() && (ldirs.contains(p) || under_file(p, local)));
        let (status, suggested) = if blocked {
            (Status::TypeMismatch, Action::None)
        } else {
            match (l, r) {
                (Some(l), Some(r)) => {
                    if l.same_as(r) || same_content.contains(p) {
                        continue;
                    }
                    if lb.is_some() && rb.is_some() {
                        match (lchanged(l), rchanged(r)) {
                            (true, false) => (Status::ChangedLocal, Action::Push),
                            (false, true) => (Status::ChangedRemote, Action::Pull),
                            (true, true) => (Status::Conflict, Action::None),
                            (false, false) => (Status::Differs, newer(l, r)),
                        }
                    } else {
                        (Status::Differs, newer(l, r))
                    }
                }
                (Some(l), None) => match rb {
                    // present there at the last sync, so it was deleted there
                    Some(_) if !lchanged(l) => (Status::DeletedRemote, Action::DeleteLocal),
                    Some(_) => (Status::DeleteConflict, Action::None),
                    None => (Status::NewLocal, Action::Push),
                },
                (None, Some(r)) => match lb {
                    Some(_) if !rchanged(r) => (Status::DeletedLocal, Action::DeleteRemote),
                    Some(_) => (Status::DeleteConflict, Action::None),
                    None => (Status::NewRemote, Action::Pull),
                },
                (None, None) => continue,
            }
        };
        out.push(Change {
            path: p.clone(),
            local: l.cloned(),
            remote: r.cloned(),
            status,
            suggested,
            action: suggested,
            selected: default_selected(status, suggested),
            merged: None,
        });
    }
    out
}

/// Record every file under `item` that now matches on both machines, keep the old
/// record for files that still differ, and forget files gone from both.
pub fn update_baseline(
    baseline: &mut BTreeMap<String, BTreeMap<String, Meta>>,
    item: &str,
    local: &Listing,
    remote: &Listing,
    me: &str,
    peer: &str,
    same_content: &HashSet<String>,
) {
    baseline.retain(|p, _| !under(p, item) || local.contains_key(p) || remote.contains_key(p));
    for (p, l) in local {
        if let Some(r) = remote.get(p)
            && (l.same_as(r) || same_content.contains(p))
        {
            baseline.insert(p.clone(), BTreeMap::from([(me.to_string(), l.clone()), (peer.to_string(), r.clone())]));
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// A folder covering `visible[first..last]`.
    Dir {
        path: String,
        depth: usize,
        first: usize,
        last: usize,
        collapsed: bool,
    },
    File {
        idx: usize,
        depth: usize,
    },
}

/// Folder tree of the `visible` changes (sorted by path); `collapsed` holds folder
/// paths relative to `root`.
pub fn rows(changes: &[Change], root: &str, visible: &[usize], collapsed: &HashSet<String>) -> Vec<Row> {
    let mut out = vec![];
    let rel: Vec<(usize, Vec<&str>)> = visible
        .iter()
        .map(|&i| {
            let p = changes[i].path.as_str();
            let r = if p == root {
                p.rsplit('/').next().unwrap_or(p)
            } else {
                p.strip_prefix(root).map(|s| s.trim_start_matches('/')).unwrap_or(p)
            };
            (i, r.split('/').collect())
        })
        .collect();
    build(&rel, 0, 0, rel.len(), "", collapsed, &mut out);
    out
}

fn build(rel: &[(usize, Vec<&str>)], depth: usize, lo: usize, hi: usize, prefix: &str, collapsed: &HashSet<String>, out: &mut Vec<Row>) {
    let mut i = lo;
    while i < hi {
        let segs = &rel[i].1;
        if segs.len() == depth + 1 {
            out.push(Row::File { idx: rel[i].0, depth });
            i += 1;
            continue;
        }
        // group consecutive entries sharing this folder segment
        let name = segs[depth];
        let mut j = i;
        while j < hi && rel[j].1.len() > depth + 1 && rel[j].1[depth] == name {
            j += 1;
        }
        let path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
        let is_collapsed = collapsed.contains(&path);
        out.push(Row::Dir { path: path.clone(), depth, first: i, last: j, collapsed: is_collapsed });
        if !is_collapsed {
            build(rel, depth + 1, i, j, &path, collapsed, out);
        }
        i = j;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(size: u64, mtime: i64) -> Meta {
        Meta { kind: 'f', size, mtime, link: String::new() }
    }
    fn list(v: &[(&str, Meta)]) -> Listing {
        v.iter().map(|(p, m)| (p.to_string(), m.clone())).collect()
    }
    fn base(v: &[(&str, Meta, Meta)]) -> BTreeMap<String, BTreeMap<String, Meta>> {
        v.iter()
            .map(|(p, l, r)| (p.to_string(), BTreeMap::from([("me".to_string(), l.clone()), ("peer".to_string(), r.clone())])))
            .collect()
    }
    fn one(c: &[Change], p: &str) -> (Status, Action, bool) {
        let x = c.iter().find(|x| x.path == p).unwrap_or_else(|| panic!("{p} missing"));
        (x.status, x.action, x.selected)
    }
    fn plan(l: &Listing, r: &Listing, b: &BTreeMap<String, BTreeMap<String, Meta>>) -> Vec<Change> {
        compute(l, r, b, "me", "peer", &HashSet::new())
    }

    #[test]
    fn identical_files_are_hidden() {
        let l = list(&[("a/x", f(1, 10))]);
        assert!(plan(&l, &l.clone(), &BTreeMap::new()).is_empty());
    }

    #[test]
    fn identical_content_with_different_times_is_hidden() {
        let l = list(&[("a/x", f(1, 10))]);
        let r = list(&[("a/x", f(1, 20))]);
        let same = HashSet::from(["a/x".to_string()]);
        assert!(compute(&l, &r, &BTreeMap::new(), "me", "peer", &same).is_empty());
    }

    #[test]
    fn new_files_go_to_the_other_side() {
        let c = plan(&list(&[("a/x", f(1, 10))]), &list(&[("a/y", f(1, 10))]), &BTreeMap::new());
        assert_eq!(one(&c, "a/x"), (Status::NewLocal, Action::Push, true));
        assert_eq!(one(&c, "a/y"), (Status::NewRemote, Action::Pull, true));
    }

    #[test]
    fn without_history_newer_wins() {
        let c = plan(&list(&[("x", f(1, 10)), ("y", f(1, 30))]), &list(&[("x", f(2, 20)), ("y", f(2, 20))]), &BTreeMap::new());
        assert_eq!(one(&c, "x"), (Status::Differs, Action::Pull, true));
        assert_eq!(one(&c, "y"), (Status::Differs, Action::Push, true));
    }

    #[test]
    fn with_history_the_changed_side_wins_even_if_older() {
        let b = base(&[("x", f(1, 10), f(1, 10)), ("y", f(1, 10), f(1, 10))]);
        // x changed here but with an OLDER timestamp (e.g. restored from a backup): still push
        let c = plan(&list(&[("x", f(5, 5)), ("y", f(1, 10))]), &list(&[("x", f(1, 10)), ("y", f(9, 3))]), &b);
        assert_eq!(one(&c, "x"), (Status::ChangedLocal, Action::Push, true));
        assert_eq!(one(&c, "y"), (Status::ChangedRemote, Action::Pull, true));
    }

    #[test]
    fn both_changed_is_a_conflict_and_not_selected() {
        let b = base(&[("x", f(1, 10), f(1, 10))]);
        let c = plan(&list(&[("x", f(2, 30))]), &list(&[("x", f(3, 20))]), &b);
        assert_eq!(one(&c, "x"), (Status::Conflict, Action::None, false));
        assert!(c[0].unresolved());
        let mut x = c[0].clone();
        assert!(!x.set(Action::Merge), "nothing merged yet");
        assert!(x.set(Action::Push) && !x.unresolved());
        x.reset();
        assert!(x.unresolved() && !x.selected);
    }

    #[test]
    fn deletions_are_proposed_but_never_preselected() {
        let b = base(&[("gone-there", f(1, 10), f(1, 10)), ("gone-here", f(1, 10), f(1, 10))]);
        let c = plan(&list(&[("gone-there", f(1, 10))]), &list(&[("gone-here", f(1, 10))]), &b);
        assert_eq!(one(&c, "gone-there"), (Status::DeletedRemote, Action::DeleteLocal, false));
        assert_eq!(one(&c, "gone-here"), (Status::DeletedLocal, Action::DeleteRemote, false));
    }

    #[test]
    fn deleted_on_one_side_modified_on_other_is_a_conflict() {
        let b = base(&[("x", f(1, 10), f(1, 10)), ("y", f(1, 10), f(1, 10))]);
        let c = plan(&list(&[("x", f(2, 20))]), &list(&[("y", f(2, 20))]), &b);
        assert_eq!(one(&c, "x"), (Status::DeleteConflict, Action::None, false));
        assert_eq!(one(&c, "y"), (Status::DeleteConflict, Action::None, false));
    }

    #[test]
    fn file_vs_folder_cannot_be_synced() {
        let c = plan(&list(&[("a/b", f(1, 1))]), &list(&[("a/b/c", f(1, 1))]), &BTreeMap::new());
        assert_eq!(one(&c, "a/b"), (Status::TypeMismatch, Action::None, false));
        assert_eq!(one(&c, "a/b/c"), (Status::TypeMismatch, Action::None, false));
        let mut x = c.iter().find(|x| x.path == "a/b").unwrap().clone();
        assert!(!x.set(Action::Push) && !x.set(Action::Pull));
    }

    #[test]
    fn only_valid_actions_can_be_set() {
        let mut c = plan(&list(&[("x", f(1, 1))]), &Listing::new(), &BTreeMap::new()).remove(0);
        assert!(!c.set(Action::Pull));
        assert!(!c.set(Action::DeleteRemote));
        assert!(c.set(Action::DeleteLocal) && c.action == Action::DeleteLocal && c.selected);
        assert!(c.set(Action::Push));
        c.reset();
        assert_eq!((c.action, c.selected), (Action::Push, true));
    }

    #[test]
    fn baseline_records_matching_files_only_under_the_item() {
        let mut b = base(&[("a/old", f(1, 1), f(1, 1)), ("other/z", f(1, 1), f(1, 1)), ("a/keep", f(1, 1), f(1, 1))]);
        let l = list(&[("a/x", f(1, 5)), ("a/keep", f(2, 2))]);
        let r = list(&[("a/x", f(1, 5)), ("a/keep", f(3, 3))]);
        update_baseline(&mut b, "a", &l, &r, "me", "peer", &HashSet::new());
        assert!(b.contains_key("a/x"), "matching file recorded");
        assert!(!b.contains_key("a/old"), "gone from both: forgotten");
        assert_eq!(b["a/keep"]["me"], f(1, 1), "still differs: old record kept");
        assert!(b.contains_key("other/z"), "other items untouched");
    }

    #[test]
    fn full_cycle_new_then_delete() {
        // 1st sync: file only here -> pushed; baseline records it on both
        let mut b = BTreeMap::new();
        let l = list(&[("d/f", f(1, 1))]);
        update_baseline(&mut b, "d", &l, &l, "me", "peer", &HashSet::new());
        // later the other machine deletes it: proposal is to delete here (unselected)
        let c = plan(&l, &Listing::new(), &b);
        assert_eq!(one(&c, "d/f"), (Status::DeletedRemote, Action::DeleteLocal, false));
    }

    #[test]
    fn tree_rows_and_collapse() {
        let l = list(&[("p/a/1", f(1, 1)), ("p/a/2", f(1, 1)), ("p/b", f(1, 1)), ("p/c/d/3", f(1, 1))]);
        let c = plan(&l, &Listing::new(), &BTreeMap::new());
        let vis: Vec<usize> = (0..c.len()).collect();
        let r = rows(&c, "p", &vis, &HashSet::new());
        let shape: Vec<String> = r
            .iter()
            .map(|x| match x {
                Row::Dir { path, depth, .. } => format!("{depth}D:{path}"),
                Row::File { idx, depth } => format!("{depth}F:{}", c[*idx].path),
            })
            .collect();
        assert_eq!(shape, ["0D:a", "1F:p/a/1", "1F:p/a/2", "0F:p/b", "0D:c", "1D:c/d", "2F:p/c/d/3"]);
        let r = rows(&c, "p", &vis, &HashSet::from(["c".to_string()]));
        assert_eq!(r.len(), 5);
        assert!(matches!(r[0], Row::Dir { first: 0, last: 2, .. }));
    }

    #[test]
    fn single_file_item_row() {
        let c = plan(&list(&[("notes.md", f(1, 1))]), &Listing::new(), &BTreeMap::new());
        let r = rows(&c, "notes.md", &[0], &HashSet::new());
        assert_eq!(r, vec![Row::File { idx: 0, depth: 0 }]);
    }
}
