mod access;
mod base;
mod config;
mod diff;
mod engine;
mod merge;
mod plan;
mod scan;
mod side;
mod state;
mod tui;
mod util;

use anyhow::{Result, bail};
use engine::Ctx;
use plan::Action;
use state::State;

const USAGE: &str = "\
hsync - pick and sync files between two machines over SSH

usage:
  hsync                 open everything tracked
  hsync <path>          open just <path>, e.g. `hsync .` (tracks it if needed)
  hsync status [path]   list what differs, without changing anything
  hsync add <path>...   start tracking folders or files
  hsync rm <path>...    stop tracking (files are not touched)
  hsync log [n]         last n sync log entries (default 20)

Paths are relative to the current folder, like in git, and must be inside ~.
";

fn main() {
    if let Err(e) = run() {
        eprintln!("hsync: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => interactive(None),
        Some("status") => status(args.get(1).map(String::as_str)),
        Some("add") => edit_items(&args[1..], true),
        Some("rm") => edit_items(&args[1..], false),
        Some("log") => {
            log(args.get(1).and_then(|n| n.parse().ok()).unwrap_or(20));
            Ok(())
        }
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            Ok(())
        }
        Some("-V" | "--version") => {
            println!("hsync {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(path) if args.len() == 1 && !path.starts_with('-') => interactive(Some(path)),
        Some(other) => bail!("unknown command {other:?}\n\n{USAGE}"),
    }
}

fn resolve(path: &str) -> Result<String> {
    util::normalize_item(path).map_err(anyhow::Error::msg)
}

/// Open the UI on everything, or on `path`: the item covering it, the items inside it,
/// or else `path` itself after tracking it.
fn interactive(path: Option<&str>) -> Result<()> {
    let path = path.map(resolve).transpose()?;
    if let Some(p) = &path
        && util::home().join(p).symlink_metadata().is_err()
    {
        bail!("~/{p} does not exist here; use `hsync add` for a path that only exists on the other machine");
    }
    eprintln!("connecting…");
    let ctx = Ctx::connect()?;
    let mut state = State::load(&ctx.peer)?;
    let Some(p) = path else { return tui::run(ctx, state, None) };
    let inside: Vec<String> = state.items.iter().filter(|i| util::under(i, &p)).cloned().collect();
    let open = if let Some(item) = state.items.iter().find(|i| util::under(&p, i)) {
        tui::Open { items: vec![item.clone()], note: String::new(), path: (*item != p).then_some(p) }
    } else if !inside.is_empty() {
        let note = format!("showing the {} tracked items inside {p}", inside.len());
        tui::Open { items: inside, note, path: None }
    } else {
        let note = state.add_item(&p).map_err(anyhow::Error::msg)?;
        state.save(&ctx.peer)?;
        tui::Open { items: vec![p], note, path: None }
    };
    tui::run(ctx, state, Some(open))
}

fn status(path: Option<&str>) -> Result<()> {
    let path = path.map(resolve).transpose()?;
    let ctx = Ctx::connect()?;
    let state = State::load(&ctx.peer)?;
    println!("{} <-> {} via {} ({})", ctx.here(), ctx.there(), ctx.peer.label, ctx.peer.alias);
    let items = match path {
        Some(p) => vec![p],
        None if state.items.is_empty() => {
            println!("nothing tracked; add something with `hsync add <path>`");
            vec![]
        }
        None => state.items.clone(),
    };
    for item in &items {
        let s = engine::scan_item(&ctx, item, &state.baseline)?;
        if s.changes.is_empty() {
            println!("\n{item}: in sync");
        } else {
            println!("\n{item}: {} change(s)", s.changes.len());
        }
        for w in &s.warnings {
            println!("  warning: {w}");
        }
        for c in &s.changes {
            let a = match c.action {
                Action::Push => "->",
                Action::Pull => "<-",
                Action::Merge => "<>",
                Action::DeleteLocal => "rm-here",
                Action::DeleteRemote => "rm-there",
                Action::None => "--",
            };
            let mark = match c.action {
                Action::None => "[!]",
                _ if c.selected => "[x]",
                _ => "[ ]",
            };
            println!("  {mark} {a:<8} {:<14} {}", c.status.label(), c.path);
        }
    }
    Ok(())
}

fn edit_items(paths: &[String], add: bool) -> Result<()> {
    if paths.is_empty() {
        bail!("give at least one path");
    }
    let ctx = Ctx::connect()?;
    let mut state = State::load(&ctx.peer)?;
    for p in paths {
        let p = resolve(p)?;
        if add {
            match state.add_item(&p) {
                Ok(m) => println!("{m}"),
                Err(e) => println!("skipped: {e}"),
            }
        } else if state.items.contains(&p) {
            state.remove_item(&p);
            base::forget(&p);
            println!("stopped tracking {p}");
        } else if let Some(item) = state.items.iter().find(|i| util::under(&p, i)) {
            println!("skipped: {p} is part of the tracked {item}; untrack that instead");
        } else {
            println!("skipped: {p} is not tracked");
        }
    }
    state.save(&ctx.peer)
}

fn log(n: usize) {
    let path = util::home().join(state::DIR).join("log.txt");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let entries: Vec<&str> = text.split_inclusive('\n').collect();
    let starts: Vec<usize> = entries.iter().enumerate().filter(|(_, l)| !l.starts_with(' ')).map(|(i, _)| i).collect();
    let from = starts.len().saturating_sub(n);
    if let Some(&i) = starts.get(from) {
        print!("{}", entries[i..].concat());
    } else {
        println!("no syncs logged yet");
    }
}
