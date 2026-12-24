//! Resolving a conflict: pick what to keep in each place where the two versions differ,
//! then look over the merged file as a whole.
use super::draw::{DIM, EDITED, HERE, THERE, centered, key_cap};
use super::text::{hints, styled, words, wrap};
use crate::diff::compare;
use crate::merge::{Merge, Pick, Place, Source};
use crate::util::ago;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

/// Lines of the file shown above and below a place.
const CONTEXT: usize = 3;
/// Narrower than this, the two versions are stacked instead of side by side.
const SIDE_BY_SIDE: usize = 90;

pub enum Outcome {
    Stay,
    Close,
    /// Open the current place in the user's editor.
    Edit,
    /// Every place has a pick; with `sync`, the user wants to sync the file right away.
    Done {
        sync: bool,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    Place,
    File,
}

/// How a version is drawn: nothing picked yet, picked, or not wanted.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Open,
    Picked(Color),
    Dropped,
}

type Rows = Vec<Line<'static>>;

pub struct Resolver {
    pub path: String,
    pub merge: Merge,
    names: [String; 2],
    mtimes: [i64; 2],
    screen: Screen,
    at: usize,
    /// The next pick goes to every place left.
    for_rest: bool,
    note: String,
    scroll: usize,
    max_scroll: usize,
    page: usize,
    /// Place to scroll to once the file is laid out.
    jump: Option<usize>,
    /// Both versions of a place and their combination, laid out for (place, columns).
    versions: Option<((usize, usize), [Rows; 3])>,
    /// The merged file for a number of columns, and the row where each place starts.
    file: Option<(usize, Rows, Vec<usize>)>,
}

impl Resolver {
    /// `names` and `mtimes` describe this machine's version first.
    pub fn new(path: &str, merge: Merge, names: [String; 2], mtimes: [i64; 2]) -> Resolver {
        let first = merge.places.iter().position(|p| p.pick.is_none());
        let mut r = Resolver {
            path: path.to_string(),
            merge,
            names,
            mtimes,
            screen: Screen::Place,
            at: first.unwrap_or(0),
            for_rest: false,
            note: String::new(),
            scroll: 0,
            max_scroll: 0,
            page: 10,
            jump: None,
            versions: None,
            file: None,
        };
        if first.is_none() {
            r.show_file();
        }
        r
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        self.note.clear();
        match self.screen {
            Screen::Place if self.for_rest => self.rest_key(k),
            Screen::Place => return self.place_key(k),
            Screen::File => return self.file_key(k),
        }
        Outcome::Stay
    }

    fn place_key(&mut self, k: KeyEvent) -> Outcome {
        let place = &self.merge.places[self.at];
        match k.code {
            KeyCode::Char(c @ '1'..='5') => {
                if let Some((_, _, pick)) = self.choices().into_iter().find(|(key, ..)| *key == c) {
                    self.set(Some(pick));
                    self.advance();
                }
            }
            KeyCode::Right | KeyCode::Char('l') => self.cycle(1),
            KeyCode::Left | KeyCode::Char('h') => self.cycle(-1),
            KeyCode::Enter => match place.pick.clone().or_else(|| self.suggestion(place)) {
                Some(pick) => {
                    self.set(Some(pick));
                    self.advance();
                }
                None => self.note = "Pick what to keep first: press a number, or use ← →.".into(),
            },
            KeyCode::Char('n') | KeyCode::Tab => self.go((self.at + 1).min(self.merge.places.len() - 1)),
            KeyCode::Char('p') | KeyCode::BackTab => self.go(self.at.saturating_sub(1)),
            KeyCode::Char('u') => self.set(place.auto.clone()),
            KeyCode::Char('a') if self.merge.undecided() > 0 => self.for_rest = true,
            KeyCode::Char('e') => return Outcome::Edit,
            KeyCode::Char('v') => self.show_file(),
            KeyCode::Esc | KeyCode::Char('q') => return Outcome::Close,
            _ => self.scroll_key(k),
        }
        Outcome::Stay
    }

    fn rest_key(&mut self, k: KeyEvent) {
        let pick = match k.code {
            KeyCode::Char('1') => Some(Pick::Here),
            KeyCode::Char('2') => Some(Pick::There),
            KeyCode::Char('3') => Some(Pick::HereFirst),
            KeyCode::Char('4') => Some(Pick::ThereFirst),
            KeyCode::Enter => None,
            KeyCode::Esc | KeyCode::Char('a' | 'q') => {
                self.for_rest = false;
                return;
            }
            _ => return,
        };
        self.for_rest = false;
        for i in 0..self.merge.places.len() {
            let p = &self.merge.places[i];
            if p.pick.is_none() {
                self.merge.places[i].pick = pick.clone().or_else(|| self.suggestion(p));
            }
        }
        self.advance();
    }

