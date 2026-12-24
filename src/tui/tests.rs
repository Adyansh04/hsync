//! The app driven by key presses, with made-up scans instead of a second machine.
use super::*;
use crate::config::Config;
use crate::engine::ItemScan;
use crate::plan;
use crate::scan::{Listing, Meta};
use crate::side::Peer;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::collections::{BTreeMap, HashSet};

type Sides = (Option<i64>, Option<i64>, bool);

/// New on one machine, or known from an earlier sync and changed (or deleted) since.
const NEW_HERE: Sides = (Some(20), None, false);
const NEW_THERE: Sides = (None, Some(20), false);
const CONFLICT: Sides = (Some(20), Some(30), true);
const GONE_THERE: Sides = (Some(20), None, true);

fn scan(files: &[(&str, Sides)]) -> ItemScan {
    let meta = |mtime| Meta { kind: 'f', size: 100, mtime, link: String::new() };
    let side =
        |pick: fn(&Sides) -> Option<i64>| -> Listing { files.iter().filter_map(|(p, s)| Some((p.to_string(), meta(pick(s)?)))).collect() };
    let (local, remote) = (side(|s| s.0), side(|s| s.1));
    let old = |p: &str| (p.to_string(), ["here", "there"].map(|h| (h.to_string(), meta(10))).into());
    let baseline: BTreeMap<_, _> = files.iter().filter(|(_, s)| s.2).map(|(p, _)| old(p)).collect();
    let same = HashSet::new();
    let changes = plan::compute(&local, &remote, &baseline, "here", "there", &same);
    ItemScan { changes, warnings: vec![], local, remote, same }
}

const DOCS: [(&str, Sides); 5] = [
    ("docs/big.bin", NEW_HERE),
    ("docs/notes/a.md", NEW_HERE),
    ("docs/notes/b.md", NEW_THERE),
    ("docs/old.md", GONE_THERE),
    ("docs/plan.md", CONFLICT),
];

fn app() -> App {
    let peer = Peer { alias: "nowhere.invalid".into(), label: "cable".into(), host: "there".into() };
    let ctx = Ctx { cfg: Config::default(), peer, me: "here".into() };
    let state = State { items: vec!["docs".into(), "web".into()], ..Default::default() };
    let mut app = App::new(ctx, state, None);
    app.on_msg(Msg::Scanned("docs".into(), Ok(scan(&DOCS))));
    app.on_msg(Msg::Scanned("web".into(), Ok(scan(&[("web/index.html", NEW_THERE)]))));
    app
}

fn press(app: &mut App, keys: &str) {
    for c in keys.chars() {
        let code = match c {
            '\n' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            '\u{1b}' => KeyCode::Esc,
            '→' => KeyCode::Right,
            c => KeyCode::Char(c),
        };
        app.on_key(code.into());
    }
}

fn go_to(app: &mut App, path: &str) {
    app.focus = Focus::Changes;
    assert!(app.view().unwrap().go_to(path), "no row for {path}");
}

/// Press `key` and tell which files the sync dialog would sync.
fn asks_for(app: &mut App, key: &str) -> Vec<String> {
    press(app, key);
    let Overlay::Sync(d) = &app.overlay else { panic!("no sync dialog: {}", app.status) };
    let files = app.to_sync(d.scope()).iter().map(|(_, c)| c.path.clone()).collect();
    press(app, "\u{1b}");
    files
}

/// Open the resolver on docs/plan.md, as if both versions had been read.
fn open_resolver(app: &mut App) {
    go_to(app, "docs/plan.md");
    let change = app.view().unwrap().change_mut("docs/plan.md").unwrap().clone();
    let merge = change.merged.clone().unwrap_or_else(|| Merge::new(None, "a\nx\n", "a\ny\n"));
    let resolver = Resolver::new("docs/plan.md", merge, ["here".into(), "there".into()], [20, 30]);
    app.overlay = Overlay::Resolve(Box::new(resolver), Box::new(change));
}

#[test]
fn one_file_one_folder_one_item_or_everything() {
    let mut app = app();
    go_to(&mut app, "docs/big.bin");
    press(&mut app, " ");
    assert_eq!(asks_for(&mut app, "s"), ["docs/notes/a.md", "docs/notes/b.md"], "the unmarked file and the conflicts stay out");
    assert_eq!(asks_for(&mut app, "S"), ["docs/notes/a.md", "docs/notes/b.md", "web/index.html"]);
    assert_eq!(asks_for(&mut app, "o"), ["docs/big.bin"], "asked for by name, marked or not");
    go_to(&mut app, "docs/notes/b.md");
    assert_eq!(asks_for(&mut app, "o"), ["docs/notes/b.md"]);
    press(&mut app, " ");
    app.view().unwrap().cursor = 1;
    assert_eq!(asks_for(&mut app, "o"), ["docs/notes/a.md"], "in a folder only what is marked");
    press(&mut app, "\t");
    assert_eq!(asks_for(&mut app, "o"), ["docs/notes/a.md"], "in the tracked list o means the whole item");
}

#[test]
fn the_dialog_can_change_the_scope() {
    let mut app = app();
    go_to(&mut app, "docs/big.bin");
    press(&mut app, "o");
    for (key, scope) in [("j", Scope::Item), ("j", Scope::All), ("j", Scope::All), ("k", Scope::Item), ("o", Scope::Row), ("3", Scope::All)]
    {
        press(&mut app, key);
        assert!(matches!(&app.overlay, Overlay::Sync(d) if d.scope() == scope), "{key} {scope:?}");
    }
}

