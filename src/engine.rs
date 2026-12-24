use crate::access::{self, Blocker};
use crate::config::Config;
use crate::merge::Merge;
use crate::plan::{self, Action, Change};
use crate::scan::{self, Listing};
use crate::side::{Peer, Side, run};
use crate::state::{self, State};
use crate::util::{home, human_size, now_secs, stamp, under};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::time::{Duration, UNIX_EPOCH};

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
    pub merged: usize,
    pub deleted_here: usize,
    pub deleted_there: usize,
    pub bytes: u64,
    pub backup: String,
    /// Files that could not be synced, with the reason.
    pub failed: Vec<(String, String)>,
    /// What this user has to get access to before the rest of them can be.
    pub blockers: Vec<Blocker>,
    pub warnings: Vec<String>,
}

/// Lets the UI end a running sync: finished files stay, the one being copied is dropped.
#[derive(Default)]
pub struct Stop {
    asked: AtomicBool,
    rsync: AtomicU32,
}

impl Stop {
    pub fn ask(&self) {
        self.asked.store(true, SeqCst);
        self.end_rsync();
    }

    fn end_rsync(&self) {
        let pid = self.rsync.load(SeqCst);
        if pid != 0 {
            let _ = Command::new("kill").arg(pid.to_string()).status();
        }
    }

    fn check(&self) -> Result<()> {
        if self.asked.load(SeqCst) {
            bail!("You stopped it.");
        }
        Ok(())
    }
}

pub fn apply(ctx: &Ctx, changes: &[&Change], progress: &dyn Fn(Progress), stop: &Stop) -> Result<Report> {
    let phase = |s: String| progress(Progress::Phase(s));
    phase("checking that everything is as it was scanned".into());
    let stale = changed_since_scan(ctx, changes)?;
    if !stale.is_empty() {
        let more = if stale.len() > 3 { format!(" and {} more", stale.len() - 3) } else { String::new() };
        bail!(
            "{} file(s) changed since the scan, so nothing was copied: {}{more}.\nThe list is up to date again. Check it, then sync.",
            stale.len(),
            stale[..stale.len().min(3)].join(", ")
        );
    }
    let blockers = access::blockers(ctx, changes)?;
    let (changes, blocked) = access::split(changes, &blockers);
    let mut rep = Report {
        backup: format!("{}/backups/{}", state::DIR, stamp("%Y%m%d-%H%M%S")),
        bytes: changes.iter().map(|c| c.bytes()).sum(),
        failed: blocked.iter().map(|c| (c.path.clone(), access::REASON.into())).collect(),
        blockers,
        ..Default::default()
    };
    let result = carry_out(ctx, &changes, progress, stop, &mut rep);
    log(ctx, &changes, &rep, result.as_ref().err());
    match result {
        Ok(()) => Ok(rep),
        Err(e) => bail!("{e:#}\nFiles already copied stay copied. Replaced ones are in ~/{}.", rep.backup),
    }
}

fn carry_out(ctx: &Ctx, changes: &[&Change], progress: &dyn Fn(Progress), stop: &Stop, rep: &mut Report) -> Result<()> {
    let phase = |s: String| progress(Progress::Phase(s));
    let pick = |a: Action| -> Vec<String> { changes.iter().filter(|c| c.action == a).map(|c| c.path.clone()).collect() };
    let (push, pull, merge) = (pick(Action::Push), pick(Action::Pull), pick(Action::Merge));
    let (del_here, del_there) = (pick(Action::DeleteLocal), pick(Action::DeleteRemote));
    let backup = rep.backup.clone();
    let copy = Transfer { ctx, backup: &backup, progress, stop };

    stop.check()?;
    if !merge.is_empty() {
        phase(format!("writing {} merged file(s) on both machines", merge.len()));
        for c in changes.iter().filter(|c| c.action == Action::Merge) {
            write_merged(c, &backup).with_context(|| format!("writing the merged {}", c.path))?;
        }
        rep.merged = copy.rsync(&merge, true, rep)?;
    }
    if !push.is_empty() {
        phase(format!("copying {} file(s) to {}", push.len(), ctx.there()));
        rep.pushed = copy.rsync(&push, true, rep)?;
    }
    if !pull.is_empty() {
        phase(format!("copying {} file(s) from {}", pull.len(), ctx.there()));
        rep.pulled = copy.rsync(&pull, false, rep)?;
    }
    if !del_here.is_empty() {
        phase(format!("removing {} file(s) on {}", del_here.len(), ctx.here()));
        remove(ctx, Side::Local, &del_here, &backup)?;
        rep.deleted_here = del_here.len();
    }
    if !del_there.is_empty() {
        phase(format!("removing {} file(s) on {}", del_there.len(), ctx.there()));
        remove(ctx, Side::Remote, &del_there, &backup)?;
        rep.deleted_there = del_there.len();
    }
    Ok(())
}

