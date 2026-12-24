//! Merging two versions of a text file, place by place. Given the text both machines had
//! at the last sync, edits that don't touch each other merge by themselves.
use similar::{Algorithm, ChangeTag, MergeResolution, TextDiff, TextMerge};
use std::borrow::Cow;

/// Most line pairs to compare when matching up the lines of a collision.
const MATCH_LIMIT: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    Here,
    There,
    HereFirst,
    ThereFirst,
    Combined,
    Edited(String),
}

/// Which machine's edit a piece of combined text comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Both,
    Here,
    There,
}

/// A spot where the two versions differ.
#[derive(Clone, Debug, Default)]
pub struct Place {
    pub here: String,
    pub there: String,
    pub pick: Option<Pick>,
    /// The merge's own pick, where only one machine changed the text.
    pub auto: Option<Pick>,
    /// Nothing was here at the last sync: both machines added lines in the same spot.
    pub added: bool,
    /// Both edits in one text, if they are about different words.
    pub combined: Option<Vec<(String, Source)>>,
}

impl Place {
    /// What goes into the merged file, once there is a pick.
    pub fn text(&self) -> Option<String> {
        let (here, there) = (self.here.as_str(), self.there.as_str());
        let parts = match self.pick.as_ref()? {
            Pick::Here => [here, ""],
            Pick::There => [there, ""],
            Pick::HereFirst => [here, there],
            Pick::ThereFirst => [there, here],
            Pick::Combined => return Some(self.combined.iter().flatten().map(|(s, _)| s.as_str()).collect()),
            Pick::Edited(s) => [s, ""],
        };
        let mut out = String::new();
        parts.iter().for_each(|p| append(&mut out, p));
        Some(out)
    }
}

/// The merged file is `same[0]`, `places[0]`, `same[1]`, `places[1]`, ..., `same[n]`.
#[derive(Clone, Debug)]
pub struct Merge {
    pub same: Vec<String>,
    pub places: Vec<Place>,
}

impl Merge {
    /// Without `base` every difference is left for the user to pick.
    pub fn new(base: Option<&str>, here: &str, there: &str) -> Merge {
        let newline = here.ends_with('\n') || there.ends_with('\n');
        let (here, there) = (terminated(here, newline), terminated(there, newline));
        let mut m = Merge { same: vec![String::new()], places: vec![] };
        match base {
            Some(b) => m.three_way(&terminated(b, newline), &here, &there),
            None => m.two_way(&here, &there, false),
        }
        m
    }

    pub fn undecided(&self) -> usize {
        self.places.iter().filter(|p| p.pick.is_none()).count()
    }

    /// The merged file, or None while a place has no pick.
    pub fn text(&self) -> Option<String> {
        let mut out = self.same[0].clone();
        for (place, same) in self.places.iter().zip(&self.same[1..]) {
            append(&mut out, &place.text()?);
            append(&mut out, same);
        }
        Some(out)
    }

    /// True if the picks add up to exactly this machine's version (or the other's).
    pub fn is_only(&self, side: &Pick) -> bool {
        self.places.iter().all(|p| p.text().as_ref() == Some(if *side == Pick::Here { &p.here } else { &p.there }))
    }

    fn three_way(&mut self, base: &str, here: &str, there: &str) {
        let merge = TextMerge::configure().algorithm(Algorithm::Patience).merge_lines(base, here, there);
        for r in merge.regions() {
            let old: String = r.base_range().filter_map(|i| merge.base_line(i)).collect();
            let here: String = r.ours_range().filter_map(|i| merge.ours_line(i)).collect();
            let there: String = r.theirs_range().filter_map(|i| merge.theirs_line(i)).collect();
            match r.resolution() {
                MergeResolution::Unchanged | MergeResolution::Both => self.same(&here),
                MergeResolution::Ours => self.decided(&here, &there, Pick::Here),
                MergeResolution::Theirs => self.decided(&here, &there, Pick::There),
                _ => self.collision(&old, &here, &there),
            }
        }
    }

