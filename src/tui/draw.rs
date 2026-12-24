use super::text::{fit, hints, width, wrap};
use super::view::View;
use super::{App, Focus, Item, Overlay};
use crate::access::{self, Blocker};
use crate::engine::Report;
use crate::plan::{Action, Change, Row, Status};
use crate::scan::Meta;
use crate::side::Side;
use crate::util::{ago, human_size};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Gauge, Paragraph, Wrap};
use std::fmt::Write as _;

pub(super) const DIM: Style = Style::new().fg(Color::DarkGray);
/// Colors for text and arrows: from this machine, from the other one, typed by the user.
pub(super) const HERE: Color = Color::Green;
pub(super) const THERE: Color = Color::Cyan;
pub(super) const EDITED: Color = Color::Magenta;

impl App {
    pub(super) fn draw(&mut self, f: &mut Frame) {
        let [head, body, foot] = Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(2)]).areas(f.area());
        let [left, right] = Layout::horizontal([Constraint::Percentage(32), Constraint::Percentage(68)]).areas(body);
        self.page = right.height.saturating_sub(3).max(1) as usize;
        self.draw_header(f, head);
        self.draw_items(f, left);
        self.draw_changes(f, right);
        self.draw_footer(f, foot);
        let tracked: Vec<String> = self.items.iter().map(|i| i.path.clone()).collect();
        let (here, there) = (self.ctx.here(), self.ctx.there());
        match &mut self.overlay {
            Overlay::Diff(d) => d.draw(f),
            Overlay::Browser(b) => b.draw(f, if b.side() == Side::Local { &here } else { &there }, &tracked),
            Overlay::Resolve(r, _) => r.draw(f),
            _ => {}
        }
        match &self.overlay {
            Overlay::Help => draw_help(f),
            Overlay::Ask(a) => a.draw(f),
            Overlay::Sync(d) => self.draw_sync(f, d),
            Overlay::Running(..) => self.draw_running(f),
            _ => {}
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let mut spans = vec![
            Span::styled(" hsync ", Style::new().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(format!("  {} ⇄ {} ", self.ctx.here(), self.ctx.there())),
            Span::styled(format!(" via {} ({})", self.ctx.peer.label, self.ctx.peer.alias), DIM),
        ];
        if self.items.iter().any(|i| i.scanning) {
            let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][self.tick % 10];
            spans.push(Span::styled(format!("   {spin} working"), Style::new().fg(Color::Yellow)));
        }
        f.render_widget(Line::from(spans), area);
    }

    fn draw_items(&mut self, f: &mut Frame, area: Rect) {
        let active = self.focus == Focus::Items && matches!(self.overlay, Overlay::None);
        let block = pane(" Tracked ", active);
        let inner = block.inner(area);
        f.render_widget(block, area);
        let (w, h) = (inner.width as usize, inner.height as usize);
        scroll_into_view(self.item_cursor, &mut self.item_offset, h);
        let lines: Vec<Line> = self
            .items
            .iter()
            .enumerate()
            .skip(self.item_offset)
            .take(h)
            .map(|(i, it)| {
                let (summary, style) = item_summary(it);
                let name_w = w.saturating_sub(width(&summary) + 3);
                let name = fit(&it.path, name_w);
                let gap = name_w.saturating_sub(width(&name)) + 1;
                let line = Line::from(vec![
                    Span::raw(if i == self.item_cursor { "▸ " } else { "  " }),
                    Span::raw(name),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(summary, style),
                ]);
                if i == self.item_cursor {
                    line.style(Style::new().bg(if active { Color::DarkGray } else { Color::Reset }).add_modifier(Modifier::BOLD))
                } else {
                    line
                }
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_changes(&mut self, f: &mut Frame, area: Rect) {
        let active = self.focus == Focus::Changes && matches!(self.overlay, Overlay::None);
        let (here, there) = (self.ctx.here(), self.ctx.there());
        let searching = self.searching;
        let Some(it) = self.items.get_mut(self.item_cursor) else {
            f.render_widget(pane(" Changes ", false), area);
            return;
        };
        let v = match (&it.error, &mut it.view) {
            (None, Some(v)) => v,
            (error, _) => {
                let (text, color) = match error {
                    Some(e) => (format!("Scan failed:\n{e}\n\nPress r to retry."), Color::Red),
                    None => ("scanning both machines…".into(), Color::Yellow),
                };
                let block = pane(&format!(" {} ", it.path), active);
                let inner = block.inner(area);
                f.render_widget(block, area);
                f.render_widget(Paragraph::new(text).style(Style::new().fg(color)).wrap(Wrap { trim: false }), inner);
                return;
            }
        };
        let (count, bytes) = v.selected().fold((0, 0), |(n, b), c| (n + 1, b + c.bytes()));
        let mut top = format!(" {} · {} change(s) · filter: {} ", it.path, v.changes.len(), v.filter.name());
        if !v.search.is_empty() || searching {
            let _ = write!(top, "· /{}{} ", v.search, if searching { "▏" } else { "" });
        }
        let undecided = v.changes.iter().filter(|c| c.unresolved()).count();
        let mut bottom = Line::default();
        if undecided > 0 {
            bottom.push_span(Span::styled(format!(" {undecided} conflict(s), n finds the next ·"), Style::new().fg(Color::Yellow)));
        }
        bottom.push_span(Span::raw(format!(" {count} marked · {} ", human_size(bytes))));
        let hint = "· s to sync ";
        if count > 0 && bottom.width() + width(hint) + 2 <= area.width as usize {
            bottom.push_span(Span::raw(hint));
        }
        let block = pane(&top, active).title_bottom(bottom.right_aligned());
        let inner = block.inner(area);
        f.render_widget(block, area);

        let mut body: Vec<Line> = v.warnings.iter().map(|w| Line::styled(format!("⚠ {w}"), Style::new().fg(Color::Yellow))).collect();
        if v.rows.is_empty() {
            let msg =
                if v.changes.is_empty() { "✓ Both machines have identical copies." } else { "No changes match the filter or search." };
            body.push(Line::styled(msg, Style::new().fg(Color::Green)));
            f.render_widget(Paragraph::new(body), inner);
            return;
        }
        let h = (inner.height as usize).saturating_sub(body.len()).max(1);
        scroll_into_view(v.cursor, &mut v.offset, h);
        let w = inner.width as usize;
        for (n, row) in v.rows.iter().enumerate().skip(v.offset).take(h) {
            let line = match row {
                Row::Dir { path, depth, first, last, collapsed } => folder_line(v, path, *depth, &v.visible[*first..*last], *collapsed),
                Row::File { idx, depth } => file_line(&v.changes[*idx], *depth, w, &here, &there),
            };
            body.push(if n == v.cursor && active { line.style(Style::new().bg(Color::DarkGray)) } else { line });
        }
        f.render_widget(Paragraph::new(body), inner);
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let cols = area.width.saturating_sub(1) as usize;
        let keys = match (&self.overlay, &self.focus) {
            _ if self.searching => hints(&["type to filter", "Enter keep", "Esc clear"], cols),
            (Overlay::None, Focus::Items) => hints(
                &[
                    "↑↓ move",
                    "Enter open",
                    "s sync this one",
                    "S sync all",
                    "n next conflict",
                    "a add",
                    "x untrack",
                    "r rescan",
                    "q quit",
                    "? help",
                ],
                cols,
            ),
            (Overlay::None, Focus::Changes) => match self.row() {
                Some((v, Row::File { idx, .. })) if v.changes[*idx].status == Status::Conflict => {
                    let [mine, theirs] = [format!("→ keep {}'s", self.ctx.here()), format!("← keep {}'s", self.ctx.there())];
                    hints(&["Enter resolve", &mine, &theirs, "o sync only this", "s sync", "u undo", "? help"], cols)
                }
                Some((v, Row::File { idx, .. })) if v.changes[*idx].status == Status::DeleteConflict => {
                    hints(&["Enter decide", "o sync only this", "s sync", "u undo", "? help"], cols)
                }
                row => {
                    let enter = if matches!(row, Some((_, Row::Dir { .. }))) { "Enter fold" } else { "Enter diff" };
                    hints(
                        &["space mark", "→ ← push/pull", "o sync only this", "s sync", enter, "x delete", "> < all", "u reset", "? help"],
                        cols,
                    )
                }
            },
            _ => String::new(),
        };
        let [k, s] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
        f.render_widget(Line::styled(format!(" {keys}"), DIM), k);
        let color = if self.error { Color::Red } else { Color::Green };
        f.render_widget(Line::styled(format!(" {}", self.status), Style::new().fg(color)), s);
    }

    fn draw_running(&self, f: &mut Frame) {
        let Overlay::Running(run) = &self.overlay else { return };
        let cols = f.area().width.min(76);
        let lines = match &run.done {
            Some(Ok(r)) => self.report(r),
            Some(Err(e)) => {
                let mut lines = vec![Line::styled("✗ Sync stopped", Style::new().fg(Color::Red).add_modifier(Modifier::BOLD))];
                lines.extend(e.lines().map(Line::raw));
                lines
            }
            None => vec![],
        };
        let mut rows: Vec<Line> = lines.iter().flat_map(|l| wrap(l, cols.saturating_sub(2) as usize, 2)).collect();
        if !run.blockers().is_empty() {
            let sudo = run.blockers().iter().any(|b| b.owner.is_some());
            let label = if sudo { " make them yours with sudo, then sync     " } else { " unlock them, then sync     " };
            rows.extend([Line::default(), Line::from(vec![key_cap("p"), Span::raw(label), key_cap("Esc"), Span::raw(" close")])]);
        } else if run.done.is_some() {
            rows.push(Line::styled("press any key", DIM));
        }
        let area = centered_fixed(f.area(), cols, (rows.len() as u16 + 2).max(8));
        f.render_widget(Clear, area);
        let block = Block::bordered().title(" Syncing ").border_style(Style::new().fg(Color::Cyan));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if run.done.is_some() {
            return f.render_widget(Paragraph::new(rows), inner);
        }
        let [phase, gauge, _, hint] =
            Layout::vertical([Constraint::Length(2), Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(inner);
        f.render_widget(Paragraph::new(run.phase.as_str()), phase);
        let pct = run.percent.unwrap_or(0).min(100);
        let bar = Gauge::default().gauge_style(Style::new().fg(Color::Cyan)).percent(pct.into()).label(format!("{pct}%  {}", run.rate));
        f.render_widget(bar, gauge);
        f.render_widget(Line::styled("Esc stops it; finished files stay.", DIM), hint);
    }

    fn report(&self, r: &Report) -> Vec<Line<'static>> {
        /// Lines per list; the log has everything.
        const SHOWN: usize = 6;
        let there = self.ctx.there();
        let warn = Style::new().fg(Color::Yellow);
        let list = |lines: &mut Vec<Line<'static>>, all: Vec<String>| {
            let more = all.len().saturating_sub(SHOWN);
            lines.extend(all.into_iter().take(SHOWN).map(|l| Line::styled(l, warn)));
            if more > 0 {
                lines.push(Line::styled(format!("… and {more} more, see hsync log 1"), warn));
            }
        };
        let (title, style) = match r.failed.len() {
            0 => ("✓ Sync finished".to_string(), Style::new().fg(Color::Green)),
            n => (format!("! {n} file(s) could not be synced"), warn),
        };
        let size = if r.bytes > 0 && r.failed.is_empty() { format!(" · {}", human_size(r.bytes)) } else { String::new() };
        let mut lines = vec![Line::from(vec![Span::styled(title, style.add_modifier(Modifier::BOLD)), Span::raw(size)])];
        let copied = r.pushed + r.pulled;
        let deleted = r.deleted_here + r.deleted_there;
        if copied > 0 {
            lines.push(Line::raw(format!("{} to {there}, {} from {there}", r.pushed, r.pulled)));
        }
        if r.merged > 0 {
            lines.push(Line::raw(format!("merged {} on both machines", r.merged)));
        }
        if deleted > 0 {
            lines.push(Line::raw(format!("removed {} here, {} there", r.deleted_here, r.deleted_there)));
        }
        if copied + r.merged + deleted > 0 {
            lines.push(Line::styled(format!("backups: ~/{}", r.backup), DIM));
        }
        let others = r.failed.iter().filter(|(_, reason)| reason != access::REASON);
        list(
            &mut lines,
            others.map(|(path, reason)| format!("⚠ {path}: {reason}")).chain(r.warnings.iter().map(|w| format!("⚠ {w}"))).collect(),
        );
        if !r.blockers.is_empty() {
            lines.extend([Line::default(), Line::raw("You have no access to these, so what needs them was left out:")]);
            list(&mut lines, r.blockers.iter().map(|b| self.describe_blocker(b)).collect());
        }
        lines
    }

    fn describe_blocker(&self, b: &Blocker) -> String {
        let machine = if b.side == Side::Local { self.ctx.here() } else { self.ctx.there() };
        let slash = if b.is_dir { "/" } else { "" };
        let whose = b.owner.as_ref().map_or("yours, but locked".into(), |o| format!("belongs to {o}"));
        format!("{machine}: {}{slash} ({whose})", b.path)
    }
}

fn pane(title: &str, active: bool) -> Block<'static> {
    Block::bordered().title(title.to_string()).border_style(if active { Style::new().fg(Color::Cyan) } else { DIM })
}

fn item_summary(it: &Item) -> (String, Style) {
    let v = match (&it.error, &it.view) {
        (Some(_), _) => return ("error".into(), Style::new().fg(Color::Red)),
        (_, None) => return ("scanning…".into(), Style::new().fg(Color::Yellow)),
        (_, Some(v)) if v.changes.is_empty() => return ("✓ in sync".into(), Style::new().fg(Color::Green)),
        (_, Some(v)) => v,
    };
    let marked: Vec<&Change> = v.selected().collect();
    let undecided = v.changes.iter().filter(|c| c.unresolved()).count();
    let open = v.changes.iter().filter(|c| !c.selected && c.action != Action::None).count();
    let mut parts = vec![tally(&marked)];
    parts.extend([("!", undecided), ("?", open)].iter().filter(|(_, n)| *n > 0).map(|(sym, n)| format!("{sym}{n}")));
    parts.retain(|p| !p.is_empty());
    let color = if undecided > 0 { Color::Yellow } else { Color::Cyan };
    (parts.join(" "), Style::new().fg(color))
}

/// Changes per direction, like "→2 ←1 ⇄1 ✗3".
pub(super) fn tally(changes: &[&Change]) -> String {
    let n = |a: &[Action]| changes.iter().filter(|c| a.contains(&c.action)).count();
    [
        ("→", n(&[Action::Push])),
        ("←", n(&[Action::Pull])),
        ("⇄", n(&[Action::Merge])),
        ("✗", n(&[Action::DeleteLocal, Action::DeleteRemote])),
    ]
    .iter()
    .filter(|(_, n)| *n > 0)
    .map(|(sym, n)| format!("{sym}{n}"))
    .collect::<Vec<_>>()
    .join(" ")
}

pub(super) fn arrow(a: Action) -> &'static str {
    match a {
        Action::Push => "→",
        Action::Pull => "←",
        Action::Merge => "⇄",
        Action::DeleteLocal => "✗ here",
        Action::DeleteRemote => "✗ there",
        Action::None => "·",
    }
}

