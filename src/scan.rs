//! File listings, stat, checksums and contents from either machine, via GNU find
//! and coreutils. All output is NUL-separated, so any file name is safe.
use crate::side::{Peer, Side, run};
use crate::util::split_nul;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    /// 'f' regular file, 'l' symlink
    pub kind: char,
    pub size: u64,
    /// Whole seconds; not every copy tool keeps sub-second precision.
    pub mtime: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub link: String,
}

impl Meta {
    /// rsync's quick check: same size and mtime, or for links the same target.
    pub fn same_as(&self, o: &Meta) -> bool {
        self.kind == o.kind && if self.kind == 'l' { self.link == o.link } else { self.size == o.size && self.mtime == o.mtime }
    }
}

pub type Listing = BTreeMap<String, Meta>;

pub struct ScanOut {
    pub files: Listing,
    pub warnings: Vec<String>,
}

const EMIT: &str = r"%p\0%y\0%s\0%T@\0%l\0";

/// Every file and symlink under the given paths, pruning excluded folder names.
/// Args: excludes... -- paths...
const SCAN: &str = r#"
prune=()
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
  [ ${#prune[@]} -gt 0 ] && prune+=(-o)
  prune+=(-name "$1"); shift
done
shift
for p in "$@"; do
  if [ -d "$p" ] && [ ! -L "$p" ]; then
    if [ ${#prune[@]} -gt 0 ]; then
      find "$p" -mindepth 1 \( -type d \( "${prune[@]}" \) \) -prune -o \( -type f -o -type l \) -printf 'EMIT'
    else
      find "$p" -mindepth 1 \( -type f -o -type l \) -printf 'EMIT'
    fi
  elif [ -f "$p" ] || [ -L "$p" ]; then
    find "$p" -maxdepth 0 -printf 'EMIT'
  fi
done
exit 0
"#;

/// Metadata for the NUL-separated paths on stdin; missing ones are left out.
const STAT: &str = r"find -files0-from - -maxdepth 0 \( -type f -o -type l \) -printf 'EMIT' 2>/dev/null; exit 0";

fn parse(out: &[u8], warnings: &mut Vec<String>) -> Listing {
    let fields = split_nul(out);
    let mut m = Listing::new();
    let mut bad = 0;
    for rec in fields.chunks(5) {
        if rec.len() < 5 {
            break;
        }
        let (Some(p), Some(t), Some(s), Some(tm), Some(l)) = (&rec[0], &rec[1], &rec[2], &rec[3], &rec[4]) else {
            bad += 1;
            continue;
        };
        let kind = if t == "l" { 'l' } else { 'f' };
        let mtime = tm.split('.').next().unwrap_or("0").parse().unwrap_or(0);
        let size = if kind == 'l' { 0 } else { s.parse().unwrap_or(0) };
        let link = if kind == 'l' { l.clone() } else { String::new() };
        m.insert(p.clone(), Meta { kind, size, mtime, link });
    }
    if bad > 0 {
        warnings.push(format!("{bad} file(s) with names that are not valid UTF-8 were skipped"));
    }
    m
}

fn stderr_warnings(side_name: &str, stderr: &str, warnings: &mut Vec<String>) {
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return;
    }
    let shown: Vec<String> = lines.iter().take(3).map(|l| l.replace("find: ", "")).collect();
    let more = if lines.len() > 3 { format!(" (+{} more)", lines.len() - 3) } else { String::new() };
    warnings.push(format!("{side_name}: {}{more}", shown.join("; ")));
}

pub fn scan(side: Side, peer: &Peer, side_name: &str, paths: &[String], excludes: &[String]) -> Result<ScanOut> {
    let mut args: Vec<String> = excludes.to_vec();
    args.push("--".into());
    args.extend(paths.iter().cloned());
    let out = run(side, peer, &SCAN.replace("EMIT", EMIT), &args, None)?;
    let mut warnings = vec![];
    stderr_warnings(side_name, &out.stderr, &mut warnings);
    if !out.ok {
        bail!("listing files on the {side_name} failed: {}", out.stderr.trim());
    }
    let files = parse(&out.stdout, &mut warnings);
    Ok(ScanOut { files, warnings })
}

pub fn stat(side: Side, peer: &Peer, paths: &[String]) -> Result<Listing> {
    let input = nul_join(paths);
    let out = run(side, peer, &STAT.replace("EMIT", EMIT), &[], Some(&input))?;
    if !out.ok {
        bail!("checking files failed: {}", out.stderr.trim());
    }
    Ok(parse(&out.stdout, &mut vec![]))
}

/// sha256 of each readable file.
pub fn hashes(side: Side, peer: &Peer, paths: &[String]) -> Result<HashMap<String, String>> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    let out = run(side, peer, "xargs -0 -r sha256sum -z --", &[], Some(&nul_join(paths)))?;
    let mut m = HashMap::new();
    for rec in split_nul(&out.stdout).into_iter().flatten() {
        if rec.len() > 66 && rec.as_bytes()[64] == b' ' {
            m.insert(rec[66..].to_string(), rec[..64].to_string());
        }
    }
    Ok(m)
}

/// First `limit` bytes of one file.
pub fn read_file(side: Side, peer: &Peer, path: &str, limit: u64) -> Result<Vec<u8>> {
    let out = run(side, peer, r#"head -c "$2" -- "$1""#, &[path.to_string(), limit.to_string()], None)?;
    if !out.ok {
        bail!("{}", out.stderr.trim());
    }
    Ok(out.stdout)
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Entries of one folder, relative to $HOME (`""` is $HOME itself).
pub fn list_dir(side: Side, peer: &Peer, rel: &str) -> Result<Vec<DirEntry>> {
    let script = r#"cd -- "${1:-.}" || exit 3; find . -mindepth 1 -maxdepth 1 -printf '%P\0%y\0%s\0'"#;
    let out = run(side, peer, script, &[rel.to_string()], None)?;
    if !out.ok {
        bail!("cannot open {}: {}", if rel.is_empty() { "~" } else { rel }, out.stderr.trim());
    }
    let mut v = vec![];
    for rec in split_nul(&out.stdout).chunks(3) {
        if let [Some(n), Some(t), Some(s)] = rec {
            v.push(DirEntry { name: n.clone(), is_dir: t == "d", size: s.parse().unwrap_or(0) });
        }
    }
    v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(v)
}

pub fn nul_join(paths: &[String]) -> Vec<u8> {
    let mut v = Vec::new();
    for p in paths {
        v.extend_from_slice(p.as_bytes());
        v.push(0);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_compare() {
        let f = |s, m| Meta { kind: 'f', size: s, mtime: m, link: String::new() };
        let l = |t: &str| Meta { kind: 'l', size: 0, mtime: 1, link: t.into() };
        assert!(f(1, 2).same_as(&f(1, 2)));
        assert!(!f(1, 2).same_as(&f(1, 3)));
        assert!(!f(1, 2).same_as(&f(2, 2)));
        assert!(l("a").same_as(&Meta { mtime: 99, ..l("a") }));
        assert!(!l("a").same_as(&l("b")));
        assert!(!f(0, 1).same_as(&l("")));
    }

    #[test]
    fn parse_records() {
        let out = b"d/a b\x00f\x0012\x001700000000.9\x00\x00d/ln\x00l\x007\x001700000001.0\x00target x\x00";
        let m = parse(out, &mut vec![]);
        assert_eq!(m["d/a b"], Meta { kind: 'f', size: 12, mtime: 1700000000, link: String::new() });
        assert_eq!(m["d/ln"].link, "target x");
        assert_eq!(m["d/ln"].size, 0);
    }
}
