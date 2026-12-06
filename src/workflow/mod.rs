//! Structured workflows: every operation is data, executed by one engine,
//! so the CLI and the TUI share a single implementation.
pub mod actions;
pub mod autounmask;
pub mod check;
pub mod clean_report;
pub mod config_journal;
pub mod diagnose;
pub mod cleanup;
pub mod group;
pub mod history;
pub mod install;
pub mod journal;
pub mod orphans;
pub mod preview;
pub mod pretend_cache;
pub mod rebuild;
pub mod remove;
pub mod update;
pub mod verify;

use crate::errors::PortError;
use crate::runner::term::strip_ansi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Transparent terminal relay (colors, prompts, progress untouched).
    Plain,
    /// Compact progress interface (falls back to Plain when unavailable).
    Progress,
    /// Output goes to the session log only; afterwards a short summary is printed (for chatty,
    /// non-interactive tools such as eix-update). Never used for anything that may prompt.
    Summarized,
}

/// Read-only command run before a step; may hide the step when there is nothing to do.
#[derive(Debug, Clone)]
pub struct Precheck {
    pub program: String,
    pub arguments: Vec<String>,
    pub skip_if_contains: Vec<String>,
    pub show_output: bool,
}

#[derive(Debug, Clone)]
pub struct CommandStep {
    pub name: String,
    pub program: String,
    pub arguments: Vec<String>,
    pub requires_root: bool,
    pub mode: RunMode,
    pub confirm: Option<String>,
    pub depends_on: Vec<String>,
    pub precheck: Option<Precheck>,
    /// Failure is reported but does not halt the workflow; a missing tool skips the step.
    pub optional: bool,
    /// Shown to the user before/while the step runs (e.g. the binary package policy).
    pub note: Option<String>,
    /// Environment overrides for this step's child process only.
    pub env: Vec<(String, String)>,
}

impl CommandStep {
    pub fn new(name: &str, program: &str, arguments: Vec<String>) -> Self {
        Self {
            name: name.into(),
            program: program.into(),
            arguments,
            requires_root: false,
            mode: RunMode::Plain,
            confirm: None,
            depends_on: Vec::new(),
            precheck: None,
            optional: false,
            note: None,
            env: Vec::new(),
        }
    }
    pub fn root(mut self) -> Self {
        self.requires_root = true;
        self
    }
    pub fn mode(mut self, m: RunMode) -> Self {
        self.mode = m;
        self
    }
    pub fn confirm(mut self, text: &str) -> Self {
        self.confirm = Some(text.into());
        self
    }
    pub fn after(mut self, name: &str) -> Self {
        self.depends_on.push(name.into());
        self
    }
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }
    pub fn env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }
    pub fn note(mut self, n: &str) -> Self {
        self.note = Some(n.into());
        self
    }
    pub fn precheck(mut self, p: Precheck) -> Self {
        self.precheck = Some(p);
        self
    }
}

impl Workflow {
    /// The same workflow starting at step `name` (steps before it already succeeded); dependencies
    /// on dropped steps are removed. Unchanged when no step has that name.
    pub fn resume_from(mut self, name: &str) -> Self {
        if let Some(i) = self.steps.iter().position(|s| s.name == name) {
            let dropped: Vec<String> = self.steps.drain(..i).map(|s| s.name).collect();
            for s in &mut self.steps {
                s.depends_on.retain(|d| !dropped.contains(d));
            }
        }
        self
    }

    /// Sets an environment variable for step `name`'s child process only.
    pub fn with_env(mut self, name: &str, key: &str, value: &str) -> Self {
        if let Some(s) = self.steps.iter_mut().find(|s| s.name == name) {
            s.env.retain(|(k, _)| k != key);
            s.env.push((key.to_string(), value.to_string()));
        }
        self
    }

    /// Adds `arg` to step `name` (before its package arguments), replacing an existing `--opt=` value.
    pub fn with_arg(mut self, name: &str, arg: &str) -> Self {
        if let Some(s) = self.steps.iter_mut().find(|s| s.name == name) {
            let key = arg.split('=').next().unwrap_or(arg).to_string();
            s.arguments.retain(|a| a.split('=').next() != Some(key.as_str()));
            let at = s.arguments.iter().position(|a| !a.starts_with('-')).unwrap_or(s.arguments.len());
            s.arguments.insert(at, arg.to_string());
        }
        self
    }
}

#[derive(Debug, Clone)]
pub struct Workflow {
    pub name: String,
    /// Sub-command line for the "run with sudo port <invocation>" hint.
    pub invocation: String,
    pub steps: Vec<CommandStep>,
    pub stop_on_failure: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    NothingToDo,
    ToolMissing,
    DependencyUnmet,
    Halted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepStatus {
    Succeeded,
    Failed(i32),
    Declined,
    Cancelled,
    Skipped(SkipReason, String),
}

#[derive(Debug, Clone)]
pub struct StepReport {
    pub name: String,
    pub status: StepStatus,
}

#[derive(Debug, Clone)]
pub struct WorkflowReport {
    pub workflow: String,
    pub steps: Vec<StepReport>,
}

impl WorkflowReport {
    /// Name of the first step that failed.
    pub fn first_failed(&self) -> Option<&str> {
        self.steps.iter().find(|s| matches!(s.status, StepStatus::Failed(_))).map(|s| s.name.as_str())
    }

    pub fn status_of(&self, name: &str) -> Option<&StepStatus> {
        self.steps.iter().find(|s| s.name == name).map(|s| &s.status)
    }

    /// Preserves the child's exit code on failure.
    pub fn exit_code(&self) -> i32 {
        for s in &self.steps {
            match s.status {
                StepStatus::Failed(c) => return if c == 0 { 1 } else { c },
                StepStatus::Cancelled => return crate::exitcode::CANCELLED,
                _ => {}
            }
        }
        0
    }

