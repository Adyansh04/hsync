use super::{App, Focus, Item, Overlay, Scan};
use crate::plan::{Action, Change, Row};
use crate::scan::Meta;
use crate::side::Side;
use crate::util::{ago, human_size};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Gauge, Paragraph, Wrap};
use std::fmt::Write as _;

const DIM: Style = Style::new().fg(Color::DarkGray);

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
            Overlay::None => {}
            Overlay::Help => draw_help(f),
            Overlay::Diff(d) => d.draw(f),
            Overlay::Browser(b) => b.draw(f, if b.side() == Side::Local { &here } else { &there }, &tracked),
            Overlay::Confirm => self.draw_confirm(f),
            Overlay::Running(..) => self.draw_running(f),
            Overlay::Untrack(p) => draw_ask(f, &format!("Stop tracking {p}?"), "Files on both machines stay exactly as they are."),
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let mut spans = vec![
            Span::styled(" hsync ", Style::new().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(format!("  {} ⇄ {} ", self.ctx.here(), self.ctx.there())),
            Span::styled(format!(" via {} ({})", self.ctx.peer.label, self.ctx.peer.alias), DIM),
        ];
        if self.pending > 0 {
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
        let v = match &mut it.scan {
            Scan::Ready(v) => v,
            other => {
                let (text, color) = match other {
                    Scan::Failed(e) => (format!("Scan failed:\n{e}\n\nPress r to retry."), Color::Red),
                    _ => ("scanning both machines…".into(), Color::Yellow),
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
        let hint = if count > 0 { "· press s to sync " } else { "" };
        let bottom = format!(" {count} selected · {} {hint}", human_size(bytes));
        let block = pane(&top, active).title_bottom(Line::from(bottom).right_aligned());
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
                Row::Dir { path, depth, first, last, collapsed } => {
                    let members = &v.visible[*first..*last];
                    let on = members.iter().filter(|&&i| v.changes[i].selected).count();
                    let mark = if members.iter().all(|&i| v.changes[i].action == Action::None) {
                        "[!]"
                    } else if on == 0 {
                        "[ ]"
                    } else if on == members.len() {
                        "[x]"
                    } else {
                        "[-]"
                    };
                    let name = path.rsplit('/').next().unwrap_or(path);
                    Line::from(vec![
                        Span::raw(format!("{}{mark} ", "  ".repeat(*depth))),
                        Span::styled(
                            format!("{} {name}/", if *collapsed { "▸" } else { "▾" }),
                            Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("  {} item(s), {on} selected", members.len()), DIM),
                    ])
                }
                Row::File { idx, depth } => file_line(&v.changes[*idx], *depth, w, &here, &there),
            };
            body.push(if n == v.cursor && active { line.style(Style::new().bg(Color::DarkGray)) } else { line });
        }
        f.render_widget(Paragraph::new(body), inner);
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let keys = match (&self.overlay, &self.focus) {
            _ if self.searching => "type to filter · Enter keep · Esc clear",
            (Overlay::None, Focus::Items) => {
                "↑↓ move · Enter/Tab open · a add · x untrack · r rescan · R rescan all · s sync · ? help · q quit"
            }
            (Overlay::None, Focus::Changes) => {
                "space select · → ← push/pull · > < all · x delete · u reset · Enter diff · / search · s sync · ? help"
            }
            _ => "",
        };
        let [k, s] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
        f.render_widget(Line::styled(format!(" {keys}"), DIM), k);
        let color = if self.error { Color::Red } else { Color::Green };
        f.render_widget(Line::styled(format!(" {}", self.status), Style::new().fg(color)), s);
    }

    fn draw_confirm(&self, f: &mut Frame) {
        let sel = self.selected_changes();
        let of = |a: Action| sel.iter().filter(move |(_, c)| c.action == a);
        let count = |a: Action| of(a).count();
        let size = |a: Action| human_size(of(a).map(|(_, c)| c.bytes()).sum());
        let (here, there) = (self.ctx.here(), self.ctx.there());
        let mut lines = vec![
            Line::from(format!("Sync with {there} via {}:", self.ctx.peer.label)),
            Line::raw(""),
            Line::styled(
                format!("  → copy to {there:<12} {:>6} file(s)  {}", count(Action::Push), size(Action::Push)),
                Style::new().fg(Color::Green),
            ),
            Line::styled(
                format!("  ← copy from {there:<10} {:>6} file(s)  {}", count(Action::Pull), size(Action::Pull)),
                Style::new().fg(Color::Cyan),
            ),
        ];
        let (dh, dt) = (count(Action::DeleteLocal), count(Action::DeleteRemote));
        if dh + dt > 0 {
            lines.push(Line::styled(format!("  ✗ delete on {here:<10} {dh:>6} file(s)"), Style::new().fg(Color::Red)));
            lines.push(Line::styled(format!("  ✗ delete on {there:<10} {dt:>6} file(s)"), Style::new().fg(Color::Red)));
        }
        let conflicts = sel.iter().filter(|(_, c)| c.status.is_conflict()).count();
        if conflicts > 0 {
            lines.push(Line::styled(format!("  ! {conflicts} conflict(s) resolved by your choice"), Style::new().fg(Color::Yellow)));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled("Replaced and deleted files are kept in ~/.local/share/hsync/backups/.", DIM));
        lines.push(Line::raw(""));
        let room = (f.area().height as usize).saturating_sub(lines.len() + 4).min(8);
        let shown = if sel.len() <= room { sel.len() } else { room.saturating_sub(1) };
        for (_, c) in sel.iter().take(shown) {
            lines.push(Line::styled(format!("  {} {}", arrow(c.action), c.path), DIM));
        }
        if sel.len() > shown {
            lines.push(Line::styled(format!("  … and {} more", sel.len() - shown), DIM));
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(" Enter/y ", Style::new().fg(Color::Black).bg(Color::Green)),
            Span::raw(" sync    "),
            Span::styled(" Esc/n ", Style::new().fg(Color::Black).bg(Color::Gray)),
            Span::raw(" cancel"),
        ]));
        let area = centered_fixed(f.area(), 84, lines.len() as u16 + 2);
        f.render_widget(Clear, area);
        let block = Block::bordered().title(" Confirm sync ").border_style(Style::new().fg(Color::Yellow));
        f.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn draw_running(&self, f: &mut Frame) {
        let Overlay::Running(run) = &self.overlay else { return };
        let area = centered_fixed(f.area(), 76, 12);
        f.render_widget(Clear, area);
        let block = Block::bordered().title(" Syncing ").border_style(Style::new().fg(Color::Cyan));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let there = self.ctx.there();
        let lines = match &run.done {
            None => {
                let [phase, gauge] = Layout::vertical([Constraint::Length(2), Constraint::Length(1)]).areas(inner);
                f.render_widget(Paragraph::new(run.phase.as_str()), phase);
                let pct = run.percent.unwrap_or(0).min(100);
                let g =
                    Gauge::default().gauge_style(Style::new().fg(Color::Cyan)).percent(pct.into()).label(format!("{pct}%  {}", run.rate));
                f.render_widget(g, gauge);
                return;
            }
            Some(Ok(r)) => {
                let mut lines = vec![
                    Line::styled("✓ Sync finished", Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)),
                    Line::raw(format!("  copied {} to {there}, {} from {there} ({})", r.pushed, r.pulled, human_size(r.bytes))),
                ];
                if r.deleted_here + r.deleted_there > 0 {
                    lines.push(Line::raw(format!("  removed {} here, {} there", r.deleted_here, r.deleted_there)));
                }
                lines.push(Line::styled(format!("  backups: ~/{}", r.backup), DIM));
                lines.extend(r.warnings.iter().map(|w| Line::styled(format!("  ⚠ {w}"), Style::new().fg(Color::Yellow))));
                lines.push(Line::styled("  press any key", DIM));
                lines
            }
            Some(Err(e)) => vec![
                Line::styled("✗ Sync stopped", Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)),
                Line::raw(e.as_str()),
                Line::styled("Files copied before the error stay copied; replaced ones are in the backups. Press any key.", DIM),
            ],
        };
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }
}