    fn file_key(&mut self, k: KeyEvent) -> Outcome {
        let left = self.merge.undecided();
        let starts = self.file.as_ref().map(|(_, _, starts)| starts.as_slice()).unwrap_or_default();
        match k.code {
            KeyCode::Enter | KeyCode::Char('s') if left > 0 => {
                self.advance();
                self.note = format!("{left} place(s) still need a pick.");
            }
            KeyCode::Enter => return Outcome::Done { sync: false },
            KeyCode::Char('s') => return Outcome::Done { sync: true },
            KeyCode::Char('n') | KeyCode::Tab => {
                self.jump = starts.iter().position(|s| s.saturating_sub(CONTEXT) > self.scroll);
            }
            KeyCode::Char('p') | KeyCode::BackTab => {
                self.jump = starts.iter().rposition(|s| s.saturating_sub(CONTEXT) < self.scroll);
            }
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('v' | 'q') => {
                if self.merge.places.is_empty() {
                    return Outcome::Close;
                }
                self.go(self.at);
            }
            _ => self.scroll_key(k),
        }
        Outcome::Stay
    }

    fn scroll_key(&mut self, k: KeyEvent) {
        self.scroll = match k.code {
            KeyCode::Down | KeyCode::Char('j') => self.scroll + 1,
            KeyCode::Up | KeyCode::Char('k') => self.scroll.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll + self.page,
            KeyCode::PageUp => self.scroll.saturating_sub(self.page),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => self.max_scroll,
            _ => self.scroll,
        }
        .min(self.max_scroll);
    }

    /// What can be kept in the current place: key, label, pick.
    fn choices(&self) -> Vec<(char, String, Pick)> {
        let p = &self.merge.places[self.at];
        let [here, there] = &self.names;
        if p.here.is_empty() {
            return vec![('1', "leave it out".into(), Pick::Here), ('2', format!("keep {there}'s lines"), Pick::There)];
        }
        if p.there.is_empty() {
            return vec![('1', format!("keep {here}'s lines"), Pick::Here), ('2', "leave them out".into(), Pick::There)];
        }
        let mut choices = vec![
            ('1', here.clone(), Pick::Here),
            ('2', there.clone(), Pick::There),
            ('3', format!("both, {here} first"), Pick::HereFirst),
            ('4', format!("both, {there} first"), Pick::ThereFirst),
        ];
        if p.combined.is_some() {
            choices.push(('5', "combined".into(), Pick::Combined));
        }
        choices
    }

    /// The pick that loses nothing, where there is one. Enter takes it.
    fn suggestion(&self, p: &Place) -> Option<Pick> {
        if p.combined.is_some() {
            Some(Pick::Combined)
        } else if p.added && !p.here.is_empty() && !p.there.is_empty() {
            // In the order it was written.
            Some(if self.mtimes[0] <= self.mtimes[1] { Pick::HereFirst } else { Pick::ThereFirst })
        } else {
            None
        }
    }

    fn set(&mut self, pick: Option<Pick>) {
        self.merge.places[self.at].pick = pick;
    }

    /// Move the highlight along the choices without leaving the place.
    fn cycle(&mut self, step: isize) {
        let choices = self.choices();
        let now = choices.iter().position(|(.., p)| Some(p) == self.merge.places[self.at].pick.as_ref());
        let next = match now {
            Some(i) => (i as isize + step).rem_euclid(choices.len() as isize) as usize,
            None if step > 0 => 0,
            None => choices.len() - 1,
        };
        self.set(Some(choices[next].2.clone()));
    }

    fn go(&mut self, place: usize) {
        self.screen = Screen::Place;
        self.at = place;
        self.scroll = 0;
    }

    /// On to the next place without a pick, or to the whole file when there is none.
    fn advance(&mut self) {
        let n = self.merge.places.len();
        match (1..=n).map(|i| (self.at + i) % n).find(|&i| self.merge.places[i].pick.is_none()) {
            Some(i) => self.go(i),
            None => self.show_file(),
        }
    }

    fn show_file(&mut self) {
        self.screen = Screen::File;
        self.file = None;
        self.scroll = 0;
        self.jump = self.merge.places.iter().position(|p| p.pick != p.auto || p.pick.is_none()).or(Some(0));
    }

    /// Text to edit: what is picked or suggested, or else both versions between markers.
    pub fn draft(&self) -> String {
        let p = &self.merge.places[self.at];
        let [a, mid, b] = self.markers();
        let start = Place { pick: p.pick.clone().or_else(|| self.suggestion(p)), ..p.clone() };
        start.text().unwrap_or_else(|| format!("{a}\n{}{mid}\n{}{b}\n", whole_lines(&p.here), whole_lines(&p.there)))
    }