fn short(m: &Meta) -> String {
    if m.kind == 'l' { format!("→ {}", m.link) } else { human_size(m.size) }
}

fn folder_line(v: &View, path: &str, depth: usize, members: &[usize], collapsed: bool) -> Line<'static> {
    let members: Vec<&Change> = members.iter().map(|&i| &v.changes[i]).collect();
    let marked: Vec<&&Change> = members.iter().filter(|c| c.selected).collect();
    let undecided = members.iter().filter(|c| c.unresolved()).count();
    let mark = if members.iter().all(|c| c.action == Action::None) {
        "[!]"
    } else if marked.is_empty() {
        "[ ]"
    } else if marked.len() == members.len() {
        "[x]"
    } else {
        "[-]"
    };
    let name = path.rsplit('/').next().unwrap_or(path);
    let bytes: u64 = marked.iter().map(|c| c.bytes()).sum();
    let size = if bytes > 0 { format!(" · {}", human_size(bytes)) } else { String::new() };
    let mut spans = vec![
        Span::raw(format!("{}{mark} ", "  ".repeat(depth))),
        Span::styled(format!("{} {name}/", if collapsed { "▸" } else { "▾" }), Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD)),
        Span::styled(format!("  {} item(s), {} marked{size}", members.len(), marked.len()), DIM),
    ];
    if undecided > 0 {
        spans.push(Span::styled(format!(" · {undecided} conflict(s)"), Style::new().fg(Color::Yellow)));
    }
    Line::from(spans)
}

