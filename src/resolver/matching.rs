//! Candidate classification and ranking. Pure functions, no I/O.
use crate::backend::eix::Candidate;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Exact,
    Prefix,
    Substring,
    Fuzzy(usize),
}

#[derive(Debug, Clone)]
pub struct Ranked {
    pub candidate: Candidate,
    pub kind: MatchKind,
    pub score: u32,
}

pub fn levenshtein(a: &str, b: &str) -> usize {
    if a.is_ascii() && b.is_ascii() {
        return distance(a.as_bytes(), b.as_bytes(), |x, y| x == y);
    }
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    distance(&a, &b, |x, y| x == y)
}

/// ASCII-case-insensitive distance; non-ASCII bytes compare exactly.
pub fn levenshtein_nocase(a: &str, b: &str) -> usize {
    distance(a.as_bytes(), b.as_bytes(), |x, y| x.eq_ignore_ascii_case(y))
}

/// Single-row edit distance; package names are short, so the row lives
/// on the stack and the hot fuzzy-search path never allocates.
fn distance<T>(a: &[T], b: &[T], eq: impl Fn(&T, &T) -> bool) -> usize {
    let mut stack = [0usize; 128];
    let mut heap = Vec::new();
    let row: &mut [usize] = if b.len() < stack.len() {
        &mut stack[..=b.len()]
    } else {
        heap.resize(b.len() + 1, 0);
        &mut heap
    };
    for (j, cell) in row.iter_mut().enumerate() {
        *cell = j;
    }
    for (i, ca) in a.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = (up + 1).min(row[j] + 1).min(diag + usize::from(!eq(ca, cb)));
            diag = up;
        }
    }
    row[b.len()]
}

pub fn classify(query: &str, name: &str, max_distance: usize) -> Option<(MatchKind, u32)> {
    let q = query.to_lowercase();
    let n = name.to_lowercase();
    if q.is_empty() {
        return None;
    }
    let ratio = (30 * q.chars().count() / n.chars().count().max(1)) as u32;
    if q == n {
        return Some((MatchKind::Exact, 100));
    }
    if n.starts_with(&q) {
        return Some((MatchKind::Prefix, 60 + ratio));
    }
    if n.contains(&q) {
        return Some((MatchKind::Substring, 40 + ratio / 2));
    }
    let d = levenshtein(&q, &n);
    if d <= max_distance {
        return Some((MatchKind::Fuzzy(d), 30u32.saturating_sub(5 * d as u32)));
    }
    None
}

/// Ranks by score (desc), then atom. Candidates that do not match are dropped.
pub fn rank(query: &str, cands: Vec<Candidate>, max_distance: usize) -> Vec<Ranked> {
    let mut v: Vec<Ranked> = cands
        .into_iter()
        .filter_map(|c| {
            classify(query, &c.name, max_distance).map(|(kind, score)| Ranked {
                candidate: c,
                kind,
                score,
            })
        })
        .collect();
    v.sort_by_cached_key(|r| (std::cmp::Reverse(r.score), r.candidate.atom()));
    v
}

#[derive(Debug, Clone)]
pub enum Decision {
    /// Safe to use without asking.
    Resolved(Candidate, MatchKind),
    /// The user must choose.
    Ambiguous(Vec<Ranked>),
    None,
}

/// A lone non-exact hit is only auto-selected when it is clearly the intent.
fn confident_single(query: &str, r: &Ranked) -> bool {
    match r.kind {
        MatchKind::Exact => true,
        MatchKind::Prefix | MatchKind::Substring => query.chars().count() >= 3,
        MatchKind::Fuzzy(d) => d <= 1 || (d <= 2 && query.chars().count() >= 6),
    }
}

pub fn decide(query: &str, ranked: Vec<Ranked>, auto_select_exact: bool) -> Decision {
    if ranked.is_empty() {
        return Decision::None;
    }
    let exact: Vec<&Ranked> = ranked.iter().filter(|r| r.kind == MatchKind::Exact).collect();
    if exact.len() == 1 && auto_select_exact {
        let r = exact[0];
        return Decision::Resolved(r.candidate.clone(), r.kind);
    }
    if ranked.len() == 1 && exact.is_empty() && confident_single(query, &ranked[0]) {
        let r = &ranked[0];
        return Decision::Resolved(r.candidate.clone(), r.kind);
    }
    Decision::Ambiguous(ranked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(cat: &str, name: &str) -> Candidate {
        Candidate {
            category: cat.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn distance() {
        assert_eq!(levenshtein("nvim", "vim"), 1);
        assert_eq!(levenshtein("nvim", "neovim"), 2);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("héllo", "hello"), 1);
        assert_eq!(levenshtein_nocase("NeoVim", "neovim"), 0);
        assert_eq!(levenshtein(&"a".repeat(200), &"b".repeat(200)), 200);
    }

    #[test]
    fn ranking_order() {
        let r = rank(
            "vim",
            vec![c("app-editors", "gvim"), c("app-editors", "vim-core"), c("app-editors", "vim"), c("x", "vimb")],
            2,
        );
        assert_eq!(r[0].candidate.name, "vim");
        assert_eq!(r[0].kind, MatchKind::Exact);
        assert!(matches!(r[1].kind, MatchKind::Prefix));
        assert_eq!(r.last().unwrap().candidate.name, "gvim");
    }

    #[test]
    fn misspelling_found() {
        let r = rank("neovmi", vec![c("app-editors", "neovim")], 2);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].kind, MatchKind::Fuzzy(2));
    }

    #[test]
    fn exact_unique_resolves() {
        let r = rank("mpv", vec![c("media-video", "mpv"), c("media-video", "mpv-mpris")], 2);
        assert!(matches!(decide("mpv", r, true), Decision::Resolved(..)));
    }

    #[test]
    fn exact_in_two_categories_is_ambiguous() {
        let r = rank("foo", vec![c("a-b", "foo"), c("c-d", "foo")], 2);
        assert!(matches!(decide("foo", r, true), Decision::Ambiguous(_)));
    }

    #[test]
    fn exact_not_auto_when_disabled() {
        let r = rank("mpv", vec![c("media-video", "mpv")], 2);
        assert!(matches!(decide("mpv", r, false), Decision::Ambiguous(_)));
    }

    #[test]
    fn multiple_non_exact_never_silent() {
        let r = rank("nvim", vec![c("app-editors", "neovim"), c("app-editors", "vim"), c("app-editors", "gvim")], 2);
        assert_eq!(r.len(), 3);
        assert!(matches!(decide("nvim", r, true), Decision::Ambiguous(_)));
    }

    #[test]
    fn lone_confident_fuzzy_resolves() {
        let r = rank("firefx", vec![c("www-client", "firefox")], 2);
        assert!(matches!(decide("firefx", r, true), Decision::Resolved(..)));
        let r = rank("nvim", vec![c("app-editors", "neovim")], 2);
        assert!(matches!(decide("nvim", r, true), Decision::Ambiguous(_)));
    }

    #[test]
    fn none() {
        assert!(matches!(decide("zzz", rank("zzz", vec![c("a-b", "firefox")], 2), true), Decision::None));
    }
}