    pub fn edited(&mut self, text: String) {
        let [a, _, b] = self.markers();
        if text.lines().any(|l| l == a || l == b) {
            self.note = format!("The \"{a}\" markers are still in the text, so nothing is picked yet.");
        } else if self.merge.places[self.at].text().as_ref() != Some(&text) {
            self.set(Some(Pick::Edited(text)));
            self.scroll = 0;
        }
    }

    pub fn say(&mut self, note: String) {
        self.note = note;
    }

    fn markers(&self) -> [String; 3] {
        [format!("<<<<<<< {}", self.names[0]), "=======".into(), format!(">>>>>>> {}", self.names[1])]
    }

    pub fn draw(&mut self, f: &mut Frame) {
        let area = centered(f.area(), 96, 96);
        f.render_widget(Clear, area);
        let keys: &[&str] = match self.screen {
            Screen::Place if self.for_rest => &["Esc cancel"],
            Screen::Place if self.merge.places.len() == 1 => &["u undo", "v whole file", "↑↓ scroll", "Esc back"],
            Screen::Place => &["n p next, previous", "u undo", "a all the rest", "v whole file", "↑↓ scroll", "Esc back"],
            Screen::File if self.merge.undecided() > 0 => &["Enter pick the rest", "n p next, previous", "↑↓ scroll", "Esc back"],
            Screen::File => &["Enter use this", "s use it and sync now", "n p next, previous place", "Esc change the picks"],
        };
        let keys = format!(" {} ", hints(keys, area.width.saturating_sub(4) as usize));
        let block = Block::bordered()
            .title(format!(" Resolve · {} ", self.path))
            .title_bottom(Line::from(keys).right_aligned())
            .border_style(Style::new().fg(Color::Yellow));
        let inner = block.inner(area);
        f.render_widget(block, area);
        match self.screen {
            Screen::Place => self.draw_place(f, inner),
            Screen::File => self.draw_file(f, inner),
        }
    }

    fn draw_place(&mut self, f: &mut Frame, area: Rect) {
        let cols = area.width as usize;
        let mut top = vec![self.progress(cols)];
        top.extend(wrap(&Line::raw(self.explain()), cols, 0));
        let [head, body, bar] =
            Layout::vertical([Constraint::Length(top.len() as u16 + 1), Constraint::Min(3), Constraint::Length(4)]).areas(area);
        f.render_widget(Paragraph::new(top), head);
        self.draw_versions(f, body);
        let mut lines = vec![Line::default()];
        lines.extend(self.choice_bar(cols));
        if !self.note.is_empty() {
            lines.push(Line::styled(self.note.clone(), Style::new().fg(Color::Yellow)));
        }
        f.render_widget(Paragraph::new(lines), bar);
    }