    /// Truly complete: nothing failed, was declined, cancelled or skipped for cause.
    pub fn complete(&self) -> bool {
        self.steps.iter().all(|s| {
            matches!(
                s.status,
                StepStatus::Succeeded
                    | StepStatus::Skipped(SkipReason::NothingToDo, _)
                    | StepStatus::Skipped(SkipReason::ToolMissing, _)
            )
        })
    }

    pub fn summary(&self) -> String {
        let mut s = format!("{} — summary\n", self.workflow);
        for r in &self.steps {
            let (mark, note) = match &r.status {
                StepStatus::Succeeded => ("✓", String::new()),
                StepStatus::Failed(c) => ("✗", format!("failed (exit {c})")),
                StepStatus::Declined => ("–", "declined by user".into()),
                StepStatus::Cancelled => ("!", "cancelled".into()),
                StepStatus::Skipped(_, why) => ("–", format!("skipped: {why}")),
            };
            if note.is_empty() {
                s.push_str(&format!("  {mark} {}\n", r.name));
            } else {
                s.push_str(&format!("  {mark} {} ({note})\n", r.name));
            }
        }
        s.push_str(if self.complete() {
            "Result: completed.\n"
        } else if self.steps.iter().any(|x| matches!(x.status, StepStatus::Failed(_))) {
            "Result: stopped by failure.\n"
        } else {
            "Result: finished INCOMPLETE — some steps were skipped, declined or cancelled.\n"
        });
        s
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    Success,
    Failed(i32),
    Declined,
    Cancelled,
}

/// Everything the engine needs from the outside world.
pub trait StepRunner {
    fn run_step(&mut self, step: &CommandStep) -> StepOutcome;
    /// Runs a read-only command, returns (exit code, combined output).
    fn capture(&mut self, program: &str, args: &[String]) -> Result<(i32, String), String>;
    fn confirm(&mut self, prompt: &str) -> bool;
    fn show(&mut self, text: &str);
    fn tool_available(&self, program: &str) -> bool;
    fn is_root(&self) -> bool;
}

fn normalize(s: &str) -> String {
    strip_ansi(s)
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn execute(wf: &Workflow, runner: &mut dyn StepRunner) -> Result<WorkflowReport, PortError> {
    if wf.steps.iter().any(|s| s.requires_root) && !runner.is_root() {
        return Err(PortError::RootRequired {
            op: wf.name.clone(),
            invocation: wf.invocation.clone(),
        });
    }
    let mut report = WorkflowReport {
        workflow: wf.name.clone(),
        steps: Vec::new(),
    };
    let mut halted: Option<&'static str> = None;
    let skip = |name: &str, r: SkipReason, why: &str| StepReport {
        name: name.to_string(),
        status: StepStatus::Skipped(r, why.to_string()),
    };
    for step in &wf.steps {
        if let Some(why) = halted {
            report.steps.push(skip(&step.name, SkipReason::Halted, why));
            continue;
        }
        if let Some(dep) = step
            .depends_on
            .iter()
            .find(|d| report.status_of(d) != Some(&StepStatus::Succeeded))
        {
            report
                .steps
                .push(skip(&step.name, SkipReason::DependencyUnmet, &format!("'{dep}' did not succeed")));
            continue;
        }
        if !runner.tool_available(&step.program) {
            if step.optional {
                report
                    .steps
                    .push(skip(&step.name, SkipReason::ToolMissing, &format!("{} is not installed", step.program)));
            } else {
                runner.show(&format!("{}: command not found", step.program));
                report.steps.push(StepReport { name: step.name.clone(), status: StepStatus::Failed(127) });
                if wf.stop_on_failure {
                    halted = Some("an earlier step failed");
                }
            }
            continue;
        }
        if let Some(pre) = &step.precheck {
            match runner.capture(&pre.program, &pre.arguments) {
                Ok((code, out)) => {
                    if pre.show_output {
                        runner.show(out.trim_end());
                    }
                    let norm = normalize(&out);
                    if code == 0 && pre.skip_if_contains.iter().any(|p| norm.contains(&p.to_lowercase())) {
                        report.steps.push(skip(&step.name, SkipReason::NothingToDo, "nothing to do"));
                        continue;
                    }
                    if code != 0 {
                        report.steps.push(StepReport { name: step.name.clone(), status: StepStatus::Failed(code) });
                        if wf.stop_on_failure && !step.optional {
                            halted = Some("an earlier step failed");
                        }
                        continue;
                    }
                }
                Err(e) => {
                    runner.show(&e);
                    report.steps.push(StepReport { name: step.name.clone(), status: StepStatus::Failed(127) });
                    if wf.stop_on_failure && !step.optional {
                        halted = Some("an earlier step failed");
                    }
                    continue;
                }
            }
        }
        if let Some(q) = &step.confirm {
            if !runner.confirm(q) {
                report.steps.push(StepReport { name: step.name.clone(), status: StepStatus::Declined });
                continue;
            }
        }
        let status = match runner.run_step(step) {
            StepOutcome::Success => StepStatus::Succeeded,
            StepOutcome::Failed(c) => StepStatus::Failed(c),
            StepOutcome::Declined => StepStatus::Declined,
            StepOutcome::Cancelled => StepStatus::Cancelled,
        };
        match &status {
            StepStatus::Failed(_) if wf.stop_on_failure && !step.optional => halted = Some("an earlier step failed"),
            StepStatus::Cancelled => halted = Some("the workflow was cancelled"),
            _ => {}
        }
        report.steps.push(StepReport { name: step.name.clone(), status });
    }
    Ok(report)
}