fn pane(title: &str, active: bool) -> Block<'static> {
    Block::bordered().title(title.to_string()).border_style(if active { Style::new().fg(Color::Cyan) } else { DIM })
}

fn item_summary(it: &Item) -> (String, Style) {
    let v = match &it.scan {
        Scan::Running => return ("scanning…".into(), Style::new().fg(Color::Yellow)),
        Scan::Failed(_) => return ("error".into(), Style::new().fg(Color::Red)),
        Scan::Ready(v) if v.changes.is_empty() => return ("✓ in sync".into(), Style::new().fg(Color::Green)),
        Scan::Ready(v) => v,
    };
    let n = |a: &[Action]| v.changes.iter().filter(|c| c.selected && a.contains(&c.action)).count();
    let open = v.changes.iter().filter(|c| !c.selected && c.action != Action::None).count();
    let conflicts = v.changes.iter().filter(|c| c.status.is_conflict()).count();
    let parts: Vec<String> = [
        ("→", n(&[Action::Push])),
        ("←", n(&[Action::Pull])),
        ("✗", n(&[Action::DeleteLocal, Action::DeleteRemote])),
        ("!", conflicts),
        ("?", open),
    ]
    .iter()
    .filter(|(_, k)| *k > 0)
    .map(|(sym, k)| format!("{sym}{k}"))
    .collect();
    let color = if conflicts > 0 { Color::Yellow } else { Color::Cyan };
    (parts.join(" "), Style::new().fg(color))
}

