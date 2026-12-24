//! Copies of synced text files. When a file is later changed on both machines, its copy is
//! the common version that a three-way merge starts from.
use crate::scan::{self, Meta};
use crate::side::{Peer, Side};
use crate::state;
use crate::util::{home, is_text};
use anyhow::Result;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const MAX_BYTES: u64 = 1 << 20;
/// Copies per sync, newest files first: those are the ones likely to be edited again.
const MAX_FILES: usize = 1000;

fn copy_of(path: &str) -> String {
    format!("{}/base/{path}", state::DIR)
}

/// Keep copies of files that were just synced. Best effort: a conflict in a file without
/// a copy can still be merged, only with more to pick by hand.
pub fn keep<'a>(synced: impl Iterator<Item = (&'a str, &'a Meta)>) {
    let mut files: Vec<_> = synced.filter(|(_, m)| m.kind == 'f' && m.size <= MAX_BYTES).collect();
    files.sort_by_key(|(_, m)| Reverse(m.mtime));
    for (path, meta) in files.into_iter().take(MAX_FILES) {
        let _ = keep_one(&home().join(path), &home().join(copy_of(path)), meta);
    }
}

fn keep_one(from: &Path, to: &Path, meta: &Meta) -> Result<()> {
    // Files only their owner can read (keys, passwords) get no second copy.
    if fs::metadata(from)?.permissions().mode() & 0o077 == 0 {
        return Ok(());
    }
    let bytes = fs::read(from)?;
    if bytes.len() as u64 != meta.size || !is_text(&bytes) {
        return Ok(());
    }
    DirBuilder::new().recursive(true).mode(0o700).create(to.parent().unwrap_or(to))?;
    fs::write(to, bytes)?;
    File::open(to)?.set_modified(UNIX_EPOCH + Duration::from_secs(meta.mtime.try_into()?))?;
    Ok(())
}

/// The text of `path` at the last sync, if either machine has a copy matching the baseline.
pub fn find(peer: &Peer, path: &str, baseline: &BTreeMap<String, Meta>) -> Option<String> {
    let copy = copy_of(path);
    [Side::Local, Side::Remote].into_iter().find_map(|side| {
        let meta = scan::stat(side, peer, std::slice::from_ref(&copy)).ok()?.remove(&copy)?;
        if !baseline.values().any(|b| b.same_as(&meta)) {
            return None;
        }
        String::from_utf8(scan::read_file(side, peer, &copy, MAX_BYTES).ok()?).ok()
    })
}

/// Drop this machine's copies for an item that is no longer tracked.
pub fn forget(item: &str) {
    let inside = Path::new(item).components().all(|c| matches!(c, Component::Normal(_)));
    if !item.is_empty() && inside {
        let copy: PathBuf = home().join(copy_of(item));
        let _ = fs::remove_dir_all(&copy).or_else(|_| fs::remove_file(&copy));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hsync-base-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn meta(size: u64) -> Meta {
        Meta { kind: 'f', size, mtime: 1_700_000_000, link: String::new() }
    }

    #[test]
    fn copies_text_with_its_timestamp() {
        let dir = temp("text");
        let (from, to) = (dir.join("a.md"), dir.join("base/x/a.md"));
        fs::write(&from, "hello\n").unwrap();
        fs::set_permissions(&from, fs::Permissions::from_mode(0o644)).unwrap();
        keep_one(&from, &to, &meta(6)).unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "hello\n");
        let mtime = fs::metadata(&to).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap();
        assert_eq!(mtime.as_secs(), 1_700_000_000);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn skips_private_binary_and_changed_files() {
        let dir = temp("skip");
        for (name, bytes, mode, size) in
            [("key", &b"secret"[..], 0o600, 6), ("bin", &b"a\0b"[..], 0o644, 3), ("edited", &b"longer now"[..], 0o644, 4)]
        {
            let (from, to) = (dir.join(name), dir.join("base").join(name));
            fs::write(&from, bytes).unwrap();
            fs::set_permissions(&from, fs::Permissions::from_mode(mode)).unwrap();
            keep_one(&from, &to, &meta(size)).unwrap();
            assert!(!to.exists(), "{name}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
