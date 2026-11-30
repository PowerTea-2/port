//! Queue groups: `1+2,3` = group {1,2} then group {3}. Groups run one after another; inside a
//! group, package operations merge into ONE `emerge` call, read-only tasks may overlap, and
//! combinations that change the system in incompatible ways are rejected.
//! Two `emerge` processes never run at the same time (they contend for vdb/world locks).
use crate::errors::PortError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Search, inspect, history, pretend: never touches Portage state.
    ReadOnly,
    /// Install/remove/update/sync/clean/raw emerge: changes system state.
    SystemChanging,
}

/// One operation in a group; `atoms` is Some for plain package operations that `emerge` accepts
/// together in a single call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub label: String,
    pub kind: Kind,
    pub atoms: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Exactly one emerge invocation over all atoms.
    Merged { atoms: Vec<String> },
    /// Only read-only operations: may run side by side.
    Parallel,
    /// A single operation.
    Single,
    Rejected(String),
}

pub fn plan(ops: &[Op]) -> Verdict {
    if ops.len() <= 1 {
        return Verdict::Single;
    }
    let changing: Vec<&Op> = ops.iter().filter(|o| o.kind == Kind::SystemChanging).collect();
    if changing.is_empty() {
        return Verdict::Parallel;
    }
    if changing.iter().all(|o| o.atoms.is_some()) && changing.len() == ops.len() {
        let mut atoms: Vec<String> = Vec::new();
        for a in changing.iter().flat_map(|o| o.atoms.iter().flatten()) {
            if !atoms.contains(a) {
                atoms.push(a.clone());
            }
        }
        return Verdict::Merged { atoms };
    }
    if changing.len() == 1 {
        // one system-changing op next to read-only ones: they are independent
        return Verdict::Single;
    }
    let names: Vec<&str> = changing.iter().map(|o| o.label.as_str()).collect();
    Verdict::Rejected(format!(
        "{} change the system in ways that cannot be combined safely; run them one after another instead (use commas)",
        names.join(" + ")
    ))
}

/// "1+2,3" -> [[1,2],[3]]; every number is checked against `max`.
pub fn parse_groups(input: &str, max: usize) -> Result<Vec<Vec<usize>>, PortError> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for part in input.split(',') {
        let mut g = Vec::new();
        for n in part.split('+') {
            let n = n.trim();
            let v: usize = n.parse().map_err(|_| PortError::Selection(format!("'{n}' is not a number")))?;
            if v == 0 || v > max {
                return Err(PortError::Selection(format!("{v} is out of range (1-{max})")));
            }
            if !g.contains(&v) {
                g.push(v);
            }
        }
        if g.is_empty() {
            return Err(PortError::Selection("empty selection".into()));
        }
        groups.push(g);
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(a: &str) -> Op {
        Op { label: format!("install {a}"), kind: Kind::SystemChanging, atoms: Some(vec![a.into()]) }
    }
    fn sys(l: &str) -> Op {
        Op { label: l.into(), kind: Kind::SystemChanging, atoms: None }
    }
    fn ro(l: &str) -> Op {
        Op { label: l.into(), kind: Kind::ReadOnly, atoms: None }
    }

    #[test]
    fn two_installs_merge_into_one_emerge() {
        assert_eq!(
            plan(&[install("app-editors/nvim"), install("app-editors/nano"), install("app-editors/nvim")]),
            Verdict::Merged { atoms: vec!["app-editors/nvim".into(), "app-editors/nano".into()] }
        );
    }

    #[test]
    fn incompatible_system_ops_are_rejected() {
        for ops in [vec![sys("update"), sys("remove")], vec![sys("sync"), install("a/b")], vec![sys("depclean"), sys("revdep-rebuild")]] {
            match plan(&ops) {
                Verdict::Rejected(m) => assert!(m.contains("one after another")),
                v => panic!("{v:?}"),
            }
        }
    }

    #[test]
    fn read_only_overlap_and_singles() {
        assert_eq!(plan(&[ro("search"), ro("history")]), Verdict::Parallel);
        assert_eq!(plan(&[ro("search"), sys("update")]), Verdict::Single);
        assert_eq!(plan(&[sys("update")]), Verdict::Single);
    }

    #[test]
    fn group_syntax() {
        assert_eq!(parse_groups("1+2,3", 9).unwrap(), vec![vec![1, 2], vec![3]]);
        assert_eq!(parse_groups("1,2,3", 9).unwrap(), vec![vec![1], vec![2], vec![3]]);
        assert_eq!(parse_groups("4+4", 9).unwrap(), vec![vec![4]]);
        for bad in ["", "1+", "+1", "0+1", "1+10", "a+b", "1,,2"] {
            assert!(parse_groups(bad, 9).is_err(), "{bad}");
        }
    }
}
