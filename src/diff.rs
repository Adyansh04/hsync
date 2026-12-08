use crate::engine::Ctx;
use crate::plan::{Change, Status};
use crate::scan::{self, Meta};
use crate::side::Side;
use crate::util::{ago, human_size};
use anyhow::Result;
use similar::{ChangeTag, TextDiff};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Info,
    Hunk,
    Same,
    Old,
    New,
}

pub struct DiffView {
    pub path: String,
    pub lines: Vec<(Kind, String)>,
}

const PREVIEW_LINES: usize = 400;

fn describe(name: &str, m: Option<&Meta>) -> String {
    match m {
        None => format!("{name}: not present"),
        Some(m) if m.kind == 'l' => format!("{name}: symlink -> {}", m.link),
        Some(m) => format!("{name}: {}, modified {}", human_size(m.size), ago(m.mtime)),
    }
}

fn text(bytes: &[u8]) -> Option<&str> {
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// "-" lines are the other machine, "+" lines this one.
pub fn build(ctx: &Ctx, c: &Change) -> Result<DiffView> {
    let (here, there) = (ctx.here(), ctx.there());
    let mut lines = vec![
        (Kind::Old, format!("- {}", describe(&there, c.remote.as_ref()))),
        (Kind::New, format!("+ {}", describe(&here, c.local.as_ref()))),
        (Kind::Info, String::new()),
    ];
    if c.status == Status::TypeMismatch {
        lines.push((Kind::Info, "One machine has a file where the other has a folder. Rename or remove one by hand.".into()));
        return Ok(DiffView { path: c.path.clone(), lines });
    }
    let is_file = |m: &Option<Meta>| m.as_ref().is_some_and(|m| m.kind == 'f');
    let max = ctx.cfg.diff_max_bytes;
    let fetch = |side, m: &Option<Meta>| -> Result<Option<Vec<u8>>> {
        Ok(match m {
            Some(meta) if meta.kind == 'f' && meta.size <= max => Some(scan::read_file(side, &ctx.peer, &c.path, max)?),
            _ => None,
        })
    };
    let (old, new) = std::thread::scope(|s| {
        let r = s.spawn(|| fetch(Side::Remote, &c.remote));
        (r.join().expect("fetch thread"), fetch(Side::Local, &c.local))
    });
    let (old, new) = (old?, new?);

    match (old.as_deref().map(text), new.as_deref().map(text)) {
        (Some(Some(a)), Some(Some(b))) => {
            let d = TextDiff::from_lines(a, b);
            let groups = d.grouped_ops(3);
            if groups.is_empty() {
                lines.push((Kind::Info, "Contents are identical; only the timestamps differ.".into()));
            }
            for group in groups {
                let (o, n) = (group[0].old_range().start, group[0].new_range().start);
                let (oe, ne) = (group.last().unwrap().old_range().end, group.last().unwrap().new_range().end);
                lines.push((Kind::Hunk, format!("@@ -{},{} +{},{} @@", o + 1, oe - o, n + 1, ne - n)));
                for op in &group {
                    for ch in d.iter_changes(op) {
                        let (k, sign) = match ch.tag() {
                            ChangeTag::Equal => (Kind::Same, ' '),
                            ChangeTag::Delete => (Kind::Old, '-'),
                            ChangeTag::Insert => (Kind::New, '+'),
                        };
                        lines.push((k, format!("{sign}{}", ch.value().trim_end_matches(['\n', '\r']))));
                    }
                }
            }
        }
        (Some(Some(a)), None) | (None, Some(Some(a))) if !(is_file(&c.local) && is_file(&c.remote)) => {
            let (who, k) = if c.local.is_none() { (&there, Kind::Old) } else { (&here, Kind::New) };
            lines.push((Kind::Info, format!("Only on {who}:")));
            lines.extend(a.lines().take(PREVIEW_LINES).map(|l| (k, l.to_string())));
            if a.lines().count() > PREVIEW_LINES {
                lines.push((Kind::Info, format!("... first {PREVIEW_LINES} lines shown")));
            }
        }
        _ if is_file(&c.local) && is_file(&c.remote) => {
            let paths = [c.path.clone()];
            let (a, b) = std::thread::scope(|s| {
                let r = s.spawn(|| scan::hashes(Side::Remote, &ctx.peer, &paths));
                (r.join().expect("hash thread"), scan::hashes(Side::Local, &ctx.peer, &paths))
            });
            let (a, b) = (a?.remove(&c.path).unwrap_or_default(), b?.remove(&c.path).unwrap_or_default());
            lines.push((Kind::Info, "Binary or large file; no text diff.".into()));
            lines.push((Kind::Old, format!("- sha256 {a}")));
            lines.push((Kind::New, format!("+ sha256 {b}")));
            lines.push((Kind::Info, if a == b && !a.is_empty() { "Contents are identical." } else { "Contents differ." }.into()));
        }
        _ => lines.push((Kind::Info, "No text preview (binary, too large or a symlink).".into())),
    }
    Ok(DiffView { path: c.path.clone(), lines })
}
