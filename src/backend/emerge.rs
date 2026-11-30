//! Argument vectors for native emerge. Portage keeps all decisions.
use crate::config::{BinpkgMode, UpdateConfig};

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

pub fn world_update(cfg: &UpdateConfig, quiet_build: bool, with_bdeps: bool, pretend: bool, binpkg: BinpkgMode) -> Vec<String> {
    let mut a = vec![if pretend { "--pretend" } else { "--ask" }.to_string(), "--verbose".into(), "--update".into()];
    if cfg.deep {
        a.push("--deep".into());
    }
    if cfg.changed_use {
        a.push("--changed-use".into());
    } else if cfg.newuse {
        a.push("--newuse".into());
    }
    if cfg.keep_going {
        a.push("--keep-going".into());
    }
    if let Some(n) = cfg.backtrack {
        a.push(format!("--backtrack={n}"));
    }
    push_binpkg(&mut a, binpkg);
    if with_bdeps || cfg.with_bdeps {
        a.push("--with-bdeps=y".into());
    }
    if quiet_build && !pretend {
        a.push("--quiet-build=y".into());
    }
    a.push("@world".into());
    a
}

pub fn install(atoms: &[String], quiet_build: bool, pretend: bool, binpkg: BinpkgMode) -> Vec<String> {
    let mut a = vec![if pretend { "--pretend" } else { "--ask" }.to_string(), "--verbose".into()];
    push_binpkg(&mut a, binpkg);
    if quiet_build && !pretend {
        a.push("--quiet-build=y".into());
    }
    a.extend(atoms.iter().cloned());
    a
}

/// Adds exactly one native binary-package flag (never for `inherit`, never twice).
pub fn push_binpkg(args: &mut Vec<String>, mode: BinpkgMode) {
    if let Some(f) = mode.flag() {
        if !args.iter().any(|a| a == f) {
            args.push(f.to_string());
        }
    }
}

pub fn depclean_preview() -> Vec<String> {
    s(&["--pretend", "--depclean"])
}
pub fn depclean_ask() -> Vec<String> {
    s(&["--ask", "--verbose", "--depclean"])
}
pub fn deselect(atoms: &[String]) -> Vec<String> {
    let mut a = s(&["--deselect"]);
    a.extend(atoms.iter().cloned());
    a
}
pub fn depclean_atoms_preview(atoms: &[String]) -> Vec<String> {
    let mut a = depclean_preview();
    a.extend(atoms.iter().cloned());
    a
}
pub fn depclean_atoms(atoms: &[String]) -> Vec<String> {
    let mut a = depclean_ask();
    a.extend(atoms.iter().cloned());
    a
}
pub fn preserved_preview() -> Vec<String> {
    s(&["--pretend", "--verbose", "@preserved-rebuild"])
}
pub fn preserved_rebuild(quiet_build: bool) -> Vec<String> {
    let mut a = s(&["--ask", "--verbose"]);
    if quiet_build {
        a.push("--quiet-build=y".into());
    }
    a.push("@preserved-rebuild".into());
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_matches_spec() {
        let a = world_update(&UpdateConfig::default(), false, false, false, BinpkgMode::Inherit);
        assert_eq!(a, s(&["--ask", "--verbose", "--update", "--deep", "--newuse", "@world"]));
    }

    #[test]
    fn bdeps_and_quiet() {
        let a = world_update(&UpdateConfig::default(), true, true, false, BinpkgMode::Inherit);
        assert!(a.contains(&"--with-bdeps=y".to_string()));
        assert!(a.contains(&"--quiet-build=y".to_string()));
    }

    #[test]
    fn pretend_has_no_ask() {
        let a = world_update(&UpdateConfig::default(), true, false, true, BinpkgMode::Inherit);
        assert!(!a.contains(&"--ask".to_string()));
        assert!(a.contains(&"--pretend".to_string()));
    }
}
