//! Sync state, stored identically on both machines: the tracked items and, per file,
//! what each machine had at the last sync (the baseline).
use crate::scan::Meta;
use crate::side::{Peer, Side, run};
use crate::util::now_secs;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DIR: &str = ".local/share/hsync";
const FILE: &str = ".local/share/hsync/state.json";

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct State {
    pub version: u32,
    pub updated_at: i64,
    /// tracked paths relative to $HOME
    pub items: Vec<String>,
    /// path -> hostname -> metadata when both machines last agreed on the file
    pub baseline: BTreeMap<String, BTreeMap<String, Meta>>,
}

fn parse(bytes: &[u8]) -> Option<State> {
    if bytes.is_empty() {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

impl State {
    /// Load both copies and use the newer one (they only differ if a save was interrupted).
    pub fn load(peer: &Peer) -> Result<State> {
        let local = std::fs::read(crate::util::home().join(FILE)).ok().and_then(|b| parse(&b));
        let out = run(Side::Remote, peer, &format!("cat {FILE} 2>/dev/null; exit 0"), &[], None)?;
        let remote = parse(&out.stdout);
        Ok(match (local, remote) {
            (Some(l), Some(r)) => {
                if r.updated_at > l.updated_at {
                    r
                } else {
                    l
                }
            }
            (Some(s), None) | (None, Some(s)) => s,
            (None, None) => State { version: 1, ..Default::default() },
        })
    }

    /// Re-read the saved state, apply `f` and save the result, so changes made by
    /// another hsync session in the meantime are kept.
    pub fn update<R>(peer: &Peer, f: impl FnOnce(&mut State) -> R) -> Result<(State, R)> {
        let mut state = State::load(peer)?;
        let r = f(&mut state);
        state.save(peer)?;
        Ok((state, r))
    }

    /// Write to both machines, atomically on each.
    pub fn save(&mut self, peer: &Peer) -> Result<()> {
        self.updated_at = now_secs();
        let json = serde_json::to_vec_pretty(self)?;
        let script = format!("mkdir -p {DIR} && cat > {FILE}.tmp && mv -f {FILE}.tmp {FILE}");
        for side in [Side::Local, Side::Remote] {
            let out = run(side, peer, &script, &[], Some(&json))?;
            if !out.ok {
                bail!("saving state failed: {}", out.stderr.trim());
            }
        }
        Ok(())
    }

    /// Track `path`, folding in any items inside it. Paths already covered are rejected.
    pub fn add_item(&mut self, path: &str) -> std::result::Result<String, String> {
        if let Some(parent) = self.items.iter().find(|i| crate::util::under(path, i)) {
            return Err(if parent == path {
                format!("{path} is already tracked")
            } else {
                format!("{path} is already covered by {parent}")
            });
        }
        let folded: Vec<String> = self.items.iter().filter(|i| crate::util::under(i, path)).cloned().collect();
        self.items.retain(|i| !crate::util::under(i, path));
        self.items.push(path.to_string());
        self.items.sort();
        Ok(if folded.is_empty() { format!("now tracking {path}") } else { format!("now tracking {path} (replaces {})", folded.join(", ")) })
    }

    pub fn remove_item(&mut self, path: &str) {
        self.items.retain(|i| i != path);
        self.baseline.retain(|p, _| !crate::util::under(p, path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_fold_items() {
        let mut s = State::default();
        assert!(s.add_item("a/b").is_ok());
        assert!(s.add_item("c").is_ok());
        assert_eq!(s.add_item("a/b").unwrap_err(), "a/b is already tracked");
        assert!(s.add_item("a/b/c").unwrap_err().contains("covered by a/b"));
        assert!(s.add_item("a").unwrap().contains("replaces a/b"));
        assert_eq!(s.items, vec!["a", "c"]);
        assert!(s.add_item("ab").is_ok()); // sibling with shared prefix is fine
        assert_eq!(s.items, vec!["a", "ab", "c"]);
    }

    #[test]
    fn remove_drops_baseline() {
        let mut s = State::default();
        s.add_item("a").unwrap();
        s.baseline.insert("a/x".into(), BTreeMap::new());
        s.baseline.insert("ab/x".into(), BTreeMap::new());
        s.remove_item("a");
        assert!(s.items.is_empty());
        assert!(s.baseline.contains_key("ab/x") && !s.baseline.contains_key("a/x"));
    }
}
