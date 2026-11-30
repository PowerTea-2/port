use super::{CommandStep, RunMode, Workflow};
use crate::backend::emerge;
use crate::config::{BinpkgMode, Config};

/// One emerge invocation for all atoms, so Portage resolves them as a single transaction.
pub fn build(atoms: &[String], cfg: &Config, pretend: bool, binpkg: BinpkgMode) -> Workflow {
    let mut step = CommandStep::new(
        "Install packages",
        "emerge",
        emerge::install(atoms, cfg.output.quiet_build, pretend, binpkg),
    )
    .note(&format!("Binary packages: {}", binpkg.describe()));
    if !pretend {
        step = step.root().mode(RunMode::Progress);
    }
    Workflow {
        name: "Install".into(),
        invocation: format!("install {}", atoms.join(" ")),
        steps: vec![step],
        stop_on_failure: cfg.behavior.stop_on_failure,
    }
}
