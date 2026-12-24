//! The dialog behind `s`, `o` and `S`: how much to sync, and what that will do.
use super::draw::{DIM, HERE, THERE, arrow, centered_fixed, key_cap, tally};
use super::text::{fit, width};
use super::{App, Focus};
use crate::plan::{Action, Change, Row};
use crate::util::human_size;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Scope {
    /// The file or folder under the cursor.
    Row,
    /// The tracked item being looked at.
    Item,
    All,
}

pub enum Outcome {
    Stay,
    Cancel,
    Sync(Scope),
}

pub struct SyncDialog {
    scopes: Vec<Scope>,
    at: usize,
}

impl SyncDialog {
    pub fn new(scopes: Vec<Scope>, first: Scope) -> SyncDialog {
        let at = scopes.iter().position(|s| *s == first).unwrap_or(0);
        SyncDialog { scopes, at }
    }

    pub fn scope(&self) -> Scope {
        self.scopes[self.at]
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        let last = self.scopes.len() - 1;
        let mut jump = |scope| self.at = self.scopes.iter().position(|s| *s == scope).unwrap_or(self.at);
        match k.code {
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => self.at = (self.at + 1).min(last),
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => self.at = self.at.saturating_sub(1),
            KeyCode::Char(c @ '1'..='3') => self.at = (c as usize - '1' as usize).min(last),
            KeyCode::Char('o') => jump(Scope::Row),
            KeyCode::Char('s') => jump(Scope::Item),
            KeyCode::Char('S') => jump(Scope::All),
            KeyCode::Enter | KeyCode::Char('y') => return Outcome::Sync(self.scope()),
            KeyCode::Esc | KeyCode::Char('n' | 'q') => return Outcome::Cancel,
            _ => {}
        }
        Outcome::Stay
    }
}

impl App {
    /// The scopes there are to choose from here, narrowest first.
    pub(super) fn scopes(&self) -> Vec<Scope> {
        let mut scopes = vec![];
        if self.focus == Focus::Changes && self.row().is_some_and(|(v, _)| v.changes.first().is_some_and(|c| c.path != v.root)) {
            scopes.push(Scope::Row);
        }
        scopes.push(Scope::Item);
        if self.items.len() > 1 {
            scopes.push(Scope::All);
        }
        scopes
    }

    /// Every change in `scope` with the item it belongs to, whether it will be synced or not.
    pub(super) fn inside(&self, scope: Scope) -> Vec<(&str, &Change)> {
        let current = self.items.get(self.item_cursor);
        match scope {
            Scope::Row => match (current, self.row()) {
                (Some(it), Some((v, _))) => v.targets().into_iter().map(|i| (it.path.as_str(), &v.changes[i])).collect(),
                _ => vec![],
            },
            Scope::Item => current.into_iter().flat_map(|it| it.changes()).collect(),
            Scope::All => self.items.iter().flat_map(|it| it.changes()).collect(),
        }
    }

    /// The changes that syncing `scope` applies: marked ones, or the one file asked for.
    pub(super) fn to_sync(&self, scope: Scope) -> Vec<(&str, &Change)> {
        let one_file = scope == Scope::Row && matches!(self.row(), Some((_, Row::File { .. })));
        self.inside(scope).into_iter().filter(|(_, c)| c.action != Action::None && (c.selected || one_file)).collect()
    }

    fn label(&self, scope: Scope) -> (&'static str, String) {
        let item = self.items.get(self.item_cursor).map_or("", |it| it.path.as_str());
        match (scope, self.row()) {
            (Scope::Row, Some((v, Row::File { idx, .. }))) => {
                ("Only this file", v.changes[*idx].path.strip_prefix(&format!("{item}/")).unwrap_or(item).to_string())
            }
            (Scope::Row, Some((_, Row::Dir { path, .. }))) => ("Only this folder", format!("{path}/")),
            (Scope::All, _) => ("Everything", format!("all {} tracked folders and files", self.items.len())),
            (_, Some((v, _))) if v.changes[0].path == v.root => ("This tracked file", item.to_string()),
            _ => ("This tracked folder", item.to_string()),
        }
    }