    /// Both machines changed `old`. Match its lines up with what became of them, to be left
    /// with only what the two really disagree about.
    fn collision(&mut self, old: &str, here: &str, there: &str) {
        let [o, h, t] = [old, here, there].map(|s| s.split_inclusive('\n').collect::<Vec<_>>());
        if o.len() * h.len().max(t.len()) > MATCH_LIMIT {
            return self.chunk(old, here, there);
        }
        let (in_here, in_there) = (align(&o, &h), align(&o, &t));
        let (mut i, mut j, mut k) = (0, 0, 0);
        for n in 0..o.len() {
            let (Some(a), Some(b)) = (in_here[n], in_there[n]) else { continue };
            self.chunk(&o[i..n].concat(), &h[j..a].concat(), &t[k..b].concat());
            self.chunk(o[n], h[a], t[b]);
            (i, j, k) = (n + 1, a + 1, b + 1);
        }
        self.chunk(&o[i..].concat(), &h[j..].concat(), &t[k..].concat());
    }

    /// Lines that belong together in the three versions.
    fn chunk(&mut self, old: &str, here: &str, there: &str) {
        if here == there {
            self.same(here);
        } else if here == old {
            self.decided(here, there, Pick::There);
        } else if there == old {
            self.decided(here, there, Pick::Here);
        } else if let Some(text) = combine(old, here, there) {
            self.push(Place { here: here.into(), there: there.into(), combined: Some(text), ..Default::default() });
        } else {
            self.two_way(here, there, old.is_empty());
        }
    }

    fn two_way(&mut self, here: &str, there: &str, added: bool) {
        // Each hunk with the unchanged text before it.
        let mut hunks = vec![[String::new(), String::new(), String::new()]];
        for change in TextDiff::configure().algorithm(Algorithm::Patience).diff_lines(here, there).iter_all_changes() {
            let [_, h, t] = hunks.last_mut().unwrap();
            match change.tag() {
                ChangeTag::Delete => h.push_str(change.value()),
                ChangeTag::Insert => t.push_str(change.value()),
                ChangeTag::Equal => {
                    if !h.is_empty() || !t.is_empty() {
                        hunks.push(Default::default());
                    }
                    hunks.last_mut().unwrap()[0].push_str(change.value());
                }
            }
        }
        // Only blank lines or brackets in between: one place is easier to judge than two.
        let mut joined: Vec<[String; 3]> = vec![];
        for [gap, h, t] in hunks {
            match joined.last_mut() {
                Some([_, ph, pt]) if !has_words(&gap) && !(h.is_empty() && t.is_empty()) => {
                    *ph += &(gap.clone() + &h);
                    *pt += &(gap + &t);
                }
                _ => joined.push([gap, h, t]),
            }
        }
        for [gap, h, t] in joined {
            self.same(&gap);
            let [a, b] = [&h, &t].map(|s| s.split_inclusive('\n').collect::<Vec<_>>());
            if added || a.len().max(b.len()) > 6 {
                self.open(&h, &t, added);
                continue;
            }
            // A few edited lines are easier to judge one by one.
            let (mut i, mut j) = (0, 0);
            for (n, m) in align(&a, &b).into_iter().enumerate() {
                let Some(m) = m.filter(|_| has_words(a[n])) else { continue };
                self.open(&a[i..n].concat(), &b[j..m].concat(), false);
                self.open(a[n], b[m], false);
                (i, j) = (n + 1, m + 1);
            }
            self.open(&a[i..].concat(), &b[j..].concat(), false);
        }
    }

    fn same(&mut self, text: &str) {
        self.same.last_mut().unwrap().push_str(text);
    }

    fn decided(&mut self, here: &str, there: &str, pick: Pick) {
        self.push(Place { here: here.into(), there: there.into(), pick: Some(pick.clone()), auto: Some(pick), ..Default::default() });
    }

    fn open(&mut self, here: &str, there: &str, added: bool) {
        if here == there {
            return self.same(here);
        }
        self.push(Place { here: here.into(), there: there.into(), added, ..Default::default() });
    }

    fn push(&mut self, place: Place) {
        self.places.push(place);
        self.same.push(String::new());
    }
}

/// The lines both versions share, if they are as long as the file was at the last sync.
/// Then each machine only added text, and they can stand in for the old version.
pub fn shared_text(here: &str, there: &str, old_size: u64) -> Option<String> {
    let diff = TextDiff::configure().algorithm(Algorithm::Patience).diff_lines(here, there);
    let shared: String = diff.iter_all_changes().filter(|c| c.tag() == ChangeTag::Equal).map(|c| c.value()).collect();
    (shared.len() as u64 == old_size).then_some(shared)
}

