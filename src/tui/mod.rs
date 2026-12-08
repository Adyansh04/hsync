//! Interactive mode. Scans and syncs run on a worker thread; the UI thread only
//! draws and handles keys, and hears back through a channel.
mod browser;
mod diff_pane;
mod draw;
mod view;

use crate::diff;
use crate::engine::{self, Ctx, ItemScan, Progress, Report};
use crate::plan::{Action, Change, Row, Status};
use crate::scan::Meta;
use crate::side::Side;
use crate::state::State;
use crate::util::under;
use anyhow::Result;
use browser::{Browser, Outcome};
use diff_pane::DiffPane;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use view::View;

enum Job {
    Scan(String),
    Apply(Vec<Change>, Vec<String>),
}

enum Msg {
    Scanned(String, Result<ItemScan, String>),
    Progress(Progress),
    Applied(Result<Report, String>),
}

enum Scan {
    Running,
    Ready(View),
    Failed(String),
}

struct Item {
    path: String,
    scan: Scan,
}

#[derive(PartialEq, Eq)]
enum Focus {
    Items,
    Changes,
}

struct Run {
    phase: String,
    percent: Option<u8>,
    rate: String,
    done: Option<Result<Report, String>>,
}

enum Overlay {
    None,
    Help,
    Diff(DiffPane),
    Browser(Browser),
    Confirm,
    Running(Run),
    Untrack(String),
}

pub struct App {
    ctx: Arc<Ctx>,
    state: Arc<Mutex<State>>,
    items: Vec<Item>,
    item_cursor: usize,
    item_offset: usize,
    focus: Focus,
    overlay: Overlay,
    status: String,
    error: bool,
    searching: bool,
    jobs: Sender<Job>,
    msgs: Receiver<Msg>,
    pending: usize,
    page: usize,
    tick: usize,
    quit: bool,
    /// Item whose changes open as soon as its first scan arrives.
    open: Option<String>,
}

fn baseline_for(state: &State, item: &str) -> BTreeMap<String, BTreeMap<String, Meta>> {
    state
        .baseline
        .range(item.to_string()..)
        .take_while(|(p, _)| p.starts_with(item))
        .filter(|(p, _)| under(p, item))
        .map(|(p, m)| (p.clone(), m.clone()))
        .collect()
}

fn worker(ctx: Arc<Ctx>, state: Arc<Mutex<State>>, jobs: Receiver<Job>, msgs: Sender<Msg>) {
    let scan = |item: &str| -> Result<ItemScan, String> {
        let base = baseline_for(&state.lock().unwrap(), item);
        engine::scan_item(&ctx, item, &base).map_err(|e| format!("{e:#}"))
    };
    for job in jobs {
        match job {
            Job::Scan(item) => {
                let r = scan(&item);
                if msgs.send(Msg::Scanned(item, r)).is_err() {
                    return;
                }
            }
            Job::Apply(changes, items) => {
                let refs: Vec<&Change> = changes.iter().collect();
                let tx = msgs.clone();
                let result = engine::apply(&ctx, &refs, &|p| {
                    let _ = tx.send(Msg::Progress(p));
                });
                let _ = msgs.send(Msg::Progress(Progress::Phase("rescanning".into())));
                let mut save_err = None;
                for item in items {
                    let r = scan(&item);
                    if let Ok(s) = &r {
                        match State::update(&ctx.peer, |st| engine::refresh_baseline(&ctx, st, &item, s)) {
                            Ok((fresh, ())) => *state.lock().unwrap() = fresh,
                            Err(e) => save_err = Some(format!("{e:#}")),
                        }
                    }
                    let _ = msgs.send(Msg::Scanned(item, r));
                }
                let result = match (result, save_err) {
                    (Ok(mut rep), Some(e)) => {
                        rep.warnings.push(format!("sync done, but saving sync state failed: {e}"));
                        Ok(rep)
                    }
                    (r, _) => r.map_err(|e| format!("{e:#}")),
                };
                let _ = msgs.send(Msg::Applied(result));
            }
        }
    }
}