    pub(super) fn draw_sync(&self, f: &mut Frame, dialog: &SyncDialog) {
        let (here, there) = (self.ctx.here(), self.ctx.there());
        let cols = f.area().width.min(96);
        let inner = cols.saturating_sub(4) as usize;
        let mut lines = vec![Line::default()];
        for (i, &scope) in dialog.scopes.iter().enumerate() {
            let on = i == dialog.at;
            let changes: Vec<&Change> = self.to_sync(scope).into_iter().map(|(_, c)| c).collect();
            let sum = if self.scanning(scope) {
                "still scanning…".to_string()
            } else if changes.is_empty() {
                "nothing to sync".to_string()
            } else {
                let bytes: u64 = changes.iter().map(|c| c.bytes()).sum();
                format!("{}  {:>9}", tally(&changes), if bytes > 0 { human_size(bytes) } else { String::new() })
            };
            let (what, which) = self.label(scope);
            let which = fit(&which, inner.saturating_sub(25 + width(&sum)));
            let gap = inner.saturating_sub(24 + width(&which) + width(&sum)).max(1);
            let style = if on { Style::new().fg(Color::Black).bg(Color::Green) } else { Style::new() };
            let dot = if on { "●" } else { "○" };
            lines.push(Line::styled(format!(" {dot} {what:<20} {which}{}{sum}", " ".repeat(gap)), style));
        }
        lines.push(Line::default());

        let scope = dialog.scope();
        let changes = self.to_sync(scope);
        let of = |a: Action| changes.iter().filter(move |(_, c)| c.action == a);
        for (action, what, color) in [
            (Action::Push, format!("→ copy to {there}"), HERE),
            (Action::Pull, format!("← copy from {there}"), THERE),
            (Action::Merge, "⇄ merged, to both machines".into(), Color::Magenta),
            (Action::DeleteLocal, format!("✗ delete on {here}"), Color::Red),
            (Action::DeleteRemote, format!("✗ delete on {there}"), Color::Red),
        ] {
            let (n, bytes) = of(action).fold((0, 0), |(n, b), (_, c)| (n + 1, b + c.bytes()));
            if n > 0 {
                let size = if bytes > 0 { human_size(bytes) } else { String::new() };
                lines.push(Line::styled(format!("   {what:<28} {n:>6} file(s)  {size}"), Style::new().fg(color)));
            }
        }

        let mut end = vec![Line::default()];
        let undecided = self.inside(scope).iter().filter(|(_, c)| c.unresolved()).count();
        if undecided > 0 {
            let text = format!(" ! {undecided} conflict(s) left out. Press Enter on one in the list to resolve it.");
            end.push(Line::styled(text, Style::new().fg(Color::Yellow)));
        }
        end.push(Line::styled(" Replaced and deleted files are kept in ~/.local/share/hsync/backups/.", DIM));
        end.push(Line::default());
        let mut keys = vec![Span::raw(" "), key_cap("Enter"), Span::raw(" sync    ")];
        if dialog.scopes.len() > 1 {
            keys.extend([key_cap("↑↓"), Span::raw(" change what to sync    ")]);
        }
        keys.extend([key_cap("Esc"), Span::raw(" cancel")]);
        end.push(Line::from(keys));

        lines.push(Line::default());
        let room = (f.area().height as usize).saturating_sub(lines.len() + end.len() + 2).min(10);
        let shown = if changes.len() <= room { changes.len() } else { room.saturating_sub(1) };
        for (_, c) in changes.iter().take(shown) {
            let mark = arrow(c.action);
            lines.push(Line::styled(format!("   {mark} {}", fit(&c.path, inner.saturating_sub(4 + width(mark)))), DIM));
        }
        if changes.len() > shown {
            lines.push(Line::styled(format!("   … and {} more", changes.len() - shown), DIM));
        }
        lines.extend(end);

        let area = centered_fixed(f.area(), cols, lines.len() as u16 + 2);
        f.render_widget(Clear, area);
        let block = Block::bordered()
            .title(format!(" Sync with {there} via {} · what should be synced? ", self.ctx.peer.label))
            .border_style(Style::new().fg(Color::Yellow));
        f.render_widget(Paragraph::new(lines).block(block), area);
    }
}