fn stat_both(ctx: &Ctx, paths: &[String]) -> Result<(Listing, Listing)> {
    let (l, r) = std::thread::scope(|s| {
        let r = s.spawn(|| scan::stat(Side::Remote, &ctx.peer, paths));
        (scan::stat(Side::Local, &ctx.peer, paths), r.join().expect("stat thread"))
    });
    Ok((l?, r?))
}

/// Paths that no longer are what the scan saw, on either machine.
pub fn changed_since_scan(ctx: &Ctx, changes: &[&Change]) -> Result<Vec<String>> {
    let paths: Vec<String> = changes.iter().map(|c| c.path.clone()).collect();
    let (l, r) = stat_both(ctx, &paths)?;
    let same = |a: Option<&scan::Meta>, b: &Option<scan::Meta>| match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.same_as(y),
        _ => false,
    };
    Ok(changes.iter().filter(|c| !same(l.get(&c.path), &c.local) || !same(r.get(&c.path), &c.remote)).map(|c| c.path.clone()).collect())
}

/// Paths that are not the same on both machines.
fn differing(ctx: &Ctx, paths: &[String]) -> Result<Vec<String>> {
    let (l, r) = stat_both(ctx, paths)?;
    let same = |p: &&String| matches!((l.get(*p), r.get(*p)), (Some(a), Some(b)) if a.same_as(b));
    Ok(paths.iter().filter(|p| !same(p)).cloned().collect())
}

/// Back up the local copy and put the merged text in its place, dated after both versions
/// so that the push right after it always replaces the other copy.
fn write_merged(c: &Change, backup: &str) -> Result<()> {
    let text = c.merged.as_ref().and_then(Merge::text).context("a place has no pick")?;
    let target = home().join(&c.path);
    let old = home().join(backup).join(&c.path);
    let meta = fs::metadata(&target)?;
    fs::create_dir_all(old.parent().context("no parent folder")?)?;
    fs::copy(&target, &old)?;
    File::open(&old)?.set_modified(meta.modified()?)?;

    let newest = c.local.iter().chain(&c.remote).map(|m| m.mtime).max().unwrap_or(0);
    let mtime = now_secs().max(newest + 1);
    let tmp = target.with_file_name(format!(".hsync-merge-{}", std::process::id()));
    let write = || -> Result<()> {
        let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.set_permissions(meta.permissions())?;
        f.set_modified(UNIX_EPOCH + Duration::from_secs(mtime.try_into()?))?;
        Ok(fs::rename(&tmp, &target)?)
    };
    write().inspect_err(|_| drop(fs::remove_file(&tmp)))
}

struct Transfer<'a> {
    ctx: &'a Ctx,
    backup: &'a str,
    progress: &'a dyn Fn(Progress),
    stop: &'a Stop,
}

impl Transfer<'_> {
    /// Returns how many of the files were copied. The others are added to `rep.failed`.
    fn rsync(&self, files: &[String], push: bool, rep: &mut Report) -> Result<usize> {
        self.stop.check()?;
        let local = format!("{}/", home().display());
        let remote = format!("{}:", self.ctx.peer.alias);
        let (src, dst) = if push { (local, remote) } else { (remote, local) };
        let mut child = Command::new("rsync")
            .args(["-a", "--from0", "--files-from=-", "--backup", "--info=progress2", "--no-inc-recursive"])
            // A folder that is a symlink over there stays one.
            .arg("--keep-dirlinks")
            .arg(format!("--backup-dir={}", self.backup))
            .arg("-e")
            .arg(crate::side::rsync_rsh())
            .arg(src)
            .arg(dst)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("starting rsync")?;
        self.stop.rsync.store(child.id(), SeqCst);
        if self.stop.check().is_err() {
            self.stop.end_rsync();
        }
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
                        (self.progress)(p);
                    }
                    line.clear();
                } else {
                    line.push(b);
                }
            }
        }
        let status = child.wait()?;
        self.stop.rsync.store(0, SeqCst);
        let _ = writer.join();
        let stderr = err_reader.join().unwrap_or_default();
        self.stop.check()?;
        match status.code() {
            Some(0) => Ok(files.len()),
            // Something went wrong with some files, or only with the date or group of a folder.
            Some(23 | 24) => {
                let reasons: HashMap<_, _> = stderr.lines().filter_map(|l| problem(l, files)).collect();
                let left = differing(self.ctx, files)?;
                let copied = files.len() - left.len();
                for file in left {
                    let reason = Path::new(&file).ancestors().find_map(|p| reasons.get(p.to_str()?)).cloned();
                    if reason.is_none() && rep.warnings.is_empty() {
                        rep.warnings.extend(stderr.lines().next().map(String::from));
                    }
                    rep.failed.push((file, reason.unwrap_or("not copied".into())));
                }
                Ok(copied)
            }
            _ => bail!("rsync failed ({status}): {}", stderr.trim()),
        }
    }
}

