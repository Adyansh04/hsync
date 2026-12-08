use super::draw::{centered, scroll_into_view};
use crate::scan::{self, DirEntry};
use crate::side::{Peer, Side};
use crate::util::{human_size, under};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use std::collections::BTreeSet;

pub enum Outcome {
    Stay,
    Close,
    Add(Vec<String>),
}

/// Folder browser for picking new items to track, on either machine.
pub struct Browser {
    side: Side,
    cwd: String,
    all: Vec<DirEntry>,
    entries: Vec<DirEntry>,
    filter: String,
    filtering: bool,
    cursor: usize,
    offset: usize,
    page: usize,
    marked: BTreeSet<String>,
    hidden: bool,
    error: Option<String>,
}

impl Browser {
    /// Open at `dir` (relative to $HOME), or at $HOME if that can't be listed.
    pub fn open(side: Side, peer: &Peer, dir: &str) -> Browser {
        let mut b = Browser {
            side,
            cwd: dir.to_string(),
            all: vec![],
            entries: vec![],
            filter: String::new(),
            filtering: false,
            cursor: 0,
            offset: 0,
            page: 10,
            marked: BTreeSet::new(),
            hidden: false,
            error: None,
        };
        b.load(peer);
        if b.error.is_some() && !b.cwd.is_empty() {
            b.cwd.clear();
            b.load(peer);
        }
        b
    }

    fn load(&mut self, peer: &Peer) {
        self.filter.clear();
        self.filtering = false;
        match scan::list_dir(self.side, peer, &self.cwd) {
            Ok(e) => {
                self.all = e;
                self.error = None;
            }
            Err(e) => {
                self.all.clear();
                self.error = Some(format!("{e:#}"));
            }
        }
        self.refilter();
    }

    fn refilter(&mut self) {
        let needle = self.filter.to_lowercase();
        self.entries = self
            .all
            .iter()
            .filter(|e| (self.hidden || !e.name.starts_with('.')) && e.name.to_lowercase().contains(&needle))
            .cloned()
            .collect();
        self.cursor = 0;
        self.offset = 0;
    }

    fn path_of(&self, name: &str) -> String {
        if self.cwd.is_empty() { name.to_string() } else { format!("{}/{name}", self.cwd) }
    }

    pub fn on_key(&mut self, k: KeyEvent, peer: &Peer) -> Outcome {
        if self.filtering {
            match k.code {
                KeyCode::Enter => self.filtering = false,
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filtering = false;
                    self.refilter();
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.refilter();
                }
                KeyCode::Char(c) => {
                    self.filter.push(c);
                    self.refilter();
                }
                _ => {}
            }
            return Outcome::Stay;
        }
        let last = self.entries.len().saturating_sub(1);
        match k.code {
            KeyCode::Char('/') => self.filtering = true,
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.refilter();
            }
            KeyCode::Esc | KeyCode::Char('q') => return Outcome::Close,
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::PageDown => self.cursor = (self.cursor + self.page).min(last),
            KeyCode::PageUp => self.cursor = self.cursor.saturating_sub(self.page),
            KeyCode::Home | KeyCode::Char('g') => self.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.cursor = last,
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(e) = self.entries.get(self.cursor).filter(|e| e.is_dir) {
                    self.cwd = self.path_of(&e.name);
                    self.load(peer);
                }
            }
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') if !self.cwd.is_empty() => {
                let (parent, came_from) = match self.cwd.rsplit_once('/') {
                    Some((p, c)) => (p.to_string(), c.to_string()),
                    None => (String::new(), self.cwd.clone()),
                };
                self.cwd = parent;
                self.load(peer);
                self.cursor = self.entries.iter().position(|e| e.name == came_from).unwrap_or(0);
            }
            KeyCode::Tab => {
                self.side = if self.side == Side::Local { Side::Remote } else { Side::Local };
                self.load(peer);
            }
            KeyCode::Char('.') => {
                self.hidden = !self.hidden;
                self.refilter();
            }
            KeyCode::Char(' ') => {
                if let Some(e) = self.entries.get(self.cursor) {
                    let p = self.path_of(&e.name);
                    if !self.marked.remove(&p) {
                        self.marked.insert(p);
                    }
                    self.cursor = (self.cursor + 1).min(last);
                }
            }
            KeyCode::Char('a') => {
                let picks: Vec<String> = if self.marked.is_empty() {
                    self.entries.get(self.cursor).map(|e| self.path_of(&e.name)).into_iter().collect()
                } else {
                    std::mem::take(&mut self.marked).into_iter().collect()
                };
                if !picks.is_empty() {
                    return Outcome::Add(picks);
                }
            }
            _ => {}
        }
        Outcome::Stay
    }

    pub fn draw(&mut self, f: &mut Frame, side_name: &str, tracked: &[String]) {
        let area = centered(f.area(), 80, 85);
        f.render_widget(Clear, area);
        let filter = if self.filtering || !self.filter.is_empty() {
            format!("· /{}{} ", self.filter, if self.filtering { "▏" } else { "" })
        } else {
            String::new()
        };
        let block = Block::bordered()
            .title(format!(" Add to tracked · {side_name}: ~/{} {filter}", self.cwd))
            .title_bottom(
                Line::from(" Enter open · ← up · space mark · a add · / filter · Tab other machine · . hidden · Esc close ")
                    .right_aligned(),
            )
            .border_style(Style::new().fg(Color::Cyan));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if let Some(e) = &self.error {
            f.render_widget(Paragraph::new(e.as_str()).style(Style::new().fg(Color::Red)), inner);
            return;
        }
        let h = inner.height as usize;
        self.page = h.max(1);
        scroll_into_view(self.cursor, &mut self.offset, h);
        let lines: Vec<Line> = self
            .entries
            .iter()
            .enumerate()
            .skip(self.offset)
            .take(h)
            .map(|(i, e)| {
                let p = self.path_of(&e.name);
                let tag = if tracked.iter().any(|t| under(&p, t)) {
                    Span::styled("  tracked", Style::new().fg(Color::Green))
                } else if tracked.iter().any(|t| under(t, &p)) {
                    Span::styled("  contains tracked", Style::new().fg(Color::DarkGray))
                } else {
                    Span::raw("")
                };
                let mark = if self.marked.contains(&p) { "[x] " } else { "[ ] " };
                let name = if e.is_dir {
                    Span::styled(format!("{}/", e.name), Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD))
                } else {
                    Span::raw(format!("{}  ({})", e.name, human_size(e.size)))
                };
                let line = Line::from(vec![Span::raw(mark), name, tag]);
                if i == self.cursor { line.style(Style::new().bg(Color::DarkGray)) } else { line }
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }

    pub fn side(&self) -> Side {
        self.side
    }
}