fn file_line(c: &Change, depth: usize, cols: usize, here: &str, there: &str) -> Line<'static> {
    let name = c.path.rsplit('/').next().unwrap_or(&c.path).to_string();
    let color = match c.action {
        Action::Push => HERE,
        Action::Pull => THERE,
        Action::Merge => EDITED,
        Action::DeleteLocal | Action::DeleteRemote => Color::Red,
        Action::None => Color::DarkGray,
    };
    let mark = if c.action == Action::None {
        "[!]"
    } else if c.selected {
        "[x]"
    } else {
        "[ ]"
    };
    let arrow_style = if c.selected { Style::new().fg(color).add_modifier(Modifier::BOLD) } else { DIM };
    let warn = Style::new().fg(Color::Yellow);
    let (label, status_style) = match c.status {
        s if c.unresolved() => (s.label(), warn.add_modifier(Modifier::BOLD)),
        s if s.is_conflict() => ("resolved", Style::new().fg(Color::Green)),
        s if s.is_deletion() => (s.label(), Style::new().fg(Color::Red)),
        s => (s.label(), DIM),
    };
    let indent = "  ".repeat(depth);
    let lead = width(&indent) + 12;
    let info_w = (cols * 2 / 5).clamp(12, 44).min(cols.saturating_sub(40));
    let info = details(c, here, there).into_iter().find(|d| width(d) <= info_w).unwrap_or_default();
    let name = fit(&name, cols.saturating_sub(lead + 16 + info_w));
    let gap = cols.saturating_sub(lead + width(&name) + 15 + info_w).max(1);
    Line::from(vec![
        Span::styled(format!("{indent}{mark} "), if c.unresolved() { warn } else { Style::new() }),
        Span::styled(format!("{:<7} ", arrow(c.action)), arrow_style),
        Span::raw(name),
        Span::raw(" ".repeat(gap)),
        Span::styled(format!("{label:<14} "), status_style),
        Span::styled(info, if c.unresolved() { warn } else { DIM }),
    ])
}