    fn progress(&self, cols: usize) -> Line<'static> {
        let places = &self.merge.places;
        let (auto, left) = (places.iter().filter(|p| p.auto.is_some()).count(), self.merge.undecided());
        let mut spans =
            vec![Span::styled(format!("Place {} of {}  ", self.at + 1, places.len()), Style::new().add_modifier(Modifier::BOLD))];
        if places.len() > 1 && 2 * places.len() + 50 <= cols {
            for (i, p) in places.iter().enumerate() {
                let (dot, color) = if p.pick.is_some() { ("✓", Color::Green) } else { ("○", Color::Yellow) };
                let style = Style::new().fg(color);
                spans.push(Span::styled(dot, if i == self.at { style.add_modifier(Modifier::REVERSED) } else { style }));
                spans.push(Span::raw(" "));
            }
        }
        if left > 0 {
            spans.push(Span::styled(format!(" {left} left to pick"), Style::new().fg(Color::Yellow)));
        }
        if auto > 0 {
            spans.push(Span::styled(format!("  ·  {auto} merged for you"), DIM));
        }
        Line::from(spans)
    }

    fn explain(&self) -> String {
        let p = &self.merge.places[self.at];
        let [here, there] = &self.names;
        let older = if self.mtimes[0] <= self.mtimes[1] { here } else { there };
        match (&p.auto, self.suggestion(p)) {
            (Some(Pick::Here), _) => format!("Only {here} changed this, so its version is used. You can pick another."),
            (Some(_), _) => format!("Only {there} changed this, so its version is used. You can pick another."),
            (_, Some(Pick::Combined)) => "Both machines changed different words here. Enter keeps both changes.".into(),
            (_, Some(_)) => format!("Both machines added lines here. Enter keeps both, {older}'s first (older)."),
            _ if p.here.is_empty() => format!("Only {there} has these lines."),
            _ if p.there.is_empty() => format!("Only {here} has these lines."),
            _ => "The versions differ here. Pick one, keep both, or write it yourself.".into(),
        }
    }

    /// The choices with their keys, on as many lines of `cols` as they take.
    fn choice_bar(&self, cols: usize) -> Rows {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let place = &self.merge.places[self.at];
        let mut items: Vec<Vec<Span>> = vec![];
        if self.for_rest {
            let [here, there] = &self.names;
            items.push(vec![Span::styled(format!("For all {} places left", self.merge.undecided()), bold.fg(Color::Yellow))]);
            if self.merge.places.iter().any(|p| p.pick.is_none() && self.suggestion(p).is_some()) {
                items.push(vec![key_cap("Enter"), Span::styled(" as suggested", bold.fg(Color::Green))]);
            }
            let labels = [here.clone(), there.clone(), format!("both, {here} first"), format!("both, {there} first")];
            items.extend(labels.into_iter().zip(1..).map(|(label, n)| vec![key_cap(&n.to_string()), Span::raw(format!(" {label}"))]));
        } else {
            items.push(vec![Span::styled("Keep", bold)]);
            let suggested = if place.pick.is_none() { self.suggestion(place) } else { None };
            for (key, label, pick) in self.choices() {
                let (cap, label) = (key_cap(&key.to_string()), format!(" {label}"));
                if place.pick.as_ref() == Some(&pick) {
                    items.push(vec![Span::styled(format!(" {key}{label} ✓ "), bold.fg(Color::Black).bg(Color::Green))]);
                } else if suggested.as_ref() == Some(&pick) {
                    items.insert(1, vec![key_cap("Enter"), Span::raw(" "), cap, Span::styled(label, bold.fg(Color::Green))]);
                } else {
                    items.push(vec![cap, Span::raw(label)]);
                }
            }
            items.push(match place.pick {
                Some(Pick::Edited(_)) => vec![Span::styled(" e edit ✓ ", bold.fg(Color::Black).bg(Color::Green))],
                _ => vec![key_cap("e"), Span::raw(" edit")],
            });
        }
        let mut lines = vec![Line::default()];
        for item in items {
            let item = Line::from(item);
            if lines.last().is_some_and(|l| l.width() > 0 && l.width() + item.width() > cols) {
                lines.push(Line::default());
            }
            let line = lines.last_mut().unwrap();
            line.spans.extend(item.spans);
            line.push_span(Span::raw("  "));
        }
        lines
    }

    fn draw_versions(&mut self, f: &mut Frame, area: Rect) {
        let cols = (area.width as usize).max(8);
        let few = if area.height < 18 { 1 } else { CONTEXT };
        let [above, below] = self.around().map(|lines| lines.iter().flat_map(|l| wrap(&plain(l).style(DIM), cols, 0)).collect::<Rows>());
        let above = above[above.len().saturating_sub(few)..].to_vec();
        let below = below[..below.len().min(few)].to_vec();

        let place = &self.merge.places[self.at];
        let edited = match &place.pick {
            Some(Pick::Edited(text)) => Some(text.lines().flat_map(|l| wrap(&plain(l), cols - 2, 0)).collect::<Rows>()),
            _ => None,
        };
        let wide = cols >= SIDE_BY_SIDE;
        let key = (self.at, cols);
        let versions = match self.versions.take() {
            Some((k, v)) if k == key => v,
            _ => lay_out(place, if wide { cols / 2 - 2 } else { cols - 2 }, cols - 2),
        };

        // The boxes from top to bottom: title, look and text of each, one or two in a row.
        let pick = place.pick.clone();
        let side = |i: usize| {
            let color = [HERE, THERE][i];
            let who = if i == 0 { format!("{}, this machine", self.names[0]) } else { self.names[1].clone() };
            let (tag, look) = match (&pick, i) {
                (None, _) => ("", Look::Open),
                (Some(Pick::Here), 0) | (Some(Pick::There), 1) => ("✓ ", Look::Picked(color)),
                (Some(Pick::HereFirst), 0) | (Some(Pick::ThereFirst), 1) => ("✓ first · ", Look::Picked(color)),
                (Some(Pick::HereFirst | Pick::ThereFirst), _) => ("✓ second · ", Look::Picked(color)),
                _ => ("", Look::Dropped),
            };
            (format!("{tag}{who} · edited {}", ago(self.mtimes[i])), look, &versions[i])
        };
        let mut boxes: Vec<Vec<(String, Look, &Rows)>> = match &edited {
            Some(rows) => vec![vec![("✓ your edit".to_string(), Look::Picked(EDITED), rows)]],
            None if wide => vec![vec![side(0), side(1)]],
            None => vec![vec![side(0)], vec![side(1)]],
        };
        if edited.is_none() && place.combined.is_some() {
            let (title, look) = match pick {
                Some(Pick::Combined) => ("✓ combined, with the edits of both", Look::Picked(EDITED)),
                None => ("combined, with the edits of both", Look::Open),
                _ => ("combined, with the edits of both", Look::Dropped),
            };
            boxes.push(vec![(title.to_string(), look, &versions[2])]);
        }

        let room = area.height.saturating_sub((above.len() + below.len()) as u16);
        let needs: Vec<u16> =
            boxes.iter().map(|row| row.iter().map(|(.., text)| text.len().max(1)).max().unwrap_or(1) as u16 + 2).collect();
        let heights = share(room, &needs);
        let mut y = area.y;
        let mut place_rows = |n: u16| {
            let r = Rect { y, height: n.min(area.bottom().saturating_sub(y)), ..area };
            y += r.height;
            r
        };
        f.render_widget(Paragraph::new(above.clone()), place_rows(above.len() as u16));
        self.max_scroll = 0;
        self.page = heights.iter().map(|h| h.saturating_sub(2)).min().unwrap_or(1).max(1) as usize;
        for (row, height) in boxes.iter().zip(heights) {
            let areas = Layout::horizontal(vec![Constraint::Fill(1); row.len()]).split(place_rows(height));
            for ((title, look, text), area) in row.iter().zip(areas.iter()) {
                let hidden = text.len().saturating_sub(area.height.saturating_sub(2) as usize);
                self.max_scroll = self.max_scroll.max(hidden);
                draw_box(f, *area, title, *look, text, self.scroll.min(hidden));
            }
        }
        f.render_widget(Paragraph::new(below.clone()), place_rows(below.len() as u16));
        self.scroll = self.scroll.min(self.max_scroll);
        self.versions = Some((key, versions));
    }

    /// The file above and below the current place, with the picks made so far.
    fn around(&self) -> [Vec<String>; 2] {
        let Merge { same, places } = &self.merge;
        let shown = |p: &Place| p.text().unwrap_or_else(|| p.here.clone());
        let (mut above, mut below) = (vec![], vec![]);
        for i in (0..=self.at).rev() {
            above.extend(same[i].lines().rev().take(CONTEXT).map(String::from));
            if i == 0 || above.len() >= CONTEXT {
                break;
            }
            above.extend(shown(&places[i - 1]).lines().rev().take(CONTEXT).map(String::from));
        }
        for i in self.at + 1..same.len() {
            below.extend(same[i].lines().take(CONTEXT).map(String::from));
            if i == places.len() || below.len() >= CONTEXT {
                break;
            }
            below.extend(shown(&places[i]).lines().take(CONTEXT).map(String::from));
        }
        above.truncate(CONTEXT);
        above.reverse();
        below.truncate(CONTEXT);
        if above.is_empty() {
            above.push("(start of the file)".into());
        }
        if below.is_empty() {
            below.push("(end of the file)".into());
        }
        [above, below]
    }

    fn draw_file(&mut self, f: &mut Frame, area: Rect) {
        let [head, body] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(area);
        let left = self.merge.undecided();
        let (title, color) = if left > 0 {
            (format!("{left} place(s) still need a pick"), Color::Yellow)
        } else {
            ("✓ The merged file".into(), Color::Green)
        };
        let mut legend = vec![Span::styled("Nothing is written until you sync.   ", DIM)];
        for (name, color) in [(self.names[0].as_str(), HERE), (self.names[1].as_str(), THERE), ("combined or edited", EDITED)] {
            legend.extend([Span::styled("▎", Style::new().fg(color)), Span::styled(format!("{name}  "), DIM)]);
        }
        let title = Line::styled(title, Style::new().fg(color).add_modifier(Modifier::BOLD));
        f.render_widget(Paragraph::new(vec![title, Line::from(legend)]), head);

        let cols = body.width as usize;
        let (rows, starts) = match self.file.take() {
            Some((c, rows, starts)) if c == cols => (rows, starts),
            _ => self.lay_out_file(cols),
        };
        self.page = body.height.max(1) as usize;
        self.max_scroll = rows.len().saturating_sub(self.page);
        if let Some(row) = self.jump.take().and_then(|i| starts.get(i)) {
            self.scroll = row.saturating_sub(CONTEXT);
        }
        self.scroll = self.scroll.min(self.max_scroll);
        f.render_widget(Paragraph::new(rows.iter().skip(self.scroll).take(self.page).cloned().collect::<Vec<_>>()), body);
        self.file = Some((cols, rows, starts));
    }

    /// The whole file, with a colored bar next to the lines that come from a place.
    fn lay_out_file(&self, cols: usize) -> (Rows, Vec<usize>) {
        let (mut rows, mut starts) = (vec![], vec![]);
        let mut push = |lines: Rows, bar: Option<Color>| {
            for row in lines.iter().flat_map(|l| wrap(l, cols.saturating_sub(2), 0)) {
                let bar = bar.map_or(Span::raw("  "), |c| Span::styled("▎ ", Style::new().fg(c)));
                rows.push(Line::from([vec![bar], row.spans].concat()));
            }
            rows.len()
        };
        let text = |s: &str| s.lines().map(plain).collect::<Rows>();
        for (i, same) in self.merge.same.iter().enumerate() {
            starts.push(push(text(same), None));
            let Some(p) = self.merge.places.get(i) else { break };
            let mut parts = match &p.pick {
                None => {
                    let marker = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
                    let [a, mid, b] = self.markers().map(|m| (vec![Line::styled(m, marker)], Color::Yellow));
                    vec![a, (text(&p.here), HERE), mid, (text(&p.there), THERE), b]
                }
                Some(Pick::Here) => vec![(text(&p.here), HERE)],
                Some(Pick::There) => vec![(text(&p.there), THERE)],
                Some(Pick::HereFirst) => vec![(text(&p.here), HERE), (text(&p.there), THERE)],
                Some(Pick::ThereFirst) => vec![(text(&p.there), THERE), (text(&p.here), HERE)],
                Some(Pick::Combined) => vec![(combined_lines(p), EDITED)],
                Some(Pick::Edited(s)) => vec![(text(s), EDITED)],
            };
            if parts.iter().all(|(lines, _)| lines.is_empty()) {
                let gone = p.here.lines().count().max(p.there.lines().count());
                parts = vec![(vec![Line::styled(format!("({gone} line(s) left out here)"), DIM)], Color::DarkGray)];
            }
            for (lines, color) in parts {
                push(lines, Some(color));
            }
        }
        (rows, starts)
    }
}

