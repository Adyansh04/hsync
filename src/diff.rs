use crate::engine::Ctx;
use crate::plan::{Change, Status};
use crate::scan::{self, Meta};
use crate::side::Side;
use crate::util::{ago, human_size, is_text};
use anyhow::Result;
use similar::{Algorithm, ChangeTag, DiffTag, TextDiff};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Info,
    Hunk,
    Same,
    Old,
    New,
}

/// A line in pieces; `true` marks words the other version doesn't have.
pub type Runs = Vec<(String, bool)>;

pub struct DiffView {
    pub path: String,
    pub lines: Vec<(Kind, Runs)>,
}

impl DiffView {
    fn line(&mut self, kind: Kind, text: impl Into<String>) {
        self.lines.push((kind, vec![(text.into(), false)]));
    }
}

const PREVIEW_LINES: usize = 400;

pub fn describe(name: &str, m: Option<&Meta>) -> String {
    match m {
        None => format!("{name}: not present"),
        Some(m) if m.kind == 'l' => format!("{name}: symlink -> {}", m.link),
        Some(m) => format!("{name}: {}, modified {}", human_size(m.size), ago(m.mtime)),
    }
}

/// Both versions of a file, this machine's first. None where there is none, or it is too big.
fn versions(ctx: &Ctx, c: &Change) -> Result<[Option<Vec<u8>>; 2]> {
    let max = ctx.cfg.diff_max_bytes;
    let fetch = |side, m: &Option<Meta>| match m {
        Some(m) if m.kind == 'f' && m.size <= max => scan::read_file(side, &ctx.peer, &c.path, max).map(Some),
        _ => Ok(None),
    };
    let (here, there) = std::thread::scope(|s| {
        let there = s.spawn(|| fetch(Side::Remote, &c.remote));
        (fetch(Side::Local, &c.local), there.join().expect("fetch thread"))
    });
    Ok([here?, there?])
}

/// Both versions as text, or None if either isn't a text file of a reasonable size.
pub fn texts(ctx: &Ctx, c: &Change) -> Result<Option<[String; 2]>> {
    Ok(match versions(ctx, c)? {
        [Some(a), Some(b)] if is_text(&a) && is_text(&b) => Some([String::from_utf8(a)?, String::from_utf8(b)?]),
        _ => None,
    })
}

/// Both texts line by line, with the words marked that only one of them has. Texts with
/// little in common stay unmarked: nearly everything would be.
pub fn compare(a: &str, b: &str) -> [Vec<Runs>; 2] {
    let diff = TextDiff::configure().algorithm(Algorithm::Patience).diff_words(a, b);
    let (mut shared, mut total) = (0, 0);
    for c in diff.iter_all_changes() {
        let n = c.value().trim().len();
        total += n;
        if c.tag() == ChangeTag::Equal {
            total += n;
            shared += 2 * n;
        }
    }
    let related = shared * 10 >= total * 4;
    let mut out = [vec![Runs::new()], vec![Runs::new()]];
    for c in diff.iter_all_changes() {
        let sides: &[usize] = match c.tag() {
            ChangeTag::Equal => &[0, 1],
            ChangeTag::Delete => &[0],
            ChangeTag::Insert => &[1],
        };
        let mark = related && c.tag() != ChangeTag::Equal;
        for &side in sides {
            for (n, piece) in c.value().split('\n').enumerate() {
                if n > 0 {
                    out[side].push(Runs::new());
                }
                if !piece.is_empty() {
                    out[side].last_mut().unwrap().push((piece.to_string(), mark));
                }
            }
        }
    }
    for lines in &mut out {
        if lines.last().is_some_and(Runs::is_empty) {
            lines.pop();
        }
    }
    out
}

