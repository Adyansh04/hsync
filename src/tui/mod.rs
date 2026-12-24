//! Interactive mode. The UI thread draws and handles keys; scans and syncs run in `jobs`
//! and report back through a channel.
mod ask;
mod browser;
mod diff_pane;
mod draw;
mod editor;
mod jobs;
mod resolver;
mod sync_dialog;
#[cfg(test)]
mod tests;
mod text;
mod view;

use crate::access::{self, Blocker};
use crate::base;
use crate::diff;
use crate::engine::{self, Ctx, Progress, Report, Stop};
use crate::merge::{self, Merge, Pick};
use crate::plan::{Action, Change, Row, Status};
use crate::side::Side;
use crate::state::State;
use crate::util::under;
use anyhow::{Result, bail};
use ask::{Answer, Ask};
use browser::Browser;
use diff_pane::DiffPane;
use jobs::{Jobs, Msg};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};
use ratatui::crossterm::{ExecutableCommand, cursor};
use resolver::Resolver;
use signal_hook::consts::SIGINT;
use std::collections::HashSet;
use std::io::{stdin, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::Receiver;
use std::time::Duration;
use sync_dialog::{Scope, SyncDialog};
use view::View;

/// What to show when hsync is started on a path.
pub struct Open {
    /// The only items to list.
    pub items: Vec<String>,
    pub note: String,
    /// Put the cursor on this file or folder.
    pub path: Option<String>,
}

struct Item {
    path: String,
    /// The last good scan. It stays on screen during a rescan.
    view: Option<View>,
    error: Option<String>,
    scanning: bool,
}

impl Item {
    fn new(path: &str) -> Item {
        Item { path: path.to_string(), view: None, error: None, scanning: false }
    }

    fn view(&self) -> Option<&View> {
        self.view.as_ref().filter(|_| self.error.is_none())
    }

    fn changes(&self) -> impl Iterator<Item = (&str, &Change)> {
        self.view().into_iter().flat_map(|v| &v.changes).map(|c| (self.path.as_str(), c))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Items,
    Changes,
}

struct Run {
    changes: Arc<Vec<Change>>,
    phase: String,
    percent: Option<u8>,
    rate: String,
    stop: Arc<Stop>,
    done: Option<Result<Report, String>>,
}

impl Run {
    /// What kept files from being synced and can be fixed from here.
    fn blockers(&self) -> &[Blocker] {
        match &self.done {
            Some(Ok(report)) => &report.blockers,
            _ => &[],
        }
    }
}

/// What needs the terminal for itself for a while.
enum Errand {
    /// The user's editor, for the place shown in the resolver.
    Edit,
    /// sudo, for what kept files from being synced.
    Take,
}

enum Overlay {
    None,
    Help,
    Diff(DiffPane),
    Browser(Browser),
    Ask(Ask),
    /// Next to the resolver, the change as it was when it opened.
    Resolve(Box<Resolver>, Box<Change>),
    Sync(SyncDialog),
    Running(Run),
}

pub struct App {
    ctx: Arc<Ctx>,
    jobs: Jobs,
    inbox: Receiver<Msg>,
    items: Vec<Item>,
    item_cursor: usize,
    item_offset: usize,
    focus: Focus,
    overlay: Overlay,
    status: String,
    error: bool,
    searching: bool,
    page: usize,
    tick: usize,
    quit: bool,
    /// To run before the next draw.
    errand: Option<Errand>,
    /// Ctrl+C ends hsync, except while an errand has the terminal.
    ours: Arc<AtomicBool>,
    /// Go into this item, and to a path in it, as soon as its first scan arrives.
    open: Option<(String, Option<String>)>,
}

/// Run the UI on all tracked items, or as `open` says.
pub fn run(ctx: Ctx, state: State, open: Option<Open>) -> Result<()> {
    let mut app = App::new(ctx, state, open);
    signal_hook::flag::register_conditional_default(SIGINT, app.ours.clone())?;
    app.rescan_all();
    let mut term = ratatui::init();
    let r = app.event_loop(&mut term);
    ratatui::restore();
    r
}

impl App {
    fn new(ctx: Ctx, state: State, open: Option<Open>) -> App {
        let items = open.as_ref().map_or(&state.items, |o| &o.items).iter().map(|p| Item::new(p)).collect();
        let (jobs, inbox) = Jobs::start(ctx, state);
        let mut app = App {
            ctx: jobs.ctx.clone(),
            jobs,
            inbox,
            items,
            item_cursor: 0,
            item_offset: 0,
            focus: Focus::Items,
            overlay: Overlay::None,
            status: String::new(),
            error: false,
            searching: false,
            page: 10,
            tick: 0,
            quit: false,
            errand: None,
            ours: Arc::new(AtomicBool::new(true)),
            open: None,
        };
        if let Some(open) = open {
            if let [item] = open.items.as_slice() {
                app.open = Some((item.clone(), open.path));
            }
            app.say(open.note);
        } else if app.items.is_empty() {
            app.say("Nothing tracked yet. Press a to add folders or files.");
        }
        app
    }

    fn say(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.error = false;
    }

    fn fail(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.error = true;
    }

    fn event_loop(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            while let Ok(m) = self.inbox.try_recv() {
                self.on_msg(m);
            }
            term.draw(|f| self.draw(f))?;
            if event::poll(Duration::from_millis(120))?
                && let Event::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
            {
                self.on_key(k);
            }
            match self.errand.take() {
                Some(Errand::Edit) => self.edit_place(term)?,
                Some(Errand::Take) => self.take_blockers(term)?,
                None => {}
            }
            self.tick = self.tick.wrapping_add(1);
        }
        Ok(())
    }

    fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::Scanned(path, r) => {
                let Some(it) = self.items.iter_mut().find(|i| i.path == path) else { return };
                it.scanning = false;
                match r {
                    Ok(s) => {
                        let mut v = View::new(&path, s);
                        let dropped = it.view.take().map(|old| v.restore(old)).unwrap_or_default();
                        it.view = Some(v);
                        it.error = None;
                        if !dropped.is_empty() {
                            self.fail(format!("Changed since you resolved it, so please do it again: {}", dropped.join(", ")));
                        }
                    }
                    Err(e) => it.error = Some(e),
                }
                self.open_first(&path);
            }
            Msg::Progress(p) => {
                if let Overlay::Running(run) = &mut self.overlay {
                    match p {
                        Progress::Phase(s) => {
                            run.phase = s;
                            run.percent = None;
                            run.rate.clear();
                        }
                        Progress::Transfer { percent, rate } => {
                            run.percent = Some(percent);
                            run.rate = rate;
                        }
                    }
                }
            }
            Msg::Synced(r) => {
                match &r {
                    Ok(rep) if rep.failed.is_empty() => self.say("Sync finished."),
                    Ok(rep) => self.fail(format!("{} file(s) could not be synced.", rep.failed.len())),
                    Err(e) => self.fail(format!("Sync stopped. {}", e.lines().next().unwrap_or_default())),
                }
                if let Overlay::Running(run) = &mut self.overlay {
                    run.done = Some(r);
                }
            }
        }
    }

    /// Go straight to the changes of the item hsync was started on.
    fn open_first(&mut self, scanned: &str) {
        let Some((_, path)) = self.open.take_if(|(item, _)| item == scanned) else { return };
        let Some(v) = self.view() else { return };
        let found = path.as_ref().is_some_and(|p| v.go_to(p));
        let conflict = v.targets().iter().any(|&i| v.changes[i].unresolved());
        self.focus = Focus::Changes;
        match path {
            Some(p) if found && conflict => self.say(format!("{p}: press Enter on a conflict to resolve it.")),
            Some(p) if found => self.say(format!("{p}: press o to sync only this.")),
            Some(p) => self.say(format!("{p} is the same on both machines.")),
            None => {}
        }
    }

    fn view(&mut self) -> Option<&mut View> {
        self.items.get_mut(self.item_cursor).filter(|i| i.error.is_none())?.view.as_mut()
    }

    /// The row under the cursor in the current item.
    fn row(&self) -> Option<(&View, &Row)> {
        let v = self.items.get(self.item_cursor)?.view()?;
        Some((v, v.rows.get(v.cursor)?))
    }

    fn scanning(&self, scope: Scope) -> bool {
        match scope {
            Scope::All => self.items.iter().any(|i| i.scanning),
            _ => self.items.get(self.item_cursor).is_some_and(|i| i.scanning),
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            match &self.overlay {
                Overlay::Running(run) if run.done.is_none() => run.stop.ask(),
                Overlay::Ask(_) => self.quit = true,
                _ => self.ask_quit(),
            }
            return;
        }
        if !matches!(self.overlay, Overlay::None) {
            self.overlay_key(k);
        } else if self.searching {
            self.search_key(k);
        } else {
            match k.code {
                KeyCode::Char('q') => self.ask_quit(),
                KeyCode::Char('?') => self.overlay = Overlay::Help,
                KeyCode::Char('o') => self.open_sync(Scope::Row),
                KeyCode::Char('s') => self.open_sync(Scope::Item),
                KeyCode::Char('S') => self.open_sync(Scope::All),
                KeyCode::Char('R') => self.rescan_all(),
                KeyCode::Char('r') => self.rescan(self.item_cursor),
                KeyCode::Tab | KeyCode::BackTab => self.toggle_focus(),
                _ if self.focus == Focus::Items => self.items_key(k),
                _ => self.changes_key(k),
            }
        }
    }

    fn overlay_key(&mut self, k: KeyEvent) {
        match &mut self.overlay {
            Overlay::None => {}
            Overlay::Help => self.overlay = Overlay::None,
            Overlay::Diff(d) => {
                if !d.on_key(k) {
                    self.overlay = Overlay::None;
                }
            }
            Overlay::Browser(b) => match b.on_key(k, &self.ctx.peer) {
                browser::Outcome::Stay => {}
                browser::Outcome::Close => self.overlay = Overlay::None,
                browser::Outcome::Add(picks) => {
                    if self.add_items(&picks) {
                        self.overlay = Overlay::None;
                    }
                }
            },
            Overlay::Ask(a) => {
                if let Some(answer) = a.on_key(k) {
                    self.overlay = Overlay::None;
                    self.answer(answer);
                }
            }
            Overlay::Resolve(r, _) => match r.on_key(k) {
                resolver::Outcome::Stay => {}
                resolver::Outcome::Edit => self.errand = Some(Errand::Edit),
                resolver::Outcome::Close => self.leave_resolver(),
                resolver::Outcome::Done { sync } => self.finish_resolver(sync),
            },
            Overlay::Sync(d) => match d.on_key(k) {
                sync_dialog::Outcome::Stay => {}
                sync_dialog::Outcome::Cancel => self.overlay = Overlay::None,
                sync_dialog::Outcome::Sync(scope) => self.start_sync(scope),
            },
            Overlay::Running(run) if run.done.is_some() => {
                if k.code == KeyCode::Char('p') && !run.blockers().is_empty() {
                    self.errand = Some(Errand::Take);
                } else {
                    self.overlay = Overlay::None;
                }
            }
            Overlay::Running(run) if k.code == KeyCode::Esc => {
                run.phase = "stopping…".into();
                run.stop.ask();
            }
            Overlay::Running(_) => {}
        }
    }

    fn answer(&mut self, answer: Answer) {
        match answer {
            Answer::Cancel => {}
            Answer::Quit => self.quit = true,
            Answer::Untrack(path) => self.untrack(&path),
            Answer::Settle(path, action) => {
                let Some(v) = self.view() else { return };
                if v.change_mut(&path).is_some_and(|c| c.set(action)) {
                    v.rebuild();
                    self.say_resolved(&path);
                }
            }
        }
    }

    /// Quit, unless that would throw away work on a conflict.
    fn ask_quit(&mut self) {
        let picked = |c: &Change| c.merged.as_ref().is_some_and(|m| m.places.iter().any(|p| p.pick != p.auto));
        let open: Vec<&str> = self.items.iter().flat_map(Item::changes).filter(|(_, c)| picked(c)).map(|(_, c)| c.path.as_str()).collect();
        if open.is_empty() {
            self.quit = true;
            return;
        }
        let text = vec!["What you picked for these files isn't synced yet and would be lost:".into(), format!("  {}", open.join(", "))];
        let answers = vec![("Stay".into(), Answer::Cancel), ("Quit anyway".into(), Answer::Quit)];
        self.overlay = Overlay::Ask(Ask::new("Quit?", text, answers));
    }

    fn toggle_focus(&mut self) {
        self.focus = if self.focus == Focus::Items && self.view().is_some() { Focus::Changes } else { Focus::Items };
    }

    fn items_key(&mut self, k: KeyEvent) {
        let last = self.items.len().saturating_sub(1);
        match k.code {
            KeyCode::Down | KeyCode::Char('j') => self.item_cursor = (self.item_cursor + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => self.item_cursor = self.item_cursor.saturating_sub(1),
            KeyCode::Home | KeyCode::Char('g') => self.item_cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.item_cursor = last,
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if self.view().is_some() {
                    self.focus = Focus::Changes;
                }
            }
            KeyCode::Char('n') => self.next_conflict(),
            KeyCode::Char('a') => {
                let dir = self.items.get(self.item_cursor).and_then(|i| i.path.rsplit_once('/')).map_or("", |(parent, _)| parent);
                self.overlay = Overlay::Browser(Browser::open(Side::Local, &self.ctx.peer, dir));
            }
            KeyCode::Char('x') | KeyCode::Delete => {
                if let Some(it) = self.items.get(self.item_cursor) {
                    let text = vec!["Files on both machines stay exactly as they are.".into()];
                    let answers = vec![("Stop tracking it".into(), Answer::Untrack(it.path.clone())), ("Cancel".into(), Answer::Cancel)];
                    self.overlay = Overlay::Ask(Ask::new(format!("Stop tracking {}?", it.path), text, answers));
                }
            }
            _ => {}
        }
    }

    fn changes_key(&mut self, k: KeyEvent) {
        let page = self.page;
        let Some(v) = self.view() else {
            self.focus = Focus::Items;
            return;
        };
        let last = v.rows.len().saturating_sub(1);
        match k.code {
            KeyCode::Down | KeyCode::Char('j') => v.cursor = (v.cursor + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => v.cursor = v.cursor.saturating_sub(1),
            KeyCode::PageDown => v.cursor = (v.cursor + page).min(last),
            KeyCode::PageUp => v.cursor = v.cursor.saturating_sub(page),
            KeyCode::Home | KeyCode::Char('g') => v.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => v.cursor = last,
            KeyCode::Esc if !v.search.is_empty() => {
                v.search.clear();
                v.rebuild();
            }
            KeyCode::Esc => self.focus = Focus::Items,
            KeyCode::Char(' ') => {
                let t = v.targets();
                v.toggle(&t);
                if t.iter().any(|&i| v.changes[i].unresolved()) {
                    self.say("Conflicts can't be marked until they are resolved: press Enter on one.");
                }
            }
            KeyCode::Char('a') => {
                let t = v.visible.clone();
                v.toggle(&t);
            }
            KeyCode::Right | KeyCode::Char('l') => self.set_action(Action::Push, false),
            KeyCode::Left | KeyCode::Char('h') => self.set_action(Action::Pull, false),
            KeyCode::Char('>') => self.set_action(Action::Push, true),
            KeyCode::Char('<') => self.set_action(Action::Pull, true),
            KeyCode::Char('x') | KeyCode::Delete => self.set_action(Action::DeleteLocal, false),
            KeyCode::Char('u') => {
                for i in v.targets() {
                    v.changes[i].reset();
                }
                v.rebuild();
            }
            KeyCode::Char('n') => self.next_conflict(),
            KeyCode::Char('c') => v.fold_all(),
            KeyCode::Char('f') => {
                v.filter = v.filter.next();
                v.cursor = 0;
                v.rebuild();
            }
            KeyCode::Char('/') => self.searching = true,
            KeyCode::Enter | KeyCode::Char('d' | 'm') => {
                let file = match v.rows.get(v.cursor).cloned() {
                    Some(Row::File { idx, .. }) => v.changes[idx].clone(),
                    Some(Row::Dir { path, .. }) if k.code == KeyCode::Enter => return v.toggle_fold(path),
                    _ => return,
                };
                let conflict = matches!(file.status, Status::Conflict | Status::DeleteConflict);
                if k.code == KeyCode::Char('m') || (conflict && k.code == KeyCode::Enter) {
                    self.resolve(file);
                } else {
                    self.open_diff(&file);
                }
            }
            _ => {}
        }
    }

    /// Go to the next conflict without a decision, in this item or else in another one.
    fn next_conflict(&mut self) {
        let n = self.items.len();
        let found = (0..n).map(|i| (self.item_cursor + i) % n).find(|&i| {
            let it = &mut self.items[i];
            it.error.is_none() && it.view.as_mut().is_some_and(View::next_conflict)
        });
        match found {
            Some(i) => (self.item_cursor, self.focus) = (i, Focus::Changes),
            None => self.say("No conflicts left."),
        }
    }

    fn search_key(&mut self, k: KeyEvent) {
        let Some(v) = self.view() else {
            self.searching = false;
            return;
        };
        match k.code {
            KeyCode::Enter => self.searching = false,
            KeyCode::Esc => {
                v.search.clear();
                v.rebuild();
                self.searching = false;
            }
            KeyCode::Backspace => {
                v.search.pop();
                v.cursor = 0;
                v.rebuild();
            }
            KeyCode::Char(ch) => {
                v.search.push(ch);
                v.cursor = 0;
                v.rebuild();
            }
            _ => {}
        }
    }

    /// Push, pull or delete what is under the cursor, or everything shown if `all`.
    /// Files that can't go that way are unmarked for push/pull and kept as they were
    /// for delete, which only applies to files that exist on one machine.
    fn set_action(&mut self, a: Action, all: bool) {
        let (here, there) = (self.ctx.here(), self.ctx.there());
        let Some(v) = self.view() else { return };
        let targets = if all { v.visible.clone() } else { v.targets() };
        let mut skipped = 0;
        for &i in &targets {
            let c = &mut v.changes[i];
            if c.status == Status::TypeMismatch {
                continue;
            }
            let a = if a == Action::DeleteLocal && c.local.is_none() { Action::DeleteRemote } else { a };
            if !c.set(a) {
                skipped += 1;
                if matches!(a, Action::Push | Action::Pull) {
                    c.selected = false;
                }
            }
        }
        v.rebuild();
        if skipped > 0 {
            self.say(match a {
                Action::Push => format!("{skipped} file(s) exist only on {there}, so they were unmarked."),
                Action::Pull => format!("{skipped} file(s) exist only on {here}, so they were unmarked."),
                _ => format!("{skipped} file(s) exist on both machines and can't be deleted; left as they were."),
            });
        }
    }

    fn open_diff(&mut self, c: &Change) {
        match diff::build(&self.ctx, c) {
            Ok(d) => {
                self.overlay = Overlay::Diff(DiffPane::new(d));
                self.say("");
            }
            Err(e) => self.fail(format!("diff failed: {e:#}")),
        }
    }

    /// Let the user decide about a file: place by place if both versions are text, as a
    /// whole otherwise.
    fn resolve(&mut self, c: Change) {
        let (here, there) = (self.ctx.here(), self.ctx.there());
        self.say("");
        if c.status == Status::DeleteConflict {
            let (kept, gone, keep, delete) = match c.local {
                Some(_) => (here, there, Action::Push, Action::DeleteLocal),
                None => (there, here, Action::Pull, Action::DeleteRemote),
            };
            let text = vec![format!("Deleted on {gone}, but changed on {kept} since the last sync.")];
            let answers = vec![
                (format!("Keep it: copy {kept}'s version back to {gone}"), Answer::Settle(c.path.clone(), keep)),
                (format!("Delete it on {kept} too"), Answer::Settle(c.path.clone(), delete)),
                ("Decide later".into(), Answer::Cancel),
            ];
            self.overlay = Overlay::Ask(Ask::new(c.path, text, answers));
            return;
        }
        let (Some(l), Some(r)) = (&c.local, &c.remote) else {
            return self.fail("Only one machine has this file, so there is nothing to merge.");
        };
        if c.status == Status::TypeMismatch {
            return self.open_diff(&c);
        }
        let mtimes = [l, r].map(|m| m.mtime);
        match self.load_merge(&c) {
            Ok(Some(m)) => {
                self.overlay = Overlay::Resolve(Box::new(Resolver::new(&c.path, m, [here, there], mtimes)), Box::new(c));
            }
            Ok(None) => {
                let text =
                    vec!["It can't be merged: not a text file, or too large. The version you don't keep goes to the backups.".into()];
                let whole = |name: &str, m| format!("Keep {}", diff::describe(&format!("{name}'s version"), m));
                let answers = vec![
                    (whole(&here, c.local.as_ref()), Answer::Settle(c.path.clone(), Action::Push)),
                    (whole(&there, c.remote.as_ref()), Answer::Settle(c.path.clone(), Action::Pull)),
                    ("Decide later".into(), Answer::Cancel),
                ];
                self.overlay = Overlay::Ask(Ask::new(c.path, text, answers));
            }
            Err(e) => self.fail(format!("{e:#}")),
        }
    }

    /// The merge the user already started on, or a new one. None if a version isn't text.
    fn load_merge(&mut self, c: &Change) -> Result<Option<Merge>> {
        if c.merged.is_some() {
            return Ok(c.merged.clone());
        }
        let texts = diff::texts(&self.ctx, c)?;
        if !engine::changed_since_scan(&self.ctx, &[c])?.is_empty() {
            self.rescan(self.item_cursor);
            bail!("{} changed since the scan, so it is being scanned again.", c.path);
        }
        let Some([here, there]) = texts else { return Ok(None) };
        let baseline = self.jobs.state.lock().unwrap().baseline.get(&c.path).cloned().unwrap_or_default();
        let old = base::find(&self.ctx.peer, &c.path, &baseline)
            .or_else(|| baseline.values().next().and_then(|m| merge::shared_text(&here, &there, m.size)));
        Ok(Some(Merge::new(old.as_deref(), &here, &there)))
    }

    /// Close the resolver and store its merge in the change it belongs to.
    fn close_resolver(&mut self) -> Option<&mut Change> {
        let Overlay::Resolve(r, was) = std::mem::replace(&mut self.overlay, Overlay::None) else { return None };
        let same = |c: &Change| (&c.local, &c.remote) == (&was.local, &was.remote);
        if !self.view().and_then(|v| v.change_mut(&r.path)).is_some_and(|c| same(c)) {
            self.fail(format!("{} changed while you were resolving it, so please do it again.", r.path));
            return None;
        }
        let c = self.view()?.change_mut(&r.path)?;
        c.merged = Some(r.merge);
        Some(c)
    }

    fn finish_resolver(&mut self, sync: bool) {
        let Some(c) = self.close_resolver() else { return };
        let is_only = |side| c.merged.as_ref().is_some_and(|m| m.is_only(side));
        let action = if is_only(&Pick::Here) {
            Action::Push
        } else if is_only(&Pick::There) {
            Action::Pull
        } else {
            Action::Merge
        };
        c.set(action);
        let path = c.path.clone();
        if let Some(v) = self.view() {
            v.rebuild();
        }
        if sync { self.open_sync(Scope::Row) } else { self.say_resolved(&path) }
    }

    /// Left before the end: the picks stay for next time, but there may be nothing to sync yet.
    fn leave_resolver(&mut self) {
        let Some(c) = self.close_resolver() else { return };
        if c.action == Action::Merge && !c.valid(Action::Merge) {
            c.reset();
        }
        if let Some(v) = self.view() {
            v.rebuild();
        }
    }

    fn say_resolved(&mut self, path: &str) {
        let name = path.rsplit('/').next().unwrap_or(path);
        self.say(format!("{name} is resolved. Press o to sync only this file."));
    }

    /// Leave the terminal to `errand`, then take it back.
    fn step_aside<R>(&self, term: &mut DefaultTerminal, errand: impl FnOnce() -> R) -> Result<R> {
        ratatui::restore();
        stdout().execute(cursor::Show)?;
        self.ours.store(false, SeqCst);
        let result = errand();
        self.ours.store(true, SeqCst);
        enable_raw_mode()?;
        stdout().execute(EnterAlternateScreen)?;
        term.clear()?;
        Ok(result)
    }

    fn edit_place(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        let Overlay::Resolve(r, _) = &self.overlay else { return Ok(()) };
        let edited = self.step_aside(term, || editor::edit(&r.path, &r.draft()))?;
        let Overlay::Resolve(r, _) = &mut self.overlay else { return Ok(()) };
        match edited {
            Ok(text) => r.edited(text),
            Err(e) => r.say(format!("{e:#}")),
        }
        Ok(())
    }

    /// Get access to what kept files from being synced, then sync those files.
    fn take_blockers(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        let Overlay::Running(Run { changes, done: Some(Ok(report)), .. }) = &self.overlay else { return Ok(()) };
        let failed: HashSet<&str> = report.failed.iter().map(|(path, _)| path.as_str()).collect();
        let left: Vec<Change> = changes.iter().filter(|c| failed.contains(c.path.as_str())).cloned().collect();
        let taken = self.step_aside(term, || {
            access::take(&self.ctx, &left.iter().collect::<Vec<_>>()).inspect_err(|e| {
                println!("\n{e:#}\nPress Enter to go back to hsync.");
                let _ = stdin().read_line(&mut String::new());
            })
        })?;
        match taken {
            Ok(()) => self.sync(left),
            Err(e) => self.fail(format!("{e:#}")),
        }
        Ok(())
    }

    fn rescan(&mut self, i: usize) {
        if let Some(it) = self.items.get_mut(i).filter(|i| !i.scanning) {
            it.scanning = true;
            self.jobs.scan(&it.path);
        }
    }

    /// Rescan every item, the one under the cursor first.
    fn rescan_all(&mut self) {
        let n = self.items.len();
        for i in 0..n {
            self.rescan((self.item_cursor + i) % n);
        }
    }

    /// Ask how much to sync, with `scope` chosen to begin with.
    fn open_sync(&mut self, mut scope: Scope) {
        let Some(it) = self.items.get(self.item_cursor) else {
            return self.fail("Nothing is tracked yet. Press a to add folders or files.");
        };
        let name = it.path.clone();
        let scopes = self.scopes();
        if !scopes.contains(&scope) {
            scope = Scope::Item;
        }
        if scope != Scope::All && it.view().is_none() {
            return self.fail(format!("{name} has to be scanned first."));
        }
        if scope == Scope::Row
            && let Some((v, Row::File { idx, .. })) = self.row()
            && v.changes[*idx].unresolved()
        {
            let c = v.changes[*idx].clone();
            return self.resolve(c);
        }
        if self.to_sync(scope).is_empty() && !self.scanning(scope) {
            let place = match scope {
                Scope::Row => "this folder".into(),
                Scope::Item => name,
                Scope::All => "any tracked folder".into(),
            };
            let conflicts = self.inside(scope).iter().any(|(_, c)| c.unresolved());
            let hint = if conflicts { "Resolve a conflict with Enter" } else { "Mark files with space, → ← or x" };
            return self.fail(format!("Nothing is marked in {place}. {hint} first."));
        }
        self.overlay = Overlay::Sync(SyncDialog::new(scopes, scope));
    }

    fn start_sync(&mut self, scope: Scope) {
        if !self.scanning(scope) {
            self.sync(self.to_sync(scope).into_iter().map(|(_, c)| c.clone()).collect());
        }
    }

    fn sync(&mut self, changes: Vec<Change>) {
        if changes.is_empty() {
            return;
        }
        let mut items = vec![];
        for it in self.items.iter_mut().filter(|it| changes.iter().any(|c| under(&c.path, &it.path))) {
            it.scanning = true;
            items.push(it.path.clone());
        }
        let (changes, stop) = (Arc::new(changes), Arc::new(Stop::default()));
        self.jobs.sync(changes.clone(), items, stop.clone());
        self.overlay = Overlay::Running(Run { changes, phase: "starting".into(), percent: None, rate: String::new(), stop, done: None });
    }

    fn untrack(&mut self, path: &str) {
        match State::update(&self.ctx.peer, |st| st.remove_item(path)) {
            Ok((fresh, ())) => {
                *self.jobs.state.lock().unwrap() = fresh;
                base::forget(path);
                self.items.retain(|i| i.path != path);
                self.item_cursor = self.item_cursor.min(self.items.len().saturating_sub(1));
                self.focus = Focus::Items;
                self.say(format!("Stopped tracking {path}. No files were touched."));
            }
            Err(e) => self.fail(format!("{e:#}")),
        }
    }

    /// Track new paths and scan them. Returns true if every path was added.
    fn add_items(&mut self, picks: &[String]) -> bool {
        let results = State::update(&self.ctx.peer, |st| picks.iter().map(|p| (p.clone(), st.add_item(p))).collect::<Vec<_>>());
        let (fresh, results) = match results {
            Ok(r) => r,
            Err(e) => {
                self.fail(format!("{e:#}"));
                return false;
            }
        };
        let (mut msgs, mut errors, mut added) = (vec![], vec![], vec![]);
        for (p, r) in results {
            match r {
                Ok(m) => {
                    msgs.push(m);
                    added.push(p);
                }
                Err(e) => errors.push(e),
            }
        }
        self.items.retain(|i| fresh.items.contains(&i.path));
        self.items.extend(added.iter().map(|p| Item::new(p)));
        self.items.sort_by(|a, b| a.path.cmp(&b.path));
        *self.jobs.state.lock().unwrap() = fresh;
        for p in &added {
            self.item_cursor = self.items.iter().position(|i| &i.path == p).unwrap_or(0);
            self.rescan(self.item_cursor);
        }
        if errors.is_empty() {
            self.say(msgs.join("; "));
            true
        } else {
            self.fail(errors.join("; "));
            false
        }
    }
}