/// Merge word by word. None if both edits touch the same words, or if either rewrote so
/// much that matching words up means little.
fn combine(old: &str, here: &str, there: &str) -> Option<Vec<(String, Source)>> {
    /// Stands for a line break inside a word's line.
    const BREAK: char = '\u{E000}';
    if [old, here, there].iter().any(|s| s.contains(BREAK)) || likeness(old, here) == 0.0 || likeness(old, there) == 0.0 {
        return None;
    }
    // One word per line, together with the whitespace after it, lets the line merge do the work.
    let words = |s: &str| {
        let mut out = String::new();
        let mut space = false;
        for c in s.chars() {
            if space && !c.is_whitespace() {
                out.push('\n');
            }
            space = c.is_whitespace();
            out.push(if c == '\n' { BREAK } else { c });
        }
        out
    };
    let (old, here, there) = (words(old), words(here), words(there));
    let merge = TextMerge::configure().algorithm(Algorithm::Patience).merge_lines(old.as_str(), here.as_str(), there.as_str());
    let text = |lines: Vec<&str>| lines.iter().map(|l| l.strip_suffix('\n').unwrap_or(l)).collect::<String>().replace(BREAK, "\n");
    merge
        .regions()
        .iter()
        .map(|r| {
            let here = || text(r.ours_range().filter_map(|i| merge.ours_line(i)).collect());
            let there = || text(r.theirs_range().filter_map(|i| merge.theirs_line(i)).collect());
            match r.resolution() {
                MergeResolution::Unchanged | MergeResolution::Both => Some((here(), Source::Both)),
                MergeResolution::Ours => Some((here(), Source::Here)),
                MergeResolution::Theirs => Some((there(), Source::There)),
                _ => None,
            }
        })
        .collect()
}