/// "-" lines are the other machine, "+" lines this one.
pub fn build(ctx: &Ctx, c: &Change) -> Result<DiffView> {
    let (here, there) = (ctx.here(), ctx.there());
    let mut v = DiffView { path: c.path.clone(), lines: vec![] };
    v.line(Kind::Old, format!("- {}", describe(&there, c.remote.as_ref())));
    v.line(Kind::New, format!("+ {}", describe(&here, c.local.as_ref())));
    v.line(Kind::Info, "");
    if c.status == Status::TypeMismatch {
        v.line(Kind::Info, "One machine has a file where the other has a folder. Rename or remove one by hand.");
        return Ok(v);
    }
    let is_file = |m: &Option<Meta>| m.as_ref().is_some_and(|m| m.kind == 'f');
    let both = is_file(&c.local) && is_file(&c.remote);
    let [new, old] = versions(ctx, c)?;
    let text = |bytes: Option<Vec<u8>>| bytes.filter(|b| is_text(b)).and_then(|b| String::from_utf8(b).ok());

    match (text(old), text(new)) {
        (Some(a), Some(b)) => hunks(&mut v, &a, &b),
        (Some(a), None) | (None, Some(a)) if !both => {
            let (who, kind) = if c.local.is_none() { (&there, Kind::Old) } else { (&here, Kind::New) };
            v.line(Kind::Info, format!("Only on {who}:"));
            for l in a.lines().take(PREVIEW_LINES) {
                v.line(kind, l);
            }
            if a.lines().count() > PREVIEW_LINES {
                v.line(Kind::Info, format!("... first {PREVIEW_LINES} lines shown"));
            }
        }
        _ if both => {
            let paths = [c.path.clone()];
            let (a, b) = std::thread::scope(|s| {
                let r = s.spawn(|| scan::hashes(Side::Remote, &ctx.peer, &paths));
                (scan::hashes(Side::Local, &ctx.peer, &paths), r.join().expect("hash thread"))
            });
            let (new, old) = (a?.remove(&c.path).unwrap_or_default(), b?.remove(&c.path).unwrap_or_default());
            v.line(Kind::Info, "Binary or large file; no text diff.");
            v.line(Kind::Old, format!("- sha256 {old}"));
            v.line(Kind::New, format!("+ sha256 {new}"));
            v.line(Kind::Info, if old == new && !old.is_empty() { "Contents are identical." } else { "Contents differ." });
        }
        _ => v.line(Kind::Info, "No text preview (binary, too large or a symlink)."),
    }
    Ok(v)
}

fn hunks(v: &mut DiffView, old: &str, new: &str) {
    let diff = TextDiff::configure().algorithm(Algorithm::Patience).diff_lines(old, new);
    let groups = diff.grouped_ops(3);
    if groups.is_empty() {
        v.line(Kind::Info, "Contents are identical; only the timestamps differ.");
    }
    for group in groups {
        let (first, last) = (&group[0], group.last().unwrap());
        let (o, n) = (first.old_range().start, first.new_range().start);
        let (oe, ne) = (last.old_range().end, last.new_range().end);
        v.line(Kind::Hunk, format!("@@ -{},{} +{},{} @@", o + 1, oe - o, n + 1, ne - n));
        for op in &group {
            if op.tag() == DiffTag::Equal {
                for c in diff.iter_changes(op) {
                    v.line(Kind::Same, format!(" {}", c.value().trim_end_matches(['\n', '\r'])));
                }
                continue;
            }
            let side = |tag| diff.iter_changes(op).filter(|c| c.tag() == tag).map(|c| c.value()).collect::<String>();
            let [a, b] = compare(&side(ChangeTag::Delete), &side(ChangeTag::Insert));
            for (kind, sign, lines) in [(Kind::Old, "-", a), (Kind::New, "+", b)] {
                for mut runs in lines {
                    runs.insert(0, (sign.into(), false));
                    v.lines.push((kind, runs));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(lines: &[Runs]) -> Vec<&str> {
        lines.iter().flatten().filter(|(_, m)| *m).map(|(s, _)| s.as_str()).collect()
    }

    #[test]
    fn marks_the_words_that_differ() {
        let [a, b] = compare("run 200 demos on pc161\nsame\n", "run 250 demos on pc161\nsame\n");
        assert_eq!((marked(&a), marked(&b)), (vec!["200"], vec!["250"]));
        assert_eq!(a.len(), 2);
        let line: String = a[0].iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(line, "run 200 demos on pc161");
    }

    #[test]
    fn leaves_unrelated_texts_unmarked() {
        let [a, b] = compare("one two three\n", "red green blue\n\nmore\n");
        assert!(marked(&a).is_empty() && marked(&b).is_empty());
        assert_eq!((a.len(), b.len()), (1, 3));
        let [a, b] = compare("", "x\n");
        assert_eq!((a.len(), b.len()), (0, 1));
    }

    #[test]
    fn hunks_carry_signs_and_marks() {
        let mut v = DiffView { path: String::new(), lines: vec![] };
        hunks(&mut v, "a\nold word\nz\n", "a\nnew word\nz\n");
        let text: Vec<String> = v.lines.iter().map(|(_, r)| r.iter().map(|(s, _)| s.as_str()).collect()).collect();
        assert_eq!(text, ["@@ -1,3 +1,3 @@", " a", "-old word", "+new word", " z"]);
        assert_eq!(marked(&[v.lines[2].1.clone()]), ["old"]);
    }
}
