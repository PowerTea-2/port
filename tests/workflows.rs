use port_cli::config::Config;
use port_cli::errors::PortError;
use port_cli::workflow::update::{self, Tools, UpdateOptions};
use port_cli::workflow::{execute, install, remove, CommandStep, SkipReason, StepOutcome, StepRunner, StepStatus};
use std::collections::HashMap;

#[derive(Default)]
struct Mock {
    root: bool,
    missing: Vec<String>,
    outcomes: HashMap<String, StepOutcome>,
    captures: HashMap<String, (i32, String)>,
    answers: Vec<bool>,
    ran: Vec<String>,
    shown: Vec<String>,
}

impl StepRunner for Mock {
    fn run_step(&mut self, s: &CommandStep) -> StepOutcome {
        self.ran.push(s.name.clone());
        self.outcomes.get(&s.name).cloned().unwrap_or(StepOutcome::Success)
    }
    fn capture(&mut self, _p: &str, a: &[String]) -> Result<(i32, String), String> {
        Ok(self.captures.get(&a.join(" ")).cloned().unwrap_or((0, "something to do".into())))
    }
    fn confirm(&mut self, _: &str) -> bool {
        if self.answers.is_empty() { true } else { self.answers.remove(0) }
    }
    fn show(&mut self, t: &str) {
        self.shown.push(t.into());
    }
    fn tool_available(&self, p: &str) -> bool {
        !self.missing.iter().any(|m| m == p)
    }
    fn is_root(&self) -> bool {
        self.root
    }
}

fn root() -> Mock {
    Mock { root: true, ..Default::default() }
}
fn wf(opts: UpdateOptions) -> port_cli::workflow::Workflow {
    update::build(&Config::default(), &opts, &Tools { emaint: true, ..Default::default() })
}

#[test]
fn update_runs_stages_in_order() {
    let w = wf(UpdateOptions::default());
    let names: Vec<_> = w.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, [update::SYNC, update::EIX, update::WORLD, update::DEPCLEAN, update::PRESERVED]);
    let mut m = root();
    let r = execute(&w, &mut m).unwrap();
    assert!(r.complete());
    assert_eq!(r.exit_code(), 0);
    assert_eq!(m.ran, names);
}

#[test]
fn world_uses_spec_arguments_and_ask() {
    let w = wf(UpdateOptions { with_bdeps: true, ..Default::default() });
    let world = w.steps.iter().find(|s| s.name == update::WORLD).unwrap();
    for a in ["--ask", "--verbose", "--update", "--deep", "--newuse", "--with-bdeps=y", "@world"] {
        assert!(world.arguments.contains(&a.to_string()), "{a}");
    }
    let dc = w.steps.iter().find(|s| s.name == update::DEPCLEAN).unwrap();
    assert!(dc.arguments.contains(&"--ask".to_string()));
}

#[test]
fn world_failure_stops_everything_and_keeps_exit_code() {
    let w = wf(UpdateOptions::default());
    let mut m = root();
    m.outcomes.insert(update::WORLD.into(), StepOutcome::Failed(5));
    let r = execute(&w, &mut m).unwrap();
    assert_eq!(r.exit_code(), 5);
    assert!(!m.ran.contains(&update::DEPCLEAN.to_string()));
    assert!(!m.ran.contains(&update::PRESERVED.to_string()));
    assert!(!r.complete());
}

#[test]
fn sync_failure_halts_before_world() {
    let mut m = root();
    m.outcomes.insert(update::SYNC.into(), StepOutcome::Failed(2));
    let r = execute(&wf(UpdateOptions::default()), &mut m).unwrap();
    assert_eq!(m.ran, [update::SYNC]);
    assert_eq!(r.exit_code(), 2);
}

#[test]
fn declined_world_skips_cleanup() {
    let mut m = root();
    m.outcomes.insert(update::WORLD.into(), StepOutcome::Declined);
    let r = execute(&wf(UpdateOptions::default()), &mut m).unwrap();
    assert!(matches!(r.status_of(update::DEPCLEAN), Some(StepStatus::Skipped(SkipReason::DependencyUnmet, _))));
    assert!(!r.complete());
}

#[test]
fn cleanup_cancellation_is_reported_as_skipped_not_complete() {
    let mut m = root();
    m.answers = vec![false]; // decline our depclean confirmation
    let r = execute(&wf(UpdateOptions::default()), &mut m).unwrap();
    assert_eq!(r.status_of(update::DEPCLEAN), Some(&StepStatus::Declined));
    assert!(m.ran.contains(&update::PRESERVED.to_string()), "preserved rebuild still runs");
    assert!(!m.ran.contains(&update::DEPCLEAN.to_string()));
    assert!(!r.complete());
    assert!(r.summary().contains("INCOMPLETE"));
    assert!(r.summary().contains("declined by user"));
}

#[test]
fn cleanup_after_portage_declines() {
    let mut m = root();
    m.outcomes.insert(update::DEPCLEAN.into(), StepOutcome::Declined);
    let r = execute(&wf(UpdateOptions::default()), &mut m).unwrap();
    assert!(!r.complete());
    assert_eq!(r.exit_code(), 0);
}

