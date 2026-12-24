//! Files and folders one of the machines won't let this user read or write, and making them
//! theirs. The usual case is what a container left behind: it belongs to root.
use crate::engine::Ctx;
use crate::plan::{Action, Change};
use crate::scan::nul_join;
use crate::side::{Side, on_terminal, run};
use crate::state;
use crate::util::split_nul;
use anyhow::{Result, bail};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

/// Why a file was not synced, if a blocker is to blame.
pub const REASON: &str = "no permission";

/// A file that can't be read, or a folder that can't be written to.
#[derive(Clone, Debug, PartialEq)]
pub struct Blocker {
    pub side: Side,
    pub path: String,
    pub is_dir: bool,
    /// Who it belongs to, if not this user.
    pub owner: Option<String>,
}

/// Where carrying out a change reads the file, and where it writes to the file's folder.
fn needs(c: &Change) -> (Option<Side>, &'static [Side]) {
    use Side::{Local, Remote};
    match c.action {
        Action::Push => (Some(Local), &[Remote]),
        Action::Pull => (Some(Remote), &[Local]),
        Action::Merge => (None, &[Local, Remote]),
        Action::DeleteLocal => (None, &[Local]),
        Action::DeleteRemote => (None, &[Remote]),
        Action::None => (None, &[]),
    }
}

