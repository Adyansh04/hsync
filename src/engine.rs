use crate::config::Config;
use crate::plan::{self, Action, Change};
use crate::scan::{self, Listing};
use crate::side::{Peer, Side, run};
use crate::state::{self, State};
use crate::util::{home, human_size, stamp};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

pub struct Ctx {
    pub cfg: Config,
    pub peer: Peer,
    pub me: String,
}

impl Ctx {
    pub fn connect() -> Result<Ctx> {
        let cfg = Config::load()?;
        let me = crate::util::local_hostname();
        let peer = Peer::connect(&cfg, &me)?;
        Ok(Ctx { cfg, peer, me })
    }
    pub fn here(&self) -> String {
        self.cfg.name_of(&self.me)
    }
    pub fn there(&self) -> String {
        self.cfg.name_of(&self.peer.host)
    }
}

pub struct ItemScan {
    pub changes: Vec<Change>,
    pub warnings: Vec<String>,
    pub local: Listing,
    pub remote: Listing,
    pub same: HashSet<String>,
}

pub fn scan_item(ctx: &Ctx, item: &str, baseline: &BTreeMap<String, BTreeMap<String, scan::Meta>>) -> Result<ItemScan> {
    let paths = [item.to_string()];
    let ex = &ctx.cfg.exclude_dirs;
    let (here, there) = (ctx.here(), ctx.there());
    let (l, r) = std::thread::scope(|s| {
        let r = s.spawn(|| scan::scan(Side::Remote, &ctx.peer, &there, &paths, ex));
        let l = scan::scan(Side::Local, &ctx.peer, &here, &paths, ex);
        (l, r.join().expect("scan thread"))
    });
    let (l, r) = (l?, r?);
    let same = same_content(ctx, &l.files, &r.files)?;
    let changes = plan::compute(&l.files, &r.files, baseline, &ctx.me, &ctx.peer.host, &same);
    let mut warnings = l.warnings;
    warnings.extend(r.warnings);
    Ok(ItemScan { changes, warnings, local: l.files, remote: r.files, same })
}

/// Paths with equal size, different mtime and identical content.
fn same_content(ctx: &Ctx, l: &Listing, r: &Listing) -> Result<HashSet<String>> {
    let candidates: Vec<String> = l
        .iter()
        .filter_map(|(p, a)| {
            let b = r.get(p)?;
            (a.kind == 'f' && b.kind == 'f' && a.size == b.size && a.mtime != b.mtime && a.size <= ctx.cfg.hash_max_bytes)
                .then(|| p.clone())
        })
        .collect();
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }
    let (lh, rh) = std::thread::scope(|s| {
        let r = s.spawn(|| scan::hashes(Side::Remote, &ctx.peer, &candidates));
        (scan::hashes(Side::Local, &ctx.peer, &candidates), r.join().expect("hash thread"))
    });
    let (lh, rh) = (lh?, rh?);
    Ok(candidates.into_iter().filter(|p| matches!((lh.get(p), rh.get(p)), (Some(a), Some(b)) if a == b)).collect())
}

pub enum Progress {
    Phase(String),
    Transfer { percent: u8, rate: String },
}

#[derive(Default, Debug)]
pub struct Report {
    pub pushed: usize,
    pub pulled: usize,
    pub deleted_here: usize,
    pub deleted_there: usize,
    pub bytes: u64,
    pub backup: String,
    pub warnings: Vec<String>,
}

pub fn apply(ctx: &Ctx, changes: &[&Change], progress: &dyn Fn(Progress)) -> Result<Report> {
    progress(Progress::Phase("checking nothing changed since the scan".into()));
    check_unchanged(ctx, changes)?;

    let pick = |a: Action| -> Vec<String> { changes.iter().filter(|c| c.action == a).map(|c| c.path.clone()).collect() };
    let (push, pull, del_here, del_there) = (pick(Action::Push), pick(Action::Pull), pick(Action::DeleteLocal), pick(Action::DeleteRemote));
    let backup = format!("{}/backups/{}", state::DIR, stamp("%Y%m%d-%H%M%S"));
    let mut rep = Report { backup: backup.clone(), bytes: changes.iter().map(|c| c.bytes()).sum(), ..Default::default() };

    if !push.is_empty() {
        progress(Progress::Phase(format!("copying {} file(s) to {}", push.len(), ctx.there())));
        rsync(ctx, &push, true, &backup, progress, &mut rep.warnings)?;
        rep.pushed = push.len();
    }
    if !pull.is_empty() {
        progress(Progress::Phase(format!("copying {} file(s) from {}", pull.len(), ctx.there())));
        rsync(ctx, &pull, false, &backup, progress, &mut rep.warnings)?;
        rep.pulled = pull.len();
    }
    if !del_here.is_empty() {
        progress(Progress::Phase(format!("removing {} file(s) on {}", del_here.len(), ctx.here())));
        remove(ctx, Side::Local, &del_here, &backup)?;
        rep.deleted_here = del_here.len();
    }
    if !del_there.is_empty() {
        progress(Progress::Phase(format!("removing {} file(s) on {}", del_there.len(), ctx.there())));
        remove(ctx, Side::Remote, &del_there, &backup)?;
        rep.deleted_there = del_there.len();
    }
    log(ctx, changes, &rep);
    Ok(rep)
}

