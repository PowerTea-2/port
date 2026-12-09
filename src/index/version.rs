//! Gentoo version comparison (PMS 3.3): numbers, letter, suffixes, revision.
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version<'a> {
    nums: Vec<&'a str>,
    letter: Option<u8>,
    /// (rank, number): alpha 0, beta 1, pre 2, rc 3, p 5 (4 is "no suffix" when comparing).
    suffixes: Vec<(u8, u64)>,
    rev: u64,
}

const SUFFIXES: [(&str, u8); 5] = [("alpha", 0), ("beta", 1), ("pre", 2), ("rc", 3), ("p", 5)];

impl<'a> Version<'a> {
    /// `1.2.3b_rc1_p2-r3`; None when it is not a valid version.
    pub fn parse(v: &'a str) -> Option<Self> {
        let (main, rev) = match v.rsplit_once("-r") {
            Some((m, r)) if !r.is_empty() && r.bytes().all(|c| c.is_ascii_digit()) => (m, r.parse().ok()?),
            _ => (v, 0),
        };
        let mut parts = main.split('_');
        let head = parts.next()?;
        let (head, letter) = match head.as_bytes().last() {
            Some(c) if c.is_ascii_lowercase() => (&head[..head.len() - 1], Some(*c)),
            _ => (head, None),
        };
        let nums: Vec<&str> = head.split('.').collect();
        if nums.iter().any(|n| n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit())) {
            return None;
        }
        let mut suffixes = Vec::new();
        for s in parts {
            let (rank, rest) = SUFFIXES.iter().find_map(|(k, r)| s.strip_prefix(k).map(|rest| (*r, rest)))?;
            if !rest.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            suffixes.push((rank, if rest.is_empty() { 0 } else { rest.parse().ok()? }));
        }
        Some(Version { nums, letter, suffixes, rev })
    }
}

fn cmp_num_str(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

impl Ord for Version<'_> {
    fn cmp(&self, o: &Self) -> Ordering {
        // first component: as an integer
        let c = cmp_num_str(self.nums[0], o.nums[0]);
        if c != Ordering::Equal {
            return c;
        }
        // later components: with a leading zero, as strings without trailing zeros; else integers
        for (a, b) in self.nums.iter().zip(&o.nums).skip(1) {
            let c = if a.starts_with('0') || b.starts_with('0') { a.trim_end_matches('0').cmp(b.trim_end_matches('0')) } else { cmp_num_str(a, b) };
            if c != Ordering::Equal {
                return c;
            }
        }
        let c = self.nums.len().cmp(&o.nums.len()).then(self.letter.cmp(&o.letter));
        if c != Ordering::Equal {
            return c;
        }
        for i in 0..self.suffixes.len().max(o.suffixes.len()) {
            // a missing suffix ranks between rc and p
            let a = self.suffixes.get(i).copied().unwrap_or((4, 0));
            let b = o.suffixes.get(i).copied().unwrap_or((4, 0));
            let c = a.cmp(&b);
            if c != Ordering::Equal {
                return c;
            }
        }
        self.rev.cmp(&o.rev)
    }
}

impl PartialOrd for Version<'_> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// Compares two version strings; invalid ones sort before valid ones, then by text.
pub fn vercmp(a: &str, b: &str) -> Ordering {
    match (Version::parse(a), Version::parse(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => a.cmp(b),
    }
}

/// The version without its revision (`1.2-r3` -> `1.2`).
pub fn without_revision(v: &str) -> &str {
    match v.rsplit_once("-r") {
        Some((m, r)) if !r.is_empty() && r.bytes().all(|c| c.is_ascii_digit()) => m,
        _ => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Ordering::*;

    #[test]
    fn pms_ordering() {
        for (a, b, want) in [
            ("1.0", "1.0", Equal),
            ("1.0", "1.0.0", Less),
            ("1.10", "1.9", Greater),
            ("1.01", "1.1", Less),
            ("1.010", "1.01", Equal),
            ("1.0a", "1.0", Greater),
            ("1.0_alpha", "1.0_beta", Less),
            ("1.0_rc1", "1.0", Less),
            ("1.0", "1.0_p1", Less),
            ("1.0_p1", "1.0_p2", Less),
            ("1.0_pre", "1.0_pre1", Less),
            ("1.0-r1", "1.0", Greater),
            ("1.0-r10", "1.0-r9", Greater),
            ("2", "10", Less),
            ("0001", "1", Equal),
            ("1.2_beta3_p1", "1.2_beta3", Greater),
            ("1.2_beta3_rc1", "1.2_beta3", Less),
            ("9999", "153.8.0", Greater),
            ("20221230", "20220627", Greater),
            ("12345678901234567890", "12345678901234567891", Less),
        ] {
            assert_eq!(vercmp(a, b), want, "{a} vs {b}");
            assert_eq!(vercmp(b, a), want.reverse(), "{b} vs {a}");
        }
        assert!(Version::parse("1.0_foo").is_none() && Version::parse("a1").is_none() && Version::parse("1..2").is_none());
        assert_eq!(without_revision("1.2-r3"), "1.2");
        assert_eq!(without_revision("1.2"), "1.2");
    }
}
