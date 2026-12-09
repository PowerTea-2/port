use super::{autounmask, CommandStep, RunMode, Workflow};
use crate::backend::emerge;
use crate::config::{BinpkgMode, Config};

pub const STEP: &str = "Install packages";

#[derive(Debug, Clone, Copy, Default)]
pub struct InstallOptions {
    pub pretend: bool,
    pub binpkg: BinpkgMode,
    /// Rebuild packages that are already installed (otherwise `[install] noreplace` decides).
    pub reinstall: bool,
    /// Let port handle Portage's autounmask suggestions (Portage only prints them, never writes).
    pub autounmask: bool,
    /// Fast mode: parallel builds and recorded dependencies (see `update::fast_args`).
    pub fast: Option<super::update::Jobs>,
}

/// One emerge invocation for all atoms, so Portage resolves them as a single transaction.
pub fn build(atoms: &[String], cfg: &Config, pretend: bool, binpkg: BinpkgMode) -> Workflow {
    build_with(atoms, cfg, &InstallOptions { pretend, binpkg, reinstall: true, autounmask: false, fast: None })
}

pub fn build_with(atoms: &[String], cfg: &Config, o: &InstallOptions) -> Workflow {
    let mut args = emerge::install(atoms, cfg.output.quiet_build, o.pretend, o.binpkg);
    let at = args.iter().position(|a| !a.starts_with('-')).unwrap_or(args.len());
    let mut extra: Vec<String> = Vec::new();
    if cfg.install.noreplace && !o.reinstall {
        extra.push("--noreplace".into());
    }
    if o.autounmask {
        extra.extend(autounmask::SUGGEST_ONLY.iter().map(|s| s.to_string()));
    }
    if let Some(j) = o.fast {
        extra.extend(super::update::fast_args(j, o.pretend));
    }
    args.splice(at..at, extra);
    let mut step = CommandStep::new(STEP, "emerge", args).note(&format!("Binary packages: {}", o.binpkg.describe()));
    if !o.pretend {
        step = step.root().mode(RunMode::Progress);
    }
    Workflow {
        name: "Install".into(),
        invocation: format!("install {}", atoms.join(" ")),
        steps: vec![step],
        stop_on_failure: cfg.behavior.stop_on_failure,
    }
}
