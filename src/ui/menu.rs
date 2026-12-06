use crate::errors::PortError;
use crate::resolver::selection::parse_selection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    Update,
    Install,
    Remove,
    Search,
    Inspect,
    History,
    Maintenance,
    RawEmerge,
    UseFlags,
    Variants,
    Overlays,
    Updates,
    Exit,
}

pub const ITEMS: [(MenuItem, &str); 13] = [
    (MenuItem::Update, "Update system"),
    (MenuItem::Install, "Install packages"),
    (MenuItem::Remove, "Remove packages"),
    (MenuItem::Search, "Search packages"),
    (MenuItem::Inspect, "Inspect package"),
    (MenuItem::History, "Transaction history"),
    (MenuItem::Maintenance, "System maintenance"),
    (MenuItem::RawEmerge, "Raw emerge interface"),
    (MenuItem::UseFlags, "USE flags of a package"),
    (MenuItem::Variants, "Variant builds (compare two flag sets)"),
    (MenuItem::Overlays, "Overlays (list, enable, disable)"),
    (MenuItem::Updates, "Available updates (quick list)"),
    (MenuItem::Exit, "Exit"),
];

impl MenuItem {
    pub fn label(self) -> &'static str {
        ITEMS.iter().find(|(m, _)| *m == self).map(|(_, l)| *l).unwrap_or("")
    }
}

/// "1,2,3" -> [Update, Install, Remove], in entered order. Exit cannot be queued with others.
pub fn parse_queue(input: &str) -> Result<Vec<MenuItem>, PortError> {
    let ix = parse_selection(input, ITEMS.len(), false)?;
    let items: Vec<MenuItem> = ix.into_iter().map(|i| ITEMS[i - 1].0).collect();
    if items.len() > 1 && items.contains(&MenuItem::Exit) {
        return Err(PortError::Selection("Exit cannot be combined with other actions".into()));
    }
    Ok(items)
}

impl MenuItem {
    pub fn kind(self) -> crate::workflow::group::Kind {
        use crate::workflow::group::Kind;
        match self {
            MenuItem::Search | MenuItem::Inspect | MenuItem::History | MenuItem::Updates | MenuItem::Exit => Kind::ReadOnly,
            _ => Kind::SystemChanging,
        }
    }
}

/// "1+2,3": groups run in order. Rejected groups give an explanation; accepted ones run their
/// items one after another here (parallelism is permitted, never required).
pub fn parse_queue_groups(input: &str) -> Result<Vec<MenuItem>, PortError> {
    use crate::workflow::group::{parse_groups, plan, Op, Verdict};
    if !input.contains('+') {
        return parse_queue(input);
    }
    let groups = parse_groups(input, ITEMS.len())?;
    let mut out = Vec::new();
    for g in &groups {
        let items: Vec<MenuItem> = g.iter().map(|i| ITEMS[i - 1].0).collect();
        if items.len() > 1 && items.contains(&MenuItem::Exit) {
            return Err(PortError::Selection("Exit cannot be combined with other actions".into()));
        }
        let ops: Vec<Op> = items.iter().map(|m| Op { label: m.label().to_string(), kind: m.kind(), atoms: None }).collect();
        if let Verdict::Rejected(why) = plan(&ops) {
            return Err(PortError::Selection(format!("Group {} rejected: {why}", g.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("+"))));
        }
        for it in items {
            if !out.contains(&it) {
                out.push(it);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_and_sequence() {
        assert_eq!(parse_queue("4").unwrap(), vec![MenuItem::Search]);
        assert_eq!(
            parse_queue("1,2,3").unwrap(),
            vec![MenuItem::Update, MenuItem::Install, MenuItem::Remove]
        );
    }

    #[test]
    fn order_preserved() {
        assert_eq!(parse_queue("3,1").unwrap(), vec![MenuItem::Remove, MenuItem::Update]);
    }

    #[test]
    fn plus_groups() {
        assert_eq!(parse_queue_groups("4+6,1").unwrap(), vec![MenuItem::Search, MenuItem::History, MenuItem::Update]);
        let e = parse_queue_groups("1+3").unwrap_err().to_string();
        assert!(e.contains("rejected") && e.contains("one after another"), "{e}");
        assert_eq!(parse_queue_groups("1,2,3").unwrap(), parse_queue("1,2,3").unwrap());
        assert!(parse_queue_groups(&format!("4+{}", ITEMS.len())).is_err(), "Exit in a group");
    }

    #[test]
    fn invalid() {
        assert!(parse_queue(&(ITEMS.len() + 1).to_string()).is_err());
        assert!(parse_queue("x").is_err());
        assert!(parse_queue(&format!("1,{}", ITEMS.len())).is_err(), "Exit mixed");
        assert_eq!(parse_queue(&ITEMS.len().to_string()).unwrap(), vec![MenuItem::Exit]);
        assert_eq!(parse_queue("9,10,11").unwrap(), vec![MenuItem::UseFlags, MenuItem::Variants, MenuItem::Overlays]);
    }
}