fn arrow(a: Action) -> &'static str {
    match a {
        Action::Push => "→",
        Action::Pull => "←",
        Action::DeleteLocal => "✗ here",
        Action::DeleteRemote => "✗ there",
        Action::None => "·",
    }
}

fn short(m: &Meta) -> String {
    if m.kind == 'l' { format!("→ {}", m.link) } else { human_size(m.size) }
}

fn file_line(c: &Change, depth: usize, cols: usize, here: &str, there: &str) -> Line<'static> {
    let name = c.path.rsplit('/').next().unwrap_or(&c.path).to_string();
    let color = match c.action {
        Action::Push => Color::Green,
        Action::Pull => Color::Cyan,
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
    let status_style = match c.status {
        s if s.is_conflict() => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        s if s.is_deletion() => Style::new().fg(Color::Red),
        _ => DIM,
    };
    let indent = "  ".repeat(depth);
    let lead = width(&indent) + 12;
    let info_w = (cols * 2 / 5).clamp(12, 44).min(cols.saturating_sub(40));
    let info = details(c, here, there).into_iter().find(|d| width(d) <= info_w).unwrap_or_default();
    let name = fit(&name, cols.saturating_sub(lead + 16 + info_w));
    let gap = cols.saturating_sub(lead + width(&name) + 15 + info_w).max(1);
    Line::from(vec![
        Span::raw(format!("{indent}{mark} ")),
        Span::styled(format!("{:<7} ", arrow(c.action)), arrow_style),
        Span::raw(name),
        Span::raw(" ".repeat(gap)),
        Span::styled(format!("{:<14} ", c.status.label()), status_style),
        Span::styled(info, DIM),
    ])
}

/// Size and age of a change, from most to least detailed.
fn details(c: &Change, here: &str, there: &str) -> Vec<String> {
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

fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Shorten from the left to `w` columns, keeping the end of the path visible.
fn fit(s: &str, w: usize) -> String {
    if width(s) <= w {
        return s.to_string();
    }
    let mut tail = vec![];
    let mut used = 1;
    for ch in s.chars().rev() {
        let cw = width(ch.encode_utf8(&mut [0; 4]));
        if used + cw > w {
            break;
        }
        used += cw;
        tail.push(ch);
    }
    format!("…{}", tail.into_iter().rev().collect::<String>())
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

fn centered_fixed(r: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(r.width), h.min(r.height));
    Rect { x: r.x + (r.width - w) / 2, y: r.y + (r.height - h) / 2, width: w, height: h }
}

fn draw_ask(f: &mut Frame, question: &str, detail: &str) {
    let area = centered_fixed(f.area(), 70, 6);
    f.render_widget(Clear, area);
    let lines = vec![
        Line::styled(question.to_string(), Style::new().add_modifier(Modifier::BOLD)),
        Line::raw(detail.to_string()),
        Line::raw(""),
        Line::raw("y / Enter = yes    n / Esc = no"),
    ];
    f.render_widget(Paragraph::new(lines).block(Block::bordered().border_style(Style::new().fg(Color::Yellow))), area);
}

fn draw_help(f: &mut Frame) {
    let rows = [
        ("Tracked list", ""),
        ("  ↑ ↓  Enter / Tab", "move, open the changes of an item"),
        ("  a", "add folders or files (Tab: other machine, /: filter)"),
        ("  x", "stop tracking (no files are touched)"),
        ("Changes", ""),
        ("  space", "select / unselect (on a folder: everything in it)"),
        ("  →  ←", "copy to the other machine / copy from it"),
        ("  >  <", "the same for everything shown"),
        ("  x", "delete the copy that exists (only for files on one side)"),
        ("  u", "back to the suggested action"),
        ("  a", "select / unselect everything shown"),
        ("  Enter / d", "fold a folder, or show the diff of a file"),
        ("  c  f  /", "fold all, cycle filter, search"),
        ("Anywhere", ""),
        ("  s", "review and sync everything selected"),
        ("  r  R", "rescan this item / all items"),
        ("  q", "quit (nothing is changed unless you sync)"),
        ("", ""),
        ("Marks", "[x] will sync  [ ] skipped  [!] can't sync (file vs folder)"),
        ("Status", "new / changed here or there, differs (no history), CONFLICT, deleted"),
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
    fn fit_keeps_the_tail() {
        assert_eq!(fit("short", 10), "short");
        assert_eq!(fit("a/very/long/path", 8), "…ng/path");
        assert_eq!(width(&fit("日本語のフォルダ", 7)), 7);
    }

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