fn check_unchanged(ctx: &Ctx, changes: &[&Change]) -> Result<()> {
    let paths: Vec<String> = changes.iter().map(|c| c.path.clone()).collect();
    let (l, r) = std::thread::scope(|s| {
        let r = s.spawn(|| scan::stat(Side::Remote, &ctx.peer, &paths));
        (scan::stat(Side::Local, &ctx.peer, &paths), r.join().expect("stat thread"))
    });
    let (l, r) = (l?, r?);
    let same = |a: Option<&scan::Meta>, b: &Option<scan::Meta>| match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.same_as(y),
        _ => false,
    };
    let stale: Vec<&str> =
        changes.iter().filter(|c| !same(l.get(&c.path), &c.local) || !same(r.get(&c.path), &c.remote)).map(|c| c.path.as_str()).collect();
    if !stale.is_empty() {
        let more = if stale.len() > 3 { format!(" and {} more", stale.len() - 3) } else { String::new() };
        bail!(
            "{} file(s) changed since the scan ({}{more}). Nothing was copied; rescan and review.",
            stale.len(),
            stale[..stale.len().min(3)].join(", ")
        );
    }
    Ok(())
}

fn rsync(ctx: &Ctx, files: &[String], push: bool, backup: &str, progress: &dyn Fn(Progress), warnings: &mut Vec<String>) -> Result<()> {
    let local = format!("{}/", home().display());
    let remote = format!("{}:", ctx.peer.alias);
    let (src, dst) = if push { (local, remote) } else { (remote, local) };
    let mut child = Command::new("rsync")
        .args(["-a", "--from0", "--files-from=-", "--backup", "--info=progress2", "--no-inc-recursive"])
        .arg(format!("--backup-dir={backup}"))
        .arg("-e")
        .arg(crate::side::rsync_rsh())
        .arg(src)
        .arg(dst)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting rsync")?;
    let list = scan::nul_join(files);
    let mut sin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || sin.write_all(&list));
    let mut errout = child.stderr.take().unwrap();
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = errout.read_to_string(&mut s);
        s
    });
    let mut out = child.stdout.take().unwrap();
    let mut buf = [0u8; 4096];
    let mut line = Vec::new();
    while let Ok(n) = out.read(&mut buf) {
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if b == b'\r' || b == b'\n' {
                if let Some(p) = parse_progress(&String::from_utf8_lossy(&line)) {
                    progress(p);
                }
                line.clear();
            } else {
                line.push(b);
            }
        }
    }
    let status = child.wait()?;
    let _ = writer.join();
    let stderr = err_reader.join().unwrap_or_default();
    match status.code() {
        Some(0) => Ok(()),
        Some(24) => {
            warnings.push("some files vanished during the copy".into());
            Ok(())
        }
        _ => bail!("rsync failed ({status}): {}", stderr.trim()),
    }
}

fn parse_progress(line: &str) -> Option<Progress> {
    let mut it = line.split_whitespace();
    let _bytes = it.next()?;
    let pct = it.next()?.strip_suffix('%')?.parse().ok()?;
    let rate = it.next().unwrap_or("").to_string();
    Some(Progress::Transfer { percent: pct, rate })
}

/// Moves the sorted, NUL-separated paths on stdin into backup dir $1, batched per folder.
const REMOVE: &str = r#"
b="$1" dir= batch=()
flush() {
  [ ${#batch[@]} -eq 0 ] && return 0
  mkdir -p -- "$b/$dir" && mv -f -t "$b/$dir" -- "${batch[@]}" || { echo "could not remove ${batch[0]}" >&2; exit 1; }
  batch=()
}
while IFS= read -r -d '' p; do
  d=.
  [[ $p == */* ]] && d=${p%/*}
  { [ "$d" != "$dir" ] || [ ${#batch[@]} -ge 1000 ]; } && flush
  dir=$d
  batch+=("$p")
done
flush
"#;

fn remove(ctx: &Ctx, side: Side, files: &[String], backup: &str) -> Result<()> {
    let out = run(side, &ctx.peer, REMOVE, &[backup.to_string()], Some(&scan::nul_join(files)))?;
    if !out.ok {
        bail!("{}", out.stderr.trim());
    }
    Ok(())
}

fn log(ctx: &Ctx, changes: &[&Change], rep: &Report) {
    let mut s = format!(
        "{} {} <-> {} ({}): pushed {}, pulled {}, removed {} here / {} there, {}; backups: ~/{}\n",
        stamp("%Y-%m-%d %H:%M:%S"),
        ctx.here(),
        ctx.there(),
        ctx.peer.label,
        rep.pushed,
        rep.pulled,
        rep.deleted_here,
        rep.deleted_there,
        human_size(rep.bytes),
        rep.backup
    );
    for c in changes {
        let verb = match c.action {
            Action::Push => "push",
            Action::Pull => "pull",
            Action::DeleteLocal => "rm-here",
            Action::DeleteRemote => "rm-there",
            Action::None => continue,
        };
        let _ = writeln!(s, "    {verb:<8} {}", c.path);
    }
    let path = home().join(state::DIR).join("log.txt");
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(s.as_bytes());
    }
}

pub fn refresh_baseline(ctx: &Ctx, state: &mut State, item: &str, scan: &ItemScan) {
    plan::update_baseline(&mut state.baseline, item, &scan.local, &scan.remote, &ctx.me, &ctx.peer.host, &scan.same);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines() {
        match parse_progress("    1,234,567  45%   12.34MB/s    0:00:12 (xfr#3, to-chk=2/10)") {
            Some(Progress::Transfer { percent, rate }) => assert_eq!((percent, rate.as_str()), (45, "12.34MB/s")),
            _ => panic!("not parsed"),
        }
        assert!(parse_progress("sending incremental file list").is_none());
        assert!(parse_progress("").is_none());
    }
}