/// Run the UI on all tracked items, or only on `open` (items and a status note).
pub fn run(ctx: Ctx, state: State, open: Option<(Vec<String>, String)>) -> Result<()> {
    let ctx = Arc::new(ctx);
    let items = state
        .items
        .iter()
        .filter(|p| open.as_ref().is_none_or(|(only, _)| only.contains(p)))
        .map(|p| Item { path: p.clone(), scan: Scan::Running })
        .collect();
    let state = Arc::new(Mutex::new(state));
    let (jobs, jrx) = channel();
    let (mtx, msgs) = channel();
    {
        let (c, s) = (ctx.clone(), state.clone());
        std::thread::spawn(move || worker(c, s, jrx, mtx));
    }
    let mut app = App {
        ctx,
        state,
        items,
        item_cursor: 0,
        item_offset: 0,
        focus: Focus::Items,
        overlay: Overlay::None,
        status: String::new(),
        error: false,
        searching: false,
        jobs,
        msgs,
        pending: 0,
        page: 10,
        tick: 0,
        quit: false,
        open: None,
    };
    if let Some((only, note)) = open {
        if let [item] = only.as_slice() {
            app.open = Some(item.clone());
        }
        app.say(note);
    } else if app.items.is_empty() {
        app.say("Nothing tracked yet. Press a to add folders or files.");
    }
    app.rescan_all();
    let mut term = ratatui::init();
    let r = app.event_loop(&mut term);
    ratatui::restore();
    r
}

impl App {
    fn say(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.error = false;
    }

    fn fail(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.error = true;
    }

    fn submit(&mut self, job: Job) {
        self.pending += 1;
        let _ = self.jobs.send(job);
    }

