use super::{update, CommandStep, Precheck, RunMode, Workflow};
use crate::backend::emerge;
use crate::config::Config;

pub fn depclean(cfg: &Config) -> Workflow {
    Workflow {
        name: "Dependency cleanup".into(),
        invocation: "clean".into(),
        steps: vec![update::depclean_step(cfg)],
        stop_on_failure: cfg.behavior.stop_on_failure,
    }
}

pub fn preserved_rebuild(cfg: &Config) -> Workflow {
    Workflow {
        name: "Preserved library rebuild".into(),
        invocation: "clean".into(),
        steps: vec![CommandStep::new(
            update::PRESERVED,
            "emerge",
            emerge::preserved_rebuild(cfg.output.quiet_build),
        )
        .root()
        .mode(RunMode::Progress)
        .precheck(Precheck {
            program: "emerge".into(),
            arguments: emerge::preserved_preview(),
            skip_if_contains: vec!["nothing to merge".into()],
            show_output: true,
        })],
        stop_on_failure: cfg.behavior.stop_on_failure,
    }
}

/// Distfiles are never touched by `update`; only here, and only after preview + confirmation.
pub fn distfiles(cfg: &Config) -> Workflow {
    Workflow {
        name: "Distfile cleanup".into(),
        invocation: "clean --distfiles".into(),
        steps: vec![CommandStep::new("Clean distfiles", "eclean-dist", vec!["--interactive".into()])
            .root()
            .confirm("Delete the obsolete distfiles listed above? Note: removed distfiles cannot be used for offline rebuilds.")
            .precheck(Precheck {
                program: "eclean-dist".into(),
                arguments: vec!["--pretend".into()],
                skip_if_contains: vec![],
                show_output: true,
            })],
        stop_on_failure: cfg.behavior.stop_on_failure,
    }
}

/// Old binary packages (eclean-pkg). Previewed first; confirmation warns about rollback packages.
pub fn binpkgs(cfg: &Config) -> Workflow {
    Workflow {
        name: "Binary package cleanup".into(),
        invocation: "clean --binpkgs".into(),
        steps: vec![CommandStep::new("Clean binary packages", "eclean-pkg", vec!["--interactive".into()])
            .root()
            .confirm("Delete the obsolete binary packages listed above? Note: this can remove packages you keep for rollbacks.")
            .precheck(Precheck {
                program: "eclean-pkg".into(),
                arguments: vec!["--pretend".into()],
                skip_if_contains: vec![],
                show_output: true,
            })],
        stop_on_failure: cfg.behavior.stop_on_failure,
    }
}