fn draw_box(f: &mut Frame, area: Rect, title: &str, look: Look, rows: &Rows, scroll: usize) {
    let (kind, style) = match look {
        Look::Open => (BorderType::Plain, Style::new().fg(Color::Gray)),
        Look::Picked(color) => (BorderType::Thick, Style::new().fg(color).add_modifier(Modifier::BOLD)),
        Look::Dropped => (BorderType::Plain, DIM),
    };
    let mut block = Block::bordered().border_type(kind).border_style(style).title(format!(" {title} "));
    let inner = block.inner(area);
    let below = rows.len().saturating_sub(scroll + inner.height as usize);
    if below > 0 {
        block = block.title_bottom(Line::from(format!(" ↓ {below} more rows ")).right_aligned());
    }
    f.render_widget(block, area);
    if rows.is_empty() {
        return f.render_widget(Line::styled("(nothing here)", DIM.add_modifier(Modifier::ITALIC)), inner);
    }
    let shown = rows.iter().skip(scroll).take(inner.height as usize);
    let dim = |l: &Line| Line::styled(l.to_string(), DIM);
    let shown: Rows = if look == Look::Dropped { shown.map(dim).collect() } else { shown.cloned().collect() };
    f.render_widget(Paragraph::new(shown), inner);
}

/// Both versions of a place in `cols` columns and their combination in `full`, with the
/// words marked that make the difference.
fn lay_out(p: &Place, cols: usize, full: usize) -> [Rows; 3] {
    let [here, there] = compare(&p.here, &p.there);
    let side = |lines: Vec<_>, color| lines.iter().flat_map(|runs| wrap(&styled(runs, Style::new(), mark(color)), cols, 0)).collect();
    [side(here, HERE), side(there, THERE), combined_lines(p).iter().flat_map(|l| wrap(l, full, 0)).collect()]
}

