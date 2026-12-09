//! Atoms as written in package.mask / package.accept_keywords: an operator, `cat/pkg` (with `*`
//! wildcards for a whole category or name), a version (`=…*` for a prefix), `:slot`, `::repo`.
//! USE dependencies (`[...]`) are not part of a match here and are ignored.
use super::version::{vercmp, without_revision};
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskAtom {
    op: Op,
    pub cat: String,
    pub pn: String,
    version: String,
    slot: Option<String>,
    repo: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Any,
    Eq,
    EqGlob,
    Ge,
    Le,
    Gt,
    Lt,
    Tilde,
}

impl MaskAtom {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.split('[').next().unwrap_or(s).trim();
        let (rest, repo) = match s.split_once("::") {
            Some((a, r)) => (a, Some(r.to_string())),
            None => (s, None),
        };
        let (rest, slot) = match rest.split_once(':') {
            Some((a, sl)) => (a, Some(sl.split('/').next().unwrap_or(sl).to_string())),
            None => (rest, None),
        };
        let op_len = rest.find(|c: char| !"=<>~".contains(c)).unwrap_or(rest.len());
        let (ops, cpv) = rest.split_at(op_len);
        let (cat, pv) = cpv.split_once('/')?;
        let ok = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || "+_.-*".contains(c));
        if !ok(cat) || !ok(pv) {
            return None;
        }
        let mut op = match ops {
            "" => Op::Any,
            "=" => Op::Eq,
            ">=" => Op::Ge,
            "<=" => Op::Le,
            ">" => Op::Gt,
            "<" => Op::Lt,
            "~" => Op::Tilde,
            _ => return None,
        };
        let (pn, mut version) = if op == Op::Any {
            (pv.to_string(), String::new())
        } else {
            let (n, v) = crate::workflow::autounmask::split_pv(pv)?;
            (n.to_string(), v.to_string())
        };
        if op == Op::Eq && version.ends_with('*') {
            version.pop();
            op = Op::EqGlob;
        }
        Some(MaskAtom { op, cat: cat.to_string(), pn, version, slot, repo })
    }

    /// `cat/pkg` when it names one package (no wildcard), for indexing by package.
    pub fn cp(&self) -> Option<String> {
        (self.cat != "*" && self.pn != "*").then(|| format!("{}/{}", self.cat, self.pn))
    }

    pub fn matches(&self, cat: &str, pn: &str, version: &str, slot: &str, repo: &str) -> bool {
        if (self.cat != "*" && self.cat != cat) || (self.pn != "*" && self.pn != pn) {
            return false;
        }
        if self.slot.as_deref().is_some_and(|s| s != slot.split('/').next().unwrap_or(slot)) || self.repo.as_deref().is_some_and(|r| r != repo) {
            return false;
        }
        let c = || vercmp(version, &self.version);
        match self.op {
            Op::Any => true,
            Op::Eq => c() == Ordering::Equal,
            Op::EqGlob => version.starts_with(&self.version),
            Op::Ge => c() != Ordering::Less,
            Op::Le => c() != Ordering::Greater,
            Op::Gt => c() == Ordering::Greater,
            Op::Lt => c() == Ordering::Less,
            Op::Tilde => vercmp(without_revision(version), without_revision(&self.version)) == Ordering::Equal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(atom: &str, v: &str) -> bool {
        MaskAtom::parse(atom).unwrap().matches("dev-lang", "python", v, "3.12/3.12t", "gentoo")
    }

    #[test]
    fn operators_slots_repos_wildcards() {
        assert!(m("dev-lang/python", "3.12.4"));
        assert!(m("=dev-lang/python-3.12.4", "3.12.4") && !m("=dev-lang/python-3.12.4", "3.12.4-r1"));
        assert!(m("=dev-lang/python-3.12*", "3.12.4") && !m("=dev-lang/python-3.12*", "3.13.0"));
        assert!(m(">=dev-lang/python-3.12", "3.12.0") && !m(">dev-lang/python-3.12.4", "3.12.4"));
        assert!(m("<dev-lang/python-3.13", "3.12.9") && m("<=dev-lang/python-3.12.4", "3.12.4"));
        assert!(m("~dev-lang/python-3.12.4", "3.12.4-r2") && !m("~dev-lang/python-3.12.4", "3.12.5"));
        assert!(m("dev-lang/python:3.12", "3.12.4") && !m("dev-lang/python:3.13", "3.12.4"));
        assert!(m("dev-lang/python::gentoo", "1") && !m("dev-lang/python::guru", "1"));
        assert!(m(">=dev-lang/python-3.12:3.12::gentoo[sqlite]", "3.12.4"));
        assert!(m("*/*", "1") && m("dev-lang/*", "1") && m("*/python", "1") && !m("dev-libs/*", "1"));
        assert!(!m("dev-lang/pythonx", "1"));
        assert_eq!(MaskAtom::parse("*/*").unwrap().cp(), None);
        assert_eq!(MaskAtom::parse(">=a/b-1").unwrap().cp().as_deref(), Some("a/b"));
        assert!(MaskAtom::parse("noslash").is_none() && MaskAtom::parse("!a/b").is_none() && MaskAtom::parse(">=a/b").is_none());
    }
}
