use super::draw::centered;
use crate::diff::{DiffView, Kind};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Paragraph};

pub struct DiffPane {
    view: DiffView,
    scroll: usize,
    page: usize,
}

impl DiffPane {
    pub fn new(view: DiffView) -> DiffPane {
        DiffPane { view, scroll: 0, page: 10 }
    }

    /// Returns false when the pane should close.
    pub fn on_key(&mut self, k: KeyEvent) -> bool {
        let max = self.view.lines.len().saturating_sub(1);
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
        let lines: Vec<Line> = self
            .view
            .lines
            .iter()
            .skip(self.scroll)
            .take(inner.height as usize)
            .map(|(k, s)| {
                let style = match k {
                    Kind::Old => Style::new().fg(Color::Red),
                    Kind::New => Style::new().fg(Color::Green),
                    Kind::Hunk => Style::new().fg(Color::Cyan),
                    Kind::Info => Style::new().fg(Color::Yellow),
                    Kind::Same => Style::new(),
                };
                Line::styled(s.replace('\t', "    "), style)
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }
}