/// Which of `files`, or which folder with some of them, an rsync message is about, and the
/// reason. A message looks like
/// `rsync: [sender] send_files failed to open "/home/me/a.txt": Permission denied (13)`.
fn problem(line: &str, files: &[String]) -> Option<(String, String)> {
    let (what, rest) = line.split_once('"')?;
    let (path, reason) = rest.rsplit_once('"')?;
    let (dir, mut name) = path.rsplit_once('/')?;
    if what.contains("mkstemp") {
        // That is the temporary file: /home/me/.a.txt.X1y2Z3
        name = name.strip_prefix('.')?.rsplit_once('.')?.0;
    }
    let path = format!("{dir}/{name}");
    // Without knowing the home folder over there: the longest end of this path that fits.
    let fits = |p: &&str| files.iter().any(|f| if what.contains("mkdir") { under(f, p) } else { f == p });
    let path = path.match_indices('/').map(|(i, _)| &path[i + 1..]).find(fits)?;
    let reason = reason.rsplit(": ").next()?.split(" (").next()?;
    Some((path.into(), if reason.is_empty() { "it is gone" } else { reason }.into()))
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

fn log(ctx: &Ctx, changes: &[&Change], rep: &Report, error: Option<&anyhow::Error>) {
    let merged = if rep.merged > 0 { format!("merged {}, ", rep.merged) } else { String::new() };
    let stopped = error.map(|e| format!("; stopped: {}", format!("{e:#}").replace('\n', " "))).unwrap_or_default();
    let mut s = format!(
        "{} {} <-> {} ({}): pushed {}, pulled {}, {merged}removed {} here / {} there, {}; backups: ~/{}{stopped}\n",
        stamp("%Y-%m-%d %H:%M:%S"),
        ctx.here(),
        ctx.there(),
        ctx.peer.label,
        rep.pushed,
        rep.pulled,
        rep.deleted_here,
        rep.deleted_there,
        if error.is_none() { human_size(rep.bytes) } else { "incomplete".into() },
        rep.backup
    );
    // After an error nobody knows which of the files made it.
    let failed: HashSet<&str> = rep.failed.iter().map(|(path, _)| path.as_str()).collect();
    for c in changes.iter().filter(|c| error.is_none() && !failed.contains(c.path.as_str())) {
        let verb = match c.action {
            Action::Push => "push",
            Action::Pull => "pull",
            Action::Merge => "merge",
            Action::DeleteLocal => "rm-here",
            Action::DeleteRemote => "rm-there",
            Action::None => continue,
        };
        let _ = writeln!(s, "    {verb:<8} {}", c.path);
    }
    for (path, reason) in &rep.failed {
        let _ = writeln!(s, "    failed   {path}: {reason}");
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

    #[test]
    fn rsync_problems_name_the_file_and_the_reason() {
        let files = ["a.txt", "x/a.txt", "x/.b c"].map(String::from);
        for (line, want) in [
            (r#"rsync: [sender] send_files failed to open "/home/me/a.txt": Permission denied (13)"#, ("a.txt", "Permission denied")),
            (r#"rsync: [receiver] mkstemp "/home/me/x/.a.txt.Xy12Zz" failed: Permission denied (13)"#, ("x/a.txt", "Permission denied")),
            (r#"rsync: [receiver] mkstemp "/home/me/x/..b c.Xy12Zz" failed: Permission denied (13)"#, ("x/.b c", "Permission denied")),
            (
                r#"rsync: [sender] link_stat "/home/me/x/a.txt" failed: No such file or directory (2)"#,
                ("x/a.txt", "No such file or directory"),
            ),
            (r#"file has vanished: "/home/me/x/.b c""#, ("x/.b c", "it is gone")),
            (r#"rsync: [generator] recv_generator: mkdir "/home/me/x" failed: Not a directory (20)"#, ("x", "Not a directory")),
        ] {
            assert_eq!(problem(line, &files), Some((want.0.into(), want.1.into())), "{line}");
        }
        for other in [
            r#"rsync: [generator] failed to set times on "/home/me/x": Operation not permitted (1)"#,
            "rsync error: some files/attrs were not transferred (see previous errors) (code 23) at main.c(1338) [sender=3.4.1]",
        ] {
            assert_eq!(problem(other, &files), None, "{other}");
        }
    }
}