#[test]
fn nothing_to_clean_is_complete() {
    let w = wf(UpdateOptions::default());
    let mut m = root();
    m.captures.insert("--pretend --depclean".into(), (0, " * Number to remove:  0\n".into()));
    m.captures.insert("--pretend --verbose @preserved-rebuild".into(), (0, ">>> Nothing to merge; quitting.".into()));
    let r = execute(&w, &mut m).unwrap();
    assert!(r.complete());
    assert!(!m.ran.contains(&update::DEPCLEAN.to_string()));
    assert!(!m.ran.contains(&update::PRESERVED.to_string()));
}

#[test]
fn missing_eix_update_is_skipped_not_fatal() {
    let mut m = root();
    m.missing.push("eix-update".into());
    let r = execute(&wf(UpdateOptions::default()), &mut m).unwrap();
    assert!(matches!(r.status_of(update::EIX), Some(StepStatus::Skipped(SkipReason::ToolMissing, _))));
    assert!(m.ran.contains(&update::WORLD.to_string()));
}

#[test]
fn eix_refresh_only_after_successful_sync() {
    let mut m = root();
    m.outcomes.insert(update::SYNC.into(), StepOutcome::Failed(1));
    let mut cfg = Config::default();
    cfg.behavior.stop_on_failure = false;
    let w = update::build(&cfg, &UpdateOptions::default(), &Tools { emaint: true, ..Default::default() });
    let r = execute(&w, &mut m).unwrap();
    assert!(matches!(r.status_of(update::EIX), Some(StepStatus::Skipped(SkipReason::DependencyUnmet, _))));
    assert!(m.ran.contains(&update::WORLD.to_string()));
}

#[test]
fn config_toggles_stages() {
    let mut cfg = Config::default();
    cfg.update.sync = false;
    cfg.update.preserved_rebuild = false;
    let w = update::build(&cfg, &UpdateOptions { no_clean: true, ..Default::default() }, &Tools { emaint: false, ..Default::default() });
    let names: Vec<_> = w.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, [update::WORLD]);
}

#[test]
fn sync_command_falls_back_to_emerge_sync() {
    let w = update::build(&Config::default(), &UpdateOptions::default(), &Tools { emaint: false, ..Default::default() });
    assert_eq!(w.steps[0].program, "emerge");
    assert_eq!(w.steps[0].arguments, ["--sync"]);
}

#[test]
fn pretend_needs_no_root_and_no_sync() {
    let w = wf(UpdateOptions { pretend: true, ..Default::default() });
    assert_eq!(w.steps.len(), 1);
    let mut m = Mock::default();
    assert!(execute(&w, &mut m).is_ok());
}

#[test]
fn changing_workflows_require_root() {
    let mut m = Mock::default();
    match execute(&wf(UpdateOptions::default()), &mut m) {
        Err(PortError::RootRequired { invocation, .. }) => assert_eq!(invocation, "update"),
        other => panic!("{other:?}"),
    }
    assert!(m.ran.is_empty());
    let w = install::build(&["app-editors/neovim".into()], &Config::default(), false, port_cli::config::BinpkgMode::Inherit);
    assert!(matches!(execute(&w, &mut m), Err(PortError::RootRequired { .. })));
}

#[test]
fn install_is_one_transaction_with_ask() {
    let atoms = vec!["www-client/firefox".to_string(), "media-video/mpv".to_string()];
    let w = install::build(&atoms, &Config::default(), false, port_cli::config::BinpkgMode::Inherit);
    assert_eq!(w.steps.len(), 1);
    let a = &w.steps[0].arguments;
    assert!(a.contains(&"--ask".to_string()));
    assert!(a.ends_with(&atoms));
}

#[test]
fn remove_deselects_then_depcleans_only_atoms() {
    let w = remove::build(&["app-editors/vim".into()], &Config::default(), false);
    assert_eq!(w.steps[0].arguments, ["--deselect", "app-editors/vim"]);
    assert!(w.steps[1].arguments.contains(&"--depclean".to_string()));
    assert_eq!(w.steps[1].arguments.last().unwrap(), "app-editors/vim");
    let mut m = root();
    m.answers = vec![false];
    let r = execute(&w, &mut m).unwrap();
    assert_eq!(r.status_of(remove::DESELECT), Some(&StepStatus::Declined));
    assert!(matches!(r.status_of(remove::REMOVE), Some(StepStatus::Skipped(SkipReason::DependencyUnmet, _))));
}

#[test]
fn missing_required_tool_fails_with_127() {
    let mut m = root();
    m.missing.push("emerge".into());
    let r = execute(&wf(UpdateOptions { pretend: true, ..Default::default() }), &mut m).unwrap();
    assert_eq!(r.exit_code(), 127);
}

#[test]
fn eix_step_is_dropped_when_a_sync_hook_already_runs_eix() {
    use port_cli::workflow::RunMode;
    let w = update::build(&Config::default(), &UpdateOptions::default(), &Tools { emaint: true, eix_by_sync_hook: true });
    assert!(!w.steps.iter().any(|s| s.name == update::EIX));
    assert_eq!(w.steps[0].mode, RunMode::Summarized);
    let d = tempfile::tempdir().unwrap();
    let hook = d.path().join("postsync.d/q-reinitialize");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\n# eix-update is mentioned only in a comment\nexit 0\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert!(!port_cli::backend::eix::sync_hook_runs_eix(d.path()));
    std::fs::write(d.path().join("postsync.d/eix"), "#!/bin/sh\n/usr/bin/eix-postsync\n").unwrap();
    std::fs::set_permissions(d.path().join("postsync.d/eix"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert!(port_cli::backend::eix::sync_hook_runs_eix(d.path()));
}
