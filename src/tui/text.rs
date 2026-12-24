//! Display width, shortening and wrapping of text.
use crate::diff::Runs;
use ratatui::style::Style;
use ratatui::text::{Line, Span, StyledGrapheme};

pub fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Shorten from the left to `w` columns, keeping the end of the path visible.
pub fn fit(s: &str, w: usize) -> String {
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

/// Key hints in order of importance, as many as fit in `cols` columns. The last one always stays.
pub fn hints(keys: &[&str], cols: usize) -> String {
    let mut keys = keys.to_vec();
    while keys.len() > 1 && width(&keys.join(" · ")) > cols {
        keys.remove(keys.len() - 2);
    }
    keys.join(" · ")
}

/// Lay out one line of a file, with its marked words in a style of their own.
pub fn styled(runs: &Runs, plain: Style, marked: Style) -> Line<'static> {
    Line::from(runs.iter().flat_map(|(s, m)| words(s, if *m { marked } else { plain }, plain)).collect::<Vec<_>>())
}

/// `s` in `style`, except for the spaces around it, unless spaces are all there is.
pub fn words(s: &str, style: Style, plain: Style) -> [Span<'static>; 3] {
    let s = s.replace('\t', "    ");
    let core = if s.trim().is_empty() { 0..s.len() } else { s.len() - s.trim_start().len()..s.trim_end().len() };
    [(0..core.start, plain), (core.clone(), style), (core.end..s.len(), plain)].map(|(r, style)| Span::styled(s[r].to_string(), style))
}

/// Break a line into rows of at most `cols` columns, at spaces where possible.
/// Rows after the first are indented by `indent`.
pub fn wrap(line: &Line, cols: usize, indent: usize) -> Vec<Line<'static>> {
    let cells: Vec<StyledGrapheme> = line.styled_graphemes(Style::default()).collect();
    let cols = cols.max(indent + 2);
    let mut rows = vec![];
    let (mut start, mut at, mut used) = (0, 0, 0);
    let mut space = None;
    while at < cells.len() {
        let w = width(cells[at].symbol);
        if used + w > cols {
            let end = space.unwrap_or(at);
            rows.push(row(&cells[start..end], if rows.is_empty() { 0 } else { indent }));
            (start, at, used, space) = (end, end, indent, None);
            continue;
        }
        used += w;
        at += 1;
        if cells[at - 1].symbol == " " {
            space = Some(at);
        }
    }
    rows.push(row(&cells[start..], if rows.is_empty() { 0 } else { indent }));
    rows
}

fn row(cells: &[StyledGrapheme], indent: usize) -> Line<'static> {
    let mut spans = vec![Span::raw(" ".repeat(indent))];
    for c in cells {
        match spans.last_mut() {
            Some(s) if s.style == c.style => s.content.to_mut().push_str(c.symbol),
            _ => spans.push(Span::styled(c.symbol.to_string(), c.style)),
        }
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn rows(s: &str, cols: usize, indent: usize) -> Vec<String> {
        wrap(&Line::raw(s.to_string()), cols, indent).iter().map(ToString::to_string).collect()
    }

    #[test]
    fn fit_keeps_the_tail() {
        assert_eq!(fit("short", 10), "short");
        assert_eq!(fit("a/very/long/path", 8), "…ng/path");
        assert_eq!(width(&fit("日本語のフォルダ", 7)), 7);
    }

    #[test]
    fn hints_drop_the_least_important_but_not_the_last() {
        let keys = ["o sync", "x delete", "u undo", "? help"];
        assert_eq!(hints(&keys, 80), "o sync · x delete · u undo · ? help");
        assert_eq!(hints(&keys, 28), "o sync · x delete · ? help");
        assert_eq!(hints(&keys, 3), "? help");
    }

    #[test]
    fn wraps_at_spaces_or_inside_long_words() {
        assert_eq!(rows("", 10, 0), [""]);
        assert_eq!(rows("one two three", 8, 0), ["one two ", "three"]);
        assert_eq!(rows("one two three", 9, 2), ["one two ", "  three"]);
        assert_eq!(rows("abcdefghij", 4, 0), ["abcd", "efgh", "ij"]);
        assert_eq!(rows("日本語日本語", 5, 0), ["日本", "語日", "本語"]);
    }

    #[test]
    fn wrapped_rows_never_exceed_the_width_or_lose_text() {
        let text = "Lorem ipsum   dolor sit amet, https://example.org/a/very/long/address 日本語テキスト and é, done";
        for cols in 1..60 {
            for indent in [0, 1, 3] {
                let out = wrap(&Line::raw(text), cols, indent);
                assert!(out.iter().all(|r| r.width() <= cols.max(indent + 2)), "{cols} {indent}");
                let joined: String =
                    out.iter().enumerate().map(|(i, r)| r.to_string()[if i > 0 { indent } else { 0 }..].to_string()).collect();
                assert_eq!(joined, text);
            }
        }
    }

    #[test]
    fn wrapping_keeps_styles() {
        let red = Style::new().fg(Color::Red);
        let line = styled(&vec![("plain ".into(), false), ("marked\tword".into(), true)], Style::new(), red);
        let out = wrap(&line, 8, 0);
        assert_eq!(out[0].spans.len(), 1);
        assert!(out[1..].iter().flat_map(|l| &l.spans).all(|s| s.style == red || s.content.is_empty()));
    }

    #[test]
    fn marks_hug_the_words() {
        let red = Style::new().fg(Color::Red);
        let red_part = |s| words(s, red, Style::new()).iter().filter(|s| s.style == red).map(|s| s.content.to_string()).collect::<String>();
        assert_eq!(["word", " a word ", "word\t", "  "].map(red_part), ["word", "a word", "word", "  "]);
        assert_eq!(words(" a word\t", red, Style::new()).map(|s| s.content.to_string()).concat(), " a word    ");
    }
}