fn combined_lines(p: &Place) -> Rows {
    let mut lines: Rows = vec![Line::default()];
    for (text, source) in p.combined.iter().flatten() {
        let style = match source {
            Source::Both => Style::new(),
            Source::Here => mark(HERE),
            Source::There => mark(THERE),
        };
        for (i, piece) in text.split('\n').enumerate() {
            if i > 0 {
                lines.push(Line::default());
            }
            lines.last_mut().unwrap().extend(words(piece, style, Style::new()));
        }
    }
    if lines.last().is_some_and(|l| l.width() == 0) {
        lines.pop();
    }
    lines
}

fn mark(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
}

fn plain(l: &str) -> Line<'static> {
    Line::raw(l.replace('\t', "    "))
}

fn whole_lines(s: &str) -> String {
    if s.is_empty() || s.ends_with('\n') { s.to_string() } else { format!("{s}\n") }
}

/// Share `room` between boxes: each gets what it needs, or else an equal part.
fn share(room: u16, needs: &[u16]) -> Vec<u16> {
    let mut smallest: Vec<usize> = (0..needs.len()).collect();
    smallest.sort_by_key(|&i| needs[i]);
    let (mut left, mut out) = (room, vec![0; needs.len()]);
    for (done, i) in smallest.into_iter().enumerate() {
        out[i] = needs[i].min(left / (needs.len() - done) as u16);
        left -= out[i];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn resolver(base: Option<&str>, here: &str, there: &str) -> Resolver {
        Resolver::new("notes/plan.md", Merge::new(base, here, there), ["desktop".into(), "laptop".into()], [2_000, 1_000])
    }

    fn press(r: &mut Resolver, keys: &str) -> Outcome {
        let mut last = Outcome::Stay;
        for c in keys.chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                '\u{1b}' => KeyCode::Esc,
                '→' => KeyCode::Right,
                '←' => KeyCode::Left,
                c => KeyCode::Char(c),
            };
            last = r.on_key(code.into());
        }
        last
    }

    fn screen(r: &mut Resolver, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| r.draw(f)).unwrap();
        t.backend().to_string()
    }

    fn shows(r: &mut Resolver, texts: &[&str]) {
        let s = screen(r, 130, 40);
        for t in texts {
            assert!(s.contains(t), "no {t:?} in\n{s}");
        }
    }

    const BASE: &str = "a\nb\nc\nd\ne\nf\ng\n";

    #[test]
    fn picking_every_place_leads_to_the_merged_file() {
        let mut r = resolver(None, "a\nx\nc\nd\ny\nf\n", "a\n1\nc\nd\n2\nf\n");
        shows(&mut r, &["Place 1 of 2", "2 left to pick"]);
        press(&mut r, "1");
        shows(&mut r, &["Place 2 of 2", "1 left to pick"]);
        press(&mut r, "3");
        shows(&mut r, &["The merged file", "s use it and sync now"]);
        assert_eq!(r.merge.text().unwrap(), "a\nx\nc\nd\ny\n2\nf\n");
        assert!(matches!(press(&mut r, "\n"), Outcome::Done { sync: false }));
        assert!(matches!(press(&mut r, "s"), Outcome::Done { sync: true }));
    }

    #[test]
    fn enter_needs_a_pick_when_there_is_no_suggestion() {
        let mut r = resolver(None, "a\nx\n", "a\n1\n");
        press(&mut r, "\n");
        shows(&mut r, &["Pick what to keep first"]);
        press(&mut r, "→→");
        assert_eq!(r.merge.places[0].pick, Some(Pick::There));
        press(&mut r, "←←");
        assert_eq!(r.merge.places[0].pick, Some(Pick::ThereFirst));
        shows(&mut r, &["✓ first · laptop", "✓ second · desktop"]);
        press(&mut r, "u");
        assert_eq!(r.merge.places[0].pick, None);
    }

    #[test]
    fn enter_combines_edits_of_different_words() {
        let old = "run 200 demos on pc161 this week\n";
        let mut r = resolver(Some(old), "run 250 demos on pc161 this week\n", "run 200 demos on pc166 this week\n");
        shows(&mut r, &["changed different words", "combined, with the edits of both", "run 250 demos on pc166 this week", "5  combined"]);
        assert_eq!(r.draft(), "run 250 demos on pc166 this week\n", "editing starts from the suggestion");
        press(&mut r, "\n");
        assert_eq!(r.merge.text().unwrap(), "run 250 demos on pc166 this week\n");
        shows(&mut r, &["The merged file"]);
        press(&mut r, "\u{1b}");
        shows(&mut r, &["✓ combined, with the edits of both"]);
    }

    #[test]
    fn enter_keeps_lines_added_on_both_machines_oldest_first() {
        let mut r = resolver(Some("log\n"), "log\nfrom desktop\n", "log\nfrom laptop\n");
        shows(&mut r, &["Both machines added lines here", "laptop's first (older)"]);
        press(&mut r, "\n");
        assert_eq!(r.merge.text().unwrap(), "log\nfrom laptop\nfrom desktop\n");
    }

    #[test]
    fn starts_at_the_collision_and_shows_the_rest_as_merged() {
        let mut r = resolver(Some(BASE), "A\nb\nc\nhere\ne\nf\ng\n", "a\nb\nc\nthere\ne\nf\nG\n");
        shows(&mut r, &["Place 2 of 3", "1 left to pick", "2 merged for you"]);
        press(&mut r, "p");
        shows(&mut r, &["Only desktop changed this"]);
        press(&mut r, "n2");
        assert_eq!(r.merge.text().unwrap(), "A\nb\nc\nthere\ne\nf\nG\n");
    }

    #[test]
    fn a_merge_without_collisions_opens_on_the_result() {
        let mut r = resolver(Some(BASE), "A\nb\nc\nd\ne\nf\ng\n", "a\nb\nc\nd\ne\nf\nG\n");
        shows(&mut r, &["The merged file"]);
        assert!(matches!(press(&mut r, "\u{1b}"), Outcome::Stay), "back to the places first");
        assert!(matches!(press(&mut r, "\u{1b}"), Outcome::Close));
    }

    #[test]
    fn one_pick_for_all_the_rest() {
        let mut r = resolver(None, "a\nx\nc\nd\ny\nf\nz\ng\n", "a\n1\nc\nd\n2\nf\n3\ng\n");
        press(&mut r, "1a");
        shows(&mut r, &["For all 2 places left"]);
        press(&mut r, "\u{1b}a2");
        assert_eq!(r.merge.text().unwrap(), "a\nx\nc\nd\n2\nf\n3\ng\n");
        shows(&mut r, &["The merged file"]);

        let old = "one two three\nsame\nx\nsame too\n";
        let mut r = resolver(Some(old), "ONE two three\nsame\ny\nsame too\nmine\n", "one two THREE\nsame\nz\nsame too\nyours\n");
        press(&mut r, "a");
        shows(&mut r, &["as suggested"]);
        press(&mut r, "\n");
        assert_eq!(r.merge.undecided(), 1, "only the place without a suggestion is left");
        shows(&mut r, &["Place 2 of 3"]);
        press(&mut r, "1");
        assert_eq!(r.merge.text().unwrap(), "ONE two THREE\nsame\ny\nsame too\nyours\nmine\n");
    }

    #[test]
    fn editing_starts_from_the_pick_or_from_both_versions() {
        let mut r = resolver(None, "a\nx\n", "a\n1\n");
        assert_eq!(r.draft(), "<<<<<<< desktop\nx\n=======\n1\n>>>>>>> laptop\n");
        r.edited(r.draft());
        assert_eq!(r.merge.undecided(), 1);
        shows(&mut r, &["markers are still in the text"]);
        r.edited("mine\n".into());
        assert_eq!((r.merge.text().unwrap().as_str(), r.draft().as_str()), ("a\nmine\n", "mine\n"));
        shows(&mut r, &["✓ your edit", "e edit ✓"]);
        press(&mut r, "1");
        r.edited("x\n".into());
        assert_eq!(r.merge.places[0].pick, Some(Pick::Here), "an unchanged draft keeps the pick");
    }

    #[test]
    fn a_side_without_lines_has_its_own_choices() {
        let mut r = resolver(None, "a\nb\n", "a\nextra\nb\n");
        shows(&mut r, &["Only laptop has these lines", "leave it out", "(nothing here)"]);
        press(&mut r, "3");
        assert_eq!(r.merge.undecided(), 1, "3 and 4 aren't offered");
        press(&mut r, "1");
        assert_eq!(r.merge.text().unwrap(), "a\nb\n");
        shows(&mut r, &["(1 line(s) left out here)"]);
    }

    #[test]
    fn neighbours_give_context() {
        let mut r = resolver(None, "top\n[x] a task\n[ ] b task\n[ ] c task\n", "top\n[ ] a task\n[x] b task\n[x] c task\n");
        press(&mut r, "1");
        let s = screen(&mut r, 130, 40);
        let at = |t: &str| s.find(t).unwrap_or_else(|| panic!("no {t:?} in\n{s}"));
        assert!(at("Place 2 of 3") < at("[x] a task") && at("[x] a task") < at("[x] b task") && at("[x] b task") < at("[ ] c task"));
    }

    #[test]
    fn long_places_scroll_and_any_size_draws() {
        let long = |tag: &str, n: usize| (0..n).map(|i| format!("{tag} {i} {}\n", "word ".repeat(40))).collect::<String>();
        let mut r = resolver(None, &format!("top\n{}", long("here", 9)), &format!("top\n{}", long("there", 80)));
        shows(&mut r, &["more rows"]);
        press(&mut r, "G");
        shows(&mut r, &["there 79", "here 8"]);
        let combined = resolver(Some("one two three\n"), "ONE two three\n", "one two THREE\n");
        for r in [&mut r, &mut { combined }] {
            for keys in ["", "3", "\u{1b}e", "v"] {
                press(r, keys);
                for (w, h) in [(1, 1), (9, 4), (20, 8), (40, 12), (80, 24), (89, 30), (120, 40), (250, 70)] {
                    screen(r, w, h);
                    press(r, "jjGgkn");
                }
            }
        }
    }

    #[test]
    fn choices_never_break_in_the_middle() {
        let r = resolver(Some("one two three\n"), "ONE two three\n", "one two THREE\n");
        for cols in [40, 60, 90, 200] {
            let lines: Vec<String> = r.choice_bar(cols).iter().map(|l| l.to_string().trim_end().to_string()).collect();
            assert!(lines.iter().all(|l| l.chars().count() <= cols), "{lines:?}");
            assert!(lines[0].starts_with("Keep   Enter   5  combined   1  desktop"), "the suggestion comes first: {lines:?}");
            assert!(["both, desktop first", "both, laptop first"].iter().all(|c| lines.iter().any(|l| l.contains(c))));
        }
    }

    #[test]
    fn room_is_shared_by_need() {
        assert_eq!(share(30, &[5, 8]), [5, 8]);
        assert_eq!(share(20, &[50, 6]), [14, 6]);
        assert_eq!(share(20, &[50, 40, 3]), [9, 8, 3]);
    }
}