/// What there is to know about a change, from most to least detailed.
fn details(c: &Change, here: &str, there: &str) -> Vec<String> {
    let texts = |t: &[&str]| t.iter().map(ToString::to_string).collect();
    match (c.status, c.action) {
        (Status::TypeMismatch, _) => return texts(&["rename or remove one by hand", "fix by hand"]),
        (Status::Conflict, Action::None) => {
            return texts(&["changed on both · Enter to resolve", "Enter to resolve", "press Enter"]);
        }
        (Status::DeleteConflict, Action::None) => {
            let (gone, kept) = if c.local.is_none() { (here, there) } else { (there, here) };
            return vec![format!("changed on {kept}, gone on {gone} · Enter"), "Enter to decide".into(), "press Enter".into()];
        }
        (Status::Conflict | Status::DeleteConflict, Action::Merge) => return texts(&["merged, for both machines", "merged"]),
        (Status::Conflict | Status::DeleteConflict, Action::Push) => return vec![format!("keeps {here}'s version"), here.into()],
        (Status::Conflict | Status::DeleteConflict, Action::Pull) => return vec![format!("keeps {there}'s version"), there.into()],
        (Status::DeleteConflict, _) => return texts(&["deleted on both machines", "deleted"]),
        _ => {}
    }
    match (&c.local, &c.remote) {
        (Some(l), Some(r)) if l.kind == 'f' && r.kind == 'f' => {
            let (who, side, t) = if l.mtime >= r.mtime { (here, "here", l.mtime) } else { (there, "there", r.mtime) };
            let newer = format!("{who} newer · {}", ago(t));
            let sizes = format!("{} | {} · {newer}", human_size(l.size), human_size(r.size));
            vec![sizes, newer, format!("{who} newer"), format!("newer {side}")]
        }
        (Some(l), Some(r)) => vec![format!("{} | {}", short(l), short(r))],
        (Some(m), None) | (None, Some(m)) => vec![format!("{} · {}", short(m), ago(m.mtime)), short(m)],
        (None, None) => vec![],
    }
}