#[test]
fn n_finds_the_conflicts_of_every_item() {
    let mut app = app();
    press(&mut app, "jn");
    assert_eq!((app.item_cursor, app.focus == Focus::Changes), (0, true), "there is none in web");
    assert_eq!(app.inside(Scope::Row)[0].1.path, "docs/old.md");
    press(&mut app, "n");
    assert_eq!(app.inside(Scope::Row)[0].1.path, "docs/plan.md");
    press(&mut app, "→n→n");
    assert_eq!(app.status, "No conflicts left.");
}

#[test]
fn nothing_marked_says_what_to_do() {
    let mut app = app();
    go_to(&mut app, "docs/notes/a.md");
    press(&mut app, "as");
    assert!(matches!(app.overlay, Overlay::None) && app.error);
    assert!(app.status.contains("Nothing is marked in docs"), "{}", app.status);
}

#[test]
fn a_file_deleted_there_and_changed_here_needs_an_answer() {
    let mut app = app();
    go_to(&mut app, "docs/old.md");
    press(&mut app, "o");
    assert!(matches!(app.overlay, Overlay::Ask(_)), "o asks first");
    press(&mut app, "3o\u{1b}");
    assert!(app.view().unwrap().change_mut("docs/old.md").unwrap().unresolved());
    press(&mut app, "\n1");
    assert_eq!(asks_for(&mut app, "o"), ["docs/old.md"]);
    assert_eq!(app.view().unwrap().change_mut("docs/old.md").unwrap().action, Action::Push);
}

#[test]
fn a_resolved_conflict_syncs_and_survives_a_rescan() {
    let mut app = app();
    open_resolver(&mut app);
    press(&mut app, "3\n");
    assert_eq!(asks_for(&mut app, "o"), ["docs/plan.md"]);
    app.on_msg(Msg::Scanned("docs".into(), Ok(scan(&DOCS))));
    let c = app.view().unwrap().change_mut("docs/plan.md").unwrap();
    assert_eq!((c.action, c.merged.as_ref().unwrap().text().unwrap().as_str()), (Action::Merge, "a\nx\ny\n"));

    press(&mut app, "q");
    assert!(matches!(app.overlay, Overlay::Ask(_)) && !app.quit, "work that isn't synced yet");
    press(&mut app, "1");

    let mut files = DOCS;
    files[4].1 = (Some(20), Some(40), true);
    app.on_msg(Msg::Scanned("docs".into(), Ok(scan(&files))));
    assert!(app.view().unwrap().change_mut("docs/plan.md").unwrap().unresolved(), "it changed, so the picks are void");
    assert!(app.error && app.status.contains("docs/plan.md"), "{}", app.status);
    press(&mut app, "q");
    assert!(app.quit);
}

#[test]
fn picks_stay_when_the_resolver_is_left_early() {
    let mut app = app();
    open_resolver(&mut app);
    press(&mut app, "→\u{1b}");
    let c = app.view().unwrap().change_mut("docs/plan.md").unwrap();
    assert!(c.unresolved() && c.merged.as_ref().unwrap().places[0].pick == Some(Pick::Here));
    open_resolver(&mut app);
    press(&mut app, "\n\n");
    let c = app.view().unwrap().change_mut("docs/plan.md").unwrap();
    assert_eq!((c.action, c.selected), (Action::Push, true), "only this machine's lines: a plain copy");
}

fn finished(done: Option<Result<Report, String>>) -> Overlay {
    Overlay::Running(Run {
        changes: Arc::default(),
        phase: "copying".into(),
        percent: Some(40),
        rate: "1MB/s".into(),
        stop: Arc::default(),
        done,
    })
}

/// A sync that left docs/big.bin out, because root owns docs/ on the other machine.
fn left_out() -> Report {
    let blocker = Blocker { side: Side::Remote, path: "docs".into(), is_dir: true, owner: Some("root".into()) };
    Report { failed: vec![("docs/big.bin".into(), access::REASON.into())], blockers: vec![blocker], ..Default::default() }
}

#[test]
fn p_gets_access_to_what_was_left_out() {
    let mut app = app();
    app.overlay = finished(Some(Ok(left_out())));
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let screen = term.backend().to_string();
    for text in ["1 file(s) could not be synced", "there: docs/ (belongs to root)", "p  make them yours with sudo, then sync"] {
        assert!(screen.contains(text), "no {text:?} in\n{screen}");
    }
    press(&mut app, "p");
    assert!(matches!((&app.errand, &app.overlay), (Some(Errand::Take), Overlay::Running(_))), "the report stays open for it");
    app.errand = None;
    press(&mut app, "\u{1b}");
    assert!(app.errand.is_none() && matches!(app.overlay, Overlay::None));

    app.overlay = finished(Some(Ok(Report::default())));
    press(&mut app, "p");
    assert!(app.errand.is_none() && matches!(app.overlay, Overlay::None), "nothing to get access to");
}

#[test]
fn every_screen_draws_at_any_size() {
    let draw = |app: &mut App| {
        for (w, h) in [(1, 1), (8, 3), (30, 10), (80, 24), (200, 60)] {
            Terminal::new(TestBackend::new(w, h)).unwrap().draw(|f| app.draw(f)).unwrap();
        }
    };
    for keys in ["", "\t", "\tn", "\tn\n", "?", "\to", "S", "x", "\t/no"] {
        let mut app = app();
        press(&mut app, keys);
        draw(&mut app);
    }
    let mut app = app();
    open_resolver(&mut app);
    draw(&mut app);
    let stopped = Err("first line\nsecond line".into());
    for done in [None, Some(Ok(Report::default())), Some(Ok(left_out())), Some(stopped)] {
        app.overlay = finished(done);
        draw(&mut app);
    }
}