/// For each line of `a`, the line of `b` that it turned into, if there is one.
fn align(a: &[&str], b: &[&str]) -> Vec<Option<usize>> {
    let like: Vec<Vec<f32>> = a.iter().map(|x| b.iter().map(|y| likeness(x, y)).collect()).collect();
    let mut best = vec![vec![0.0; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let paired = if like[i][j] > 0.0 { like[i][j] + best[i + 1][j + 1] } else { 0.0 };
            best[i][j] = paired.max(best[i + 1][j]).max(best[i][j + 1]);
        }
    }
    let mut out = vec![None; a.len()];
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if like[i][j] > 0.0 && best[i][j] == like[i][j] + best[i + 1][j + 1] {
            out[i] = Some(j);
            (i, j) = (i + 1, j + 1);
        } else if best[i][j] == best[i + 1][j] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// How much two texts have in common, up to 1; 0 if that is less than half.
fn likeness(a: &str, b: &str) -> f32 {
    let (a, b) = (a.trim(), b.trim());
    if a == b {
        // Blank lines and brackets are the same everywhere, which says little.
        return if has_words(a) { 1.0 } else { 0.1 };
    }
    let ratio = if a.len().max(b.len()) <= 200 { TextDiff::from_chars(a, b).ratio() } else { TextDiff::from_words(a, b).ratio() };
    if ratio >= 0.5 { ratio } else { 0.0 }
}

fn has_words(s: &str) -> bool {
    s.contains(char::is_alphanumeric)
}

/// Append whole lines, ending the previous one if it has no newline.
fn append(out: &mut String, lines: &str) {
    if !out.is_empty() && !out.ends_with('\n') && !lines.is_empty() {
        out.push('\n');
    }
    out.push_str(lines);
}

fn terminated(s: &str, newline: bool) -> Cow<'_, str> {
    if newline && !s.is_empty() && !s.ends_with('\n') { format!("{s}\n").into() } else { s.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked(mut m: Merge, pick: Pick) -> String {
        m.places.iter_mut().for_each(|p| p.pick = Some(pick.clone()));
        m.text().unwrap()
    }

    fn sides(m: &Merge) -> Vec<(&str, &str)> {
        m.places.iter().map(|p| (p.here.as_str(), p.there.as_str())).collect()
    }

    #[test]
    fn edits_in_different_places_merge_by_themselves() {
        let m = Merge::new(Some("a\nb\nc\nd\ne\n"), "A\nb\nc\nd\ne\n", "a\nb\nc\nd\nE\nf\n");
        assert_eq!(m.undecided(), 0);
        assert_eq!(m.text().unwrap(), "A\nb\nc\nd\nE\nf\n");
    }

    #[test]
    fn the_same_edit_on_both_machines_is_no_place() {
        let m = Merge::new(Some("a\nb\n"), "a\nB\n", "a\nB\n");
        assert!(m.places.is_empty());
        assert_eq!(m.text().unwrap(), "a\nB\n");
    }

    #[test]
    fn a_collision_waits_for_a_pick() {
        let mut m = Merge::new(Some("intro\nold\nend\n"), "intro\nhere\nend\n", "intro\nthere\nend\n");
        assert_eq!((m.places.len(), m.undecided()), (1, 1));
        assert_eq!(m.text(), None);
        for (pick, want) in [
            (Pick::Here, "intro\nhere\nend\n"),
            (Pick::There, "intro\nthere\nend\n"),
            (Pick::HereFirst, "intro\nhere\nthere\nend\n"),
            (Pick::ThereFirst, "intro\nthere\nhere\nend\n"),
            (Pick::Edited("mine".into()), "intro\nmine\nend\n"),
            (Pick::Edited(String::new()), "intro\nend\n"),
        ] {
            m.places[0].pick = Some(pick);
            assert_eq!(m.text().unwrap(), want);
        }
    }

    #[test]
    fn edits_of_different_words_can_be_combined() {
        let old = "intro\n- [ ] move the images to WebP this week\n";
        let here = "intro\n- [ ] move the images to WebP and AVIF this week\n";
        let there = "intro\n- [x] move the images to WebP this week\n";
        let m = Merge::new(Some(old), here, there);
        assert_eq!(m.undecided(), 1, "combining is only a suggestion");
        let pieces = m.places[0].combined.clone().unwrap();
        assert_eq!(picked(m, Pick::Combined), "intro\n- [x] move the images to WebP and AVIF this week\n");
        let from = |s| pieces.iter().filter(|(_, from)| *from == s).map(|(t, _)| t.trim()).collect::<Vec<_>>();
        assert_eq!((from(Source::Here), from(Source::There)), (vec!["and AVIF"], vec!["[x]"]));
    }

    #[test]
    fn edits_of_the_same_words_or_rewrites_cannot() {
        assert!(combine("run 200 demos on pc161\n", "run 250 demos on pc161\n", "run 300 demos on pc161\n").is_none());
        assert!(combine("one two three four\n", "five six seven eight\n", "one two three 4\n").is_none());
        assert!(combine("same start here\n", "same start here A\n", "same start here B\n").is_none());
    }

    #[test]
    fn neighbouring_lines_are_told_apart() {
        let old = "speed = 10\nmode = fast\nretries = 3\n";
        let m = Merge::new(Some(old), "speed = 12\nmode = fast\nretries = 4\n", "speed = 10\nmode = slow\nretries = 5\n");
        assert_eq!(sides(&m).last(), Some(&("retries = 4\n", "retries = 5\n")));
        assert_eq!(m.undecided(), 1, "only the last line was changed twice");
        assert_eq!(picked_open(m, Pick::There), "speed = 12\nmode = slow\nretries = 5\n");

        let m = Merge::new(None, "[x] a task\n[ ] b task\n", "[ ] a task\n[x] b task\nmore\n");
        assert_eq!(m.places.len(), 3, "without the old version, one pick per line");
    }

    #[test]
    fn edited_lines_and_a_new_section_below_them() {
        let old = "## List\n- [ ] dark mode\n- [ ] RSS feed\n- [ ] move the images to WebP\n";
        let here = "## List\n- [x] dark mode\n- [ ] RSS feed\n- [ ] move the images to WebP and AVIF\n\n## Deploy\nrsync dist\n";
        let there = "## List\n- [ ] dark mode\n- [x] RSS feed\n- [x] move the images to WebP\n\n## Deploy\nscp -r dist server\n";
        let mut m = Merge::new(Some(old), here, there);
        let open: Vec<_> = m.places.iter().filter(|p| p.pick.is_none()).map(|p| (p.combined.is_some(), p.added)).collect();
        assert_eq!(open, [(true, false), (false, true)], "the line both edited, and what both added");
        for p in m.places.iter_mut().filter(|p| p.pick.is_none()) {
            p.pick = Some(if p.added { Pick::HereFirst } else { Pick::Combined });
        }
        let want = "## List\n- [x] dark mode\n- [x] RSS feed\n- [x] move the images to WebP and AVIF\n\n## Deploy\nrsync dist\nscp -r dist server\n";
        assert_eq!(m.text().unwrap(), want);
    }

    #[test]
    fn a_line_removed_here_and_edited_there_is_a_collision() {
        let m = Merge::new(
            Some("first task\nsecond task\nthird task\n"),
            "second task!\nthird task\n",
            "first task, urgent\nsecond task\nthird task\n",
        );
        assert_eq!(sides(&m), [("", "first task, urgent\n"), ("second task!\n", "second task\n")]);
        assert_eq!(m.undecided(), 1);
    }

    fn picked_open(mut m: Merge, pick: Pick) -> String {
        m.places.iter_mut().filter(|p| p.pick.is_none()).for_each(|p| p.pick = Some(pick.clone()));
        m.text().unwrap()
    }

    #[test]
    fn text_added_on_both_machines_needs_no_old_copy() {
        let (here, there) = ("# Plan\nstep 1\n\n## Mon\nx\n", "# Plan\nnote\nstep 1\n\n## Tue\ny\n");
        let base = shared_text(here, there, "# Plan\nstep 1\n\n".len() as u64).unwrap();
        let m = Merge::new(Some(&base), here, there);
        assert_eq!(m.undecided(), 1, "only the two additions at the end collide");
        assert!(m.places.last().unwrap().added);
        assert_eq!(picked_open(m, Pick::HereFirst), "# Plan\nnote\nstep 1\n\n## Mon\nx\n## Tue\ny\n");
        assert_eq!(shared_text("a\nb\n", "a\nc\n", 4), None, "a line was replaced, not added");
    }

    #[test]
    fn without_an_old_version_every_difference_is_a_place() {
        let m = Merge::new(None, "a\nx\nb\nc\n", "a\nb\nc\ny\n");
        assert_eq!(sides(&m), [("x\n", ""), ("", "y\n")]);
        assert_eq!(m.undecided(), 2);
    }

    #[test]
    fn blank_lines_do_not_split_a_place() {
        let m = Merge::new(None, "t\n\none\n\ntwo\n\nz\n", "t\n\n1\n\n2\n\nz\n");
        assert_eq!(sides(&m), [("one\n\ntwo\n", "1\n\n2\n")]);
        assert_eq!(m.same, ["t\n\n", "\nz\n"]);
    }

    #[test]
    fn a_missing_final_newline_never_glues_lines() {
        let m = Merge::new(None, "a\nhere", "a\nthere");
        assert_eq!(picked(m.clone(), Pick::HereFirst), "a\nhere\nthere");
        assert_eq!(picked(m, Pick::ThereFirst), "a\nthere\nhere");
        let m = Merge::new(None, "a\nb", "a\nb\n");
        assert!(m.places.is_empty(), "only the newline differs");
    }

    #[test]
    fn whole_sides_are_recognised() {
        let mut m = Merge::new(Some("a\nb\nc\nd\n"), "A\nb\nc\nd\n", "a\nb\nc\nD\n");
        assert!(!m.is_only(&Pick::Here) && !m.is_only(&Pick::There));
        m.places.iter_mut().for_each(|p| p.pick = Some(Pick::There));
        assert!(m.is_only(&Pick::There));
    }

    /// Whatever the inputs, picking one side everywhere must give back that side.
    #[test]
    fn both_versions_can_be_rebuilt_from_the_places() {
        let mut seed = 7u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..1000 {
            let words = [
                "- [ ] task one\n",
                "- [x] task one\n",
                "- [ ] task two\n",
                "\n",
                "}\n",
                "a much longer line of text\n",
                "a much longer line\n",
            ];
            let base: Vec<&str> = (0..rnd(12)).map(|_| words[rnd(7) as usize]).collect();
            let mut edited = || {
                let mut v = base.clone();
                for _ in 0..rnd(5) {
                    let at = rnd(v.len() as u64 + 1) as usize;
                    match rnd(3) {
                        0 if at < v.len() => drop(v.remove(at)),
                        1 if at < v.len() => v[at] = words[rnd(7) as usize],
                        _ => v.insert(at, words[rnd(7) as usize]),
                    }
                }
                v.concat()
            };
            let (here, there) = (edited(), edited());
            let unrelated = base.iter().rev().copied().collect::<String>();
            for old in [None, Some(base.concat()), Some(unrelated)] {
                let m = Merge::new(old.as_deref(), &here, &there);
                assert_eq!(m.same.len(), m.places.len() + 1);
                assert_eq!(picked(m.clone(), Pick::Here), here, "{old:?} {here:?} {there:?}");
                assert_eq!(picked(m, Pick::There), there, "{old:?} {here:?} {there:?}");
            }
        }
    }
}