/// Reads records "r<file to read>" and "w<folder to write to>". A folder that doesn't exist
/// yet stands for the nearest one that does. Nothing behind a symlink is reported: that
/// could be anywhere.
const CHECK: &str = r#"
linked() { local q=$1; until [ -L "$q" ]; do [[ $q == */* ]] || return 1; q=${q%/*}; done; }
while IFS= read -r -d '' p; do
  need=${p:0:1} p=${p:1}
  if [ "$need" = r ]; then
    [ -r "$p" ] || [ ! -f "$p" ] && continue
  else
    while [ ! -d "$p" ]; do [[ $p == */* ]] || continue 2; p=${p%/*}; done
    [ -w "$p" ] && [ -x "$p" ] && continue
  fi
  linked "$p" || printf '%s\0' "$p"
done | sort -zu | xargs -0r stat --printf '%n\0%F\0%u\0%U\0' --
id -u
"#;

/// What stands in the way of `changes`.
pub fn blockers(ctx: &Ctx, changes: &[&Change]) -> Result<Vec<Blocker>> {
    let check = |side: Side| -> Result<Vec<Blocker>> {
        let mut asked = BTreeSet::new();
        for c in changes {
            let (read, write) = needs(c);
            asked.extend((read == Some(side)).then(|| format!("r{}", c.path)));
            asked.extend(c.path.rsplit_once('/').filter(|_| write.contains(&side)).map(|(dir, _)| format!("w{dir}")));
        }
        if asked.is_empty() {
            return Ok(vec![]);
        }
        let out = run(side, &ctx.peer, CHECK, &[], Some(&nul_join(&asked.into_iter().collect::<Vec<_>>())))?;
        Ok(parse(side, &out.stdout))
    };
    let (here, there) = std::thread::scope(|s| {
        let there = s.spawn(|| check(Side::Remote));
        (check(Side::Local), there.join().expect("access check"))
    });
    Ok([here?, there?].concat())
}

fn parse(side: Side, out: &[u8]) -> Vec<Blocker> {
    let mut fields = split_nul(out);
    let me = fields.pop().flatten().unwrap_or_default();
    let blocker = |rec: &[Option<String>]| {
        let [Some(path), Some(kind), Some(uid), Some(user)] = rec else { return None };
        let owner = (uid != me.trim()).then(|| user.clone());
        Some(Blocker { side, path: path.clone(), is_dir: kind == "directory", owner })
    };
    fields.chunks(4).filter_map(blocker).collect()
}

/// Split changes into those that can be carried out and those that a blocker stops.
pub fn split<'a>(changes: &[&'a Change], blockers: &[Blocker]) -> (Vec<&'a Change>, Vec<&'a Change>) {
    let closed: HashSet<(Side, &str)> = blockers.iter().map(|b| (b.side, b.path.as_str())).collect();
    let is_closed = |side, path: &Path| path.to_str().is_some_and(|p| closed.contains(&(side, p)));
    changes.iter().partition(|c| {
        let (read, write) = needs(c);
        let path = Path::new(&c.path);
        !read.is_some_and(|side| is_closed(side, path))
            && !write.iter().any(|&side| path.ancestors().skip(1).any(|dir| is_closed(side, dir)))
    })
}

const TAKE: &str = r#"
trap 'rm -f -- "$1"' EXIT
xargs -0 -a "$1" sudo chown -h -- "$(id -un):$(id -gn)"
"#;

/// Make what stands in the way of `changes` this user's own. For what belongs to someone
/// else that takes sudo, which asks for the password itself, on the terminal.
pub fn take(ctx: &Ctx, changes: &[&Change]) -> Result<()> {
    let blockers = blockers(ctx, changes)?;
    for (side, name) in [(Side::Local, ctx.here()), (Side::Remote, ctx.there())] {
        let paths = |want: &dyn Fn(&Blocker) -> bool| -> Vec<String> {
            blockers.iter().filter(|b| b.side == side && want(b)).map(|b| b.path.clone()).collect()
        };
        let foreign = paths(&|b| b.owner.is_some());
        if !foreign.is_empty() {
            announce(&name, &foreign);
            let list = format!("{}/take.list", state::DIR);
            let sent = run(side, &ctx.peer, r#"umask 077; cat > "$1""#, std::slice::from_ref(&list), Some(&nul_join(&foreign)))?;
            if !sent.ok || !on_terminal(side, &ctx.peer, TAKE, &[list])? {
                bail!("sudo did not go through on {name}, so nothing changed there.");
            }
        }
        for (mode, paths) in [("u+rwx", paths(&|b| b.is_dir)), ("u+r", paths(&|b| !b.is_dir))] {
            if !paths.is_empty() {
                let out = run(side, &ctx.peer, r#"xargs -0 chmod "$1" --"#, &[mode.into()], Some(&nul_join(&paths)))?;
                if !out.ok {
                    bail!("{}", out.stderr.trim());
                }
            }
        }
    }
    Ok(())
}

fn announce(machine: &str, paths: &[String]) {
    const SHOWN: usize = 15;
    println!("\nThese become yours on {machine}, with sudo chown:\n");
    paths.iter().take(SHOWN).for_each(|p| println!("  ~/{p}"));
    if paths.len() > SHOWN {
        println!("  … and {} more", paths.len() - SHOWN);
    }
    println!("\nsudo on {machine} asks for your password. hsync never sees it. Ctrl+C cancels.\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Status;
    use crate::side::Peer;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn change(path: &str, action: Action) -> Change {
        let status = Status::Differs;
        Change { path: path.into(), status, local: None, remote: None, suggested: action, action, selected: true, merged: None }
    }

    fn blocker(side: Side, path: &str, is_dir: bool) -> Blocker {
        Blocker { side, path: path.into(), is_dir, owner: Some("root".into()) }
    }

    #[test]
    fn only_what_needs_a_blocker_is_left_out() {
        let changes = [
            change("a/new", Action::Push),
            change("a/sub/deep", Action::Push),
            change("a/there", Action::Pull),
            change("a/both", Action::Merge),
            change("a/old", Action::DeleteRemote),
            change("ab/x", Action::Push),
            change("secret", Action::Push),
            change("secret2", Action::Pull),
        ];
        let blockers = [blocker(Side::Remote, "a", true), blocker(Side::Local, "secret", false), blocker(Side::Local, "secret2", false)];
        let (free, blocked) = split(&changes.iter().collect::<Vec<_>>(), &blockers);
        let paths = |v: Vec<&Change>| v.iter().map(|c| c.path.clone()).collect::<Vec<_>>();
        assert_eq!(paths(blocked), ["a/new", "a/sub/deep", "a/both", "a/old", "secret"]);
        assert_eq!(paths(free), ["a/there", "ab/x", "secret2"], "reading from a/ and replacing secret2 are fine");
    }

    #[test]
    fn finds_unreadable_files_and_locked_folders() {
        let dir = std::env::temp_dir().join(format!("hsync-access-{}", std::process::id()));
        fs::create_dir_all(dir.join("locked/in")).unwrap();
        let me = fs::metadata(&dir).unwrap().uid();
        for (name, mode) in [("open.txt", 0o600), ("closed \"x\".txt", 0o000)] {
            fs::write(dir.join(name), "x").unwrap();
            fs::set_permissions(dir.join(name), Permissions::from_mode(mode)).unwrap();
        }
        symlink("/", dir.join("link")).unwrap();
        fs::set_permissions(dir.join("locked"), Permissions::from_mode(0o555)).unwrap();

        let at = |p: &str| dir.join(p).to_str().unwrap().to_string();
        let needs =
            ["ropen.txt", "rclosed \"x\".txt", "rgone.txt", "w", "wlocked", "wlocked/not/there", "wlocked/in/new", "wlink", "wlink/usr"]
                .map(|n| format!("{}{}", &n[..1], at(&n[1..]).trim_end_matches('/')));
        let peer = Peer { alias: String::new(), label: String::new(), host: String::new() };
        let out = run(Side::Local, &peer, CHECK, &[], Some(&nul_join(&needs))).unwrap();
        let found = parse(Side::Local, &out.stdout);

        fs::set_permissions(dir.join("locked"), Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        if me != 0 {
            let mine = |path: &str, is_dir| Blocker { side: Side::Local, path: at(path), is_dir, owner: None };
            assert_eq!(found, [mine("closed \"x\".txt", false), mine("locked", true)], "{}", out.stderr);
        }
    }
}