    fn event_loop(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            while let Ok(m) = self.msgs.try_recv() {
                self.on_msg(m);
            }
            term.draw(|f| self.draw(f))?;
            if event::poll(Duration::from_millis(120))?
                && let Event::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
            {
                self.on_key(k);
            }
            self.tick = self.tick.wrapping_add(1);
        }
        Ok(())
    }

    fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::Scanned(path, r) => {
                self.pending = self.pending.saturating_sub(1);
                if let Some(it) = self.items.iter_mut().find(|i| i.path == path) {
                    it.scan = match r {
                        Ok(s) => Scan::Ready(View::new(&path, s)),
                        Err(e) => Scan::Failed(e),
                    };
                }
                if self.open.as_ref() == Some(&path) {
                    self.open = None;
                    if self.items.get(self.item_cursor).is_some_and(|i| i.path == path) && self.view().is_some() {
                        self.focus = Focus::Changes;
                    }
                }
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
            Msg::Applied(r) => {
                self.pending = self.pending.saturating_sub(1);
                match &r {
                    Ok(_) => self.say("Sync finished."),
                    Err(e) => self.fail(format!("Sync stopped: {e}")),
                }
                if let Overlay::Running(run) = &mut self.overlay {
                    run.done = Some(r);
                }
            }
        }
    }

    fn view(&mut self) -> Option<&mut View> {
        match &mut self.items.get_mut(self.item_cursor)?.scan {
            Scan::Ready(v) => Some(v),
            _ => None,
        }
    }

    fn syncing(&self) -> bool {
        matches!(&self.overlay, Overlay::Running(r) if r.done.is_none())
    }

    fn on_key(&mut self, k: KeyEvent) {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            if !self.syncing() {
                self.quit = true;
            }
            return;
        }
        if !matches!(self.overlay, Overlay::None) {
            self.overlay_key(k);
        } else if self.searching {
            self.search_key(k);
        } else {
            match k.code {
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Char('?') => self.overlay = Overlay::Help,
                KeyCode::Char('s') => self.confirm_sync(),
                KeyCode::Char('R') => self.rescan_all(),
                KeyCode::Char('r') => self.rescan_current(),
                KeyCode::Tab | KeyCode::BackTab => self.toggle_focus(),
                _ if self.focus == Focus::Items => self.items_key(k),
                _ => self.changes_key(k),
            }
        }
    }

    fn overlay_key(&mut self, k: KeyEvent) {
        let yes = matches!(k.code, KeyCode::Char('y') | KeyCode::Enter);
        let no = matches!(k.code, KeyCode::Char('n' | 'q') | KeyCode::Esc);
        match &mut self.overlay {
            Overlay::Help => self.overlay = Overlay::None,
            Overlay::Diff(d) => {
                if !d.on_key(k) {
                    self.overlay = Overlay::None;
                }
            }
            Overlay::Browser(b) => match b.on_key(k, &self.ctx.peer) {
                Outcome::Stay => {}
                Outcome::Close => self.overlay = Overlay::None,
                Outcome::Add(picks) => {
                    if self.add_items(&picks) {
                        self.overlay = Overlay::None;
                    }
                }
            },
            Overlay::Confirm if yes => self.start_sync(),
            Overlay::Confirm if no => self.overlay = Overlay::None,
            Overlay::Untrack(path) if yes => {
                let path = std::mem::take(path);
                self.overlay = Overlay::None;
                self.untrack(&path);
            }
            Overlay::Untrack(_) if no => self.overlay = Overlay::None,
            Overlay::Running(run) if run.done.is_some() => self.overlay = Overlay::None,
            Overlay::None | Overlay::Confirm | Overlay::Untrack(_) | Overlay::Running(_) => {}
        }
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
            KeyCode::Char('a') => {
                let dir = self.items.get(self.item_cursor).and_then(|i| i.path.rsplit_once('/')).map_or("", |(parent, _)| parent);
                self.overlay = Overlay::Browser(Browser::open(Side::Local, &self.ctx.peer, dir));
            }
            KeyCode::Char('x') | KeyCode::Delete => {
                if let Some(it) = self.items.get(self.item_cursor) {
                    self.overlay = Overlay::Untrack(it.path.clone());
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
            KeyCode::Char('c') => v.fold_all(),
            KeyCode::Char('f') => {
                v.filter = v.filter.next();
                v.cursor = 0;
                v.rebuild();
            }
            KeyCode::Char('/') => self.searching = true,
            KeyCode::Enter | KeyCode::Char('d') => match v.rows.get(v.cursor).cloned() {
                Some(Row::Dir { path, .. }) if k.code == KeyCode::Enter => v.toggle_fold(path),
                Some(Row::File { idx, .. }) => {
                    let c = v.changes[idx].clone();
                    self.open_diff(&c);
                }
                _ => {}
            },
            _ => {}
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
    /// Files that can't go that way are unselected for push/pull and kept as they were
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
                Action::Push => format!("{skipped} file(s) exist only on {there}, so they were unselected."),
                Action::Pull => format!("{skipped} file(s) exist only on {here}, so they were unselected."),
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

    fn rescan_current(&mut self) {
        if let Some(it) = self.items.get_mut(self.item_cursor) {
            it.scan = Scan::Running;
            let p = it.path.clone();
            self.submit(Job::Scan(p));
        }
    }

    /// Rescan every item, the one under the cursor first.
    fn rescan_all(&mut self) {
        let mut paths: Vec<String> = self.items.iter().map(|i| i.path.clone()).collect();
        let first = self.item_cursor.min(paths.len().saturating_sub(1));
        paths.rotate_left(first);
        for it in &mut self.items {
            it.scan = Scan::Running;
        }
        for p in paths {
            self.submit(Job::Scan(p));
        }
    }

    fn selected_changes(&self) -> Vec<(&str, &Change)> {
        self.items
            .iter()
            .filter_map(|i| match &i.scan {
                Scan::Ready(v) => Some(v.selected().map(move |c| (i.path.as_str(), c))),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn confirm_sync(&mut self) {
        if self.pending > 0 {
            self.fail("Wait for scanning to finish before syncing.");
        } else if self.selected_changes().is_empty() {
            self.fail("Nothing selected. Use space, ← → or x on the changes first.");
        } else {
            self.overlay = Overlay::Confirm;
        }
    }

    fn start_sync(&mut self) {
        let sel = self.selected_changes();
        let mut items: Vec<String> = sel.iter().map(|(i, _)| i.to_string()).collect();
        items.dedup();
        let changes: Vec<Change> = sel.into_iter().map(|(_, c)| c.clone()).collect();
        for it in &mut self.items {
            if items.contains(&it.path) {
                it.scan = Scan::Running;
            }
        }
        self.focus = Focus::Items;
        self.overlay = Overlay::Running(Run { phase: "starting".into(), percent: None, rate: String::new(), done: None });
        self.pending += items.len();
        self.submit(Job::Apply(changes, items));
    }

    fn untrack(&mut self, path: &str) {
        match State::update(&self.ctx.peer, |st| st.remove_item(path)) {
            Ok((fresh, ())) => {
                *self.state.lock().unwrap() = fresh;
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
        self.items.extend(added.iter().map(|p| Item { path: p.clone(), scan: Scan::Running }));
        self.items.sort_by(|a, b| a.path.cmp(&b.path));
        *self.state.lock().unwrap() = fresh;
        for p in &added {
            self.submit(Job::Scan(p.clone()));
        }
        if let Some(last) = added.last() {
            self.item_cursor = self.items.iter().position(|i| &i.path == last).unwrap_or(0);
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
