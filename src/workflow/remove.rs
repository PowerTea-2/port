use super::{CommandStep, Precheck, Workflow};
use crate::backend::emerge;
use crate::config::Config;

pub const DESELECT: &str = "Deselect from world";
pub const REMOVE: &str = "Remove packages";

/// Deselect (world file only), then ask Portage to depclean exactly those atoms.
/// Portage refuses removals that would break dependencies.
pub fn build(atoms: &[String], cfg: &Config, deselect_only: bool) -> Workflow {
    let mut deselect = CommandStep::new(DESELECT, "emerge", emerge::deselect(atoms)).root();
    if cfg.behavior.confirm_removals {
        deselect = deselect.confirm(&format!("Deselect {} from the world file?", atoms.join(", ")));
    }
    let mut steps = vec![deselect];
    if !deselect_only {
        let mut rm = CommandStep::new(REMOVE, "emerge", emerge::depclean_atoms(atoms))
            .root()
            .after(DESELECT)
            .precheck(Precheck {
                program: "emerge".into(),
                arguments: emerge::depclean_atoms_preview(atoms),
                skip_if_contains: vec!["no packages selected for removal".into()],
                show_output: true,
            });
        if cfg.behavior.confirm_removals {
            rm = rm.confirm("Remove the packages listed above?");
        }
        steps.push(rm);
    }
    Workflow {
        name: "Remove".into(),
        invocation: format!("remove {}", atoms.join(" ")),
        steps,
        stop_on_failure: cfg.behavior.stop_on_failure,
    }
}
