use super::draw::{centered_fixed, key_cap};
use crate::plan::Action;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

#[derive(Clone)]
pub enum Answer {
    Cancel,
    Untrack(String),
    Quit,
    /// Settle the conflict in this file with an action.
    Settle(String, Action),
}

/// A question with numbered answers.
pub struct Ask {
    title: String,
    text: Vec<String>,
    answers: Vec<(String, Answer)>,
    at: usize,
}

impl Ask {
    pub fn new(title: impl Into<String>, text: Vec<String>, answers: Vec<(String, Answer)>) -> Ask {
        Ask { title: title.into(), text, answers, at: 0 }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Option<Answer> {
        let last = self.answers.len() - 1;
        match k.code {
            KeyCode::Down | KeyCode::Right | KeyCode::Tab | KeyCode::Char('j') => self.at = (self.at + 1).min(last),
            KeyCode::Up | KeyCode::Left | KeyCode::BackTab | KeyCode::Char('k') => self.at = self.at.saturating_sub(1),
            KeyCode::Enter => return Some(self.answers[self.at].1.clone()),
            KeyCode::Char('y') => return Some(self.answers[0].1.clone()),
            KeyCode::Char(c @ '1'..='9') => return self.answers.get(c as usize - '1' as usize).map(|(_, a)| a.clone()),
            KeyCode::Esc | KeyCode::Char('n' | 'q') => return Some(Answer::Cancel),
            _ => {}
        }
        None
    }

    pub fn draw(&self, f: &mut Frame) {
        let mut lines: Vec<Line> = self.text.iter().map(|t| Line::raw(t.as_str())).collect();
        lines.push(Line::default());
        for (i, (label, _)) in self.answers.iter().enumerate() {
            let style = if i == self.at { Style::new().fg(Color::Black).bg(Color::Green) } else { Style::new() };
            lines.push(Line::from(vec![key_cap(&(i + 1).to_string()), Span::raw(" "), Span::styled(format!(" {label} "), style)]));
        }
        let cols = 78.min(f.area().width);
        let text = Paragraph::new(lines.clone()).wrap(Wrap { trim: false });
        let rows: usize = lines.iter().map(|l| l.width().div_ceil(cols.saturating_sub(4).max(1) as usize).max(1)).sum();
        let area = centered_fixed(f.area(), cols, rows as u16 + 2);
        f.render_widget(Clear, area);
        let block = Block::bordered()
            .title(Span::styled(format!(" {} ", self.title), Style::new().add_modifier(Modifier::BOLD)))
            .title_bottom(Line::from(" Enter choose · Esc cancel ").right_aligned())
            .border_style(Style::new().fg(Color::Yellow));
        f.render_widget(text.block(block), area);
    }
}
