use super::draw::{HERE, THERE, centered};
use super::text::{styled, wrap};
use crate::diff::{DiffView, Kind};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Paragraph};

pub struct DiffPane {
    view: DiffView,
    /// The view laid out for a width of `cols`.
    rows: Vec<Line<'static>>,
    cols: usize,
    scroll: usize,
    page: usize,
}

impl DiffPane {
    pub fn new(view: DiffView) -> DiffPane {
        DiffPane { view, rows: vec![], cols: 0, scroll: 0, page: 10 }
    }

    /// Returns false when the pane should close.
    pub fn on_key(&mut self, k: KeyEvent) -> bool {
        let max = self.rows.len().saturating_sub(self.page);
        match k.code {
            KeyCode::Down | KeyCode::Char('j') => self.scroll = (self.scroll + 1).min(max),
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll = (self.scroll + self.page).min(max),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(self.page),
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll = max,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | 'd') => return false,
            _ => {}
        }
        true
    }

    pub fn draw(&mut self, f: &mut Frame) {
        let area = centered(f.area(), 94, 92);
        f.render_widget(Clear, area);
        let block = Block::bordered()
            .title(format!(" diff: {} ", self.view.path))
            .title_bottom(Line::from(" ↑↓ PgUp PgDn scroll · q close ").right_aligned())
            .border_style(Style::new().fg(Color::Cyan));
        let inner = block.inner(area);
        f.render_widget(block, area);
        self.page = (inner.height as usize).max(1);
        if self.cols != inner.width as usize {
            self.cols = inner.width as usize;
            self.rows = self.view.lines.iter().flat_map(|(kind, runs)| wrap(&styled_line(*kind, runs), self.cols, 1)).collect();
        }
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(self.page));
        f.render_widget(Paragraph::new(self.rows.iter().skip(self.scroll).take(self.page).cloned().collect::<Vec<_>>()), inner);
    }
}

fn styled_line(kind: Kind, runs: &crate::diff::Runs) -> Line<'static> {
    let plain = match kind {
        Kind::Old => Style::new().fg(THERE),
        Kind::New => Style::new().fg(HERE),
        Kind::Hunk => Style::new().fg(Color::Magenta),
        Kind::Info => Style::new().fg(Color::Yellow),
        Kind::Same => Style::new(),
    };
    styled(runs, plain, plain.add_modifier(Modifier::BOLD | Modifier::REVERSED))
}