pub(super) fn scroll_into_view(cursor: usize, offset: &mut usize, height: usize) {
    if cursor < *offset {
        *offset = cursor;
    } else if cursor >= *offset + height {
        *offset = cursor + 1 - height.max(1);
    }
}

pub(super) fn centered(r: Rect, pct_w: u16, pct_h: u16) -> Rect {
    centered_fixed(r, r.width * pct_w / 100, r.height * pct_h / 100)
}

pub(super) fn centered_fixed(r: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(r.width), h.min(r.height));
    Rect { x: r.x + (r.width - w) / 2, y: r.y + (r.height - h) / 2, width: w, height: h }
}

/// A key to press, drawn like a key cap.
pub(super) fn key_cap(key: &str) -> Span<'static> {
    Span::styled(format!(" {key} "), Style::new().fg(Color::Black).bg(Color::Gray))
}

fn draw_help(f: &mut Frame) {
    let rows = [
        ("Tracked list", ""),
        ("  ↑ ↓  Enter / Tab", "move, open the changes of an item"),
        ("  a", "add folders or files (Tab: other machine, /: filter)"),
        ("  x", "stop tracking (no files are touched)"),
        ("Changes", ""),
        ("  space  a", "mark / unmark one file or folder, everything shown"),
        ("  →  ←  >  <", "copy to / from the other machine; > < for all shown"),
        ("  x", "delete the copy that exists (only for files on one side)"),
        ("  u", "back to the suggested action"),
        ("  Enter", "resolve a conflict, show a file's diff, fold a folder"),
        ("  n", "go to the next conflict"),
        ("  d  m", "show the diff, merge any two versions by hand"),
        ("  c  f  /", "fold all, cycle filter, search"),
        ("Sync", ""),
        ("  o", "only the file or folder under the cursor"),
        ("  s  S", "what is marked in this tracked folder, in all of them"),
        ("  r  R", "rescan this item, all items"),
        ("  q", "quit (nothing is changed unless you sync)"),
        ("", ""),
        ("Marks", "[x] will sync  [ ] skipped  [!] needs your decision"),
        ("Status", "differs = no history to tell who changed it"),
    ];
    let lines: Vec<Line> = rows
        .iter()
        .map(|(k, d)| {
            if d.is_empty() {
                Line::styled(k.to_string(), Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD))
            } else {
                Line::from(vec![Span::styled(format!("{k:<22}"), Style::new().add_modifier(Modifier::BOLD)), Span::raw(d.to_string())])
            }
        })
        .collect();
    let area = centered_fixed(f.area(), 92, lines.len() as u16 + 2);
    f.render_widget(Clear, area);
    let block = Block::bordered().title(" Keys · any key closes ").border_style(Style::new().fg(Color::Cyan));
    f.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_follows_the_cursor() {
        let mut off = 0;
        scroll_into_view(12, &mut off, 10);
        assert_eq!(off, 3);
        scroll_into_view(2, &mut off, 10);
        assert_eq!(off, 2);
        scroll_into_view(5, &mut off, 10);
        assert_eq!(off, 2);
    }
}
