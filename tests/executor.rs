mod common;
use common::*;
use port_cli::runner::executor::{Executor, RunOutcome};
use port_cli::runner::pty::run_headless;
use port_cli::runner::permissions::require_root;
use port_cli::ui::{choose_ui_mode, UiMode};

#[test]
fn capture_codes_and_streams() {
    let d = tempfile::tempdir().unwrap();
    write_script(d.path(), "tool", "echo out; echo err >&2; exit 3");
    let r = Executor::with_path(d.path()).capture("tool", &[]).unwrap();
    assert_eq!(r.outcome, RunOutcome::Exited(3));
    assert_eq!(r.stdout.trim(), "out");
    assert_eq!(r.stderr.trim(), "err");
}

#[test]
fn arguments_are_never_shell_interpreted() {
    let d = tempfile::tempdir().unwrap();
    write_script(d.path(), "echoarg", "printf '%s' \"$1\"");
    let nasty = "a b; touch /tmp/pwned-by-port $(id) `id`".to_string();
    let r = Executor::with_path(d.path()).capture("echoarg", std::slice::from_ref(&nasty)).unwrap();
    assert_eq!(r.stdout, nasty);
    assert!(!std::path::Path::new("/tmp/pwned-by-port").exists());
}

#[test]
fn missing_program_is_an_error() {
    let d = tempfile::tempdir().unwrap();
    let e = Executor::with_path(d.path());
    assert!(e.which("nope").is_none());
    assert!(e.capture("nope", &[]).is_err());
}

#[test]
fn inherit_preserves_exit_code() {
    let d = tempfile::tempdir().unwrap();
    write_script(d.path(), "e", "exit 42");
    assert_eq!(Executor::with_path(d.path()).run_inherit("e", &[]).unwrap().code(), 42);
}

#[test]
fn pty_collects_clean_output_and_code() {
    let d = tempfile::tempdir().unwrap();
    write_script(d.path(), "e", "printf '\\033[32m>>> Emerging (1 of 2) a/b-1\\033[0m\\n10%%\\r100%%\\n'; exit 5");
    let r = run_headless(&Executor::with_path(d.path()), "e", &[], &[], None).unwrap();
    assert_eq!(r.code, 5);
    assert!(!r.declined);
    assert_eq!(r.lines[0], ">>> Emerging (1 of 2) a/b-1");
    assert_eq!(r.lines[1], "100%");
}

#[test]
fn pty_detects_declined_confirmation() {
    let d = tempfile::tempdir().unwrap();
    write_script(d.path(), "e", "echo ' '; echo 'Quitting.'; exit 1");
    let r = run_headless(&Executor::with_path(d.path()), "e", &[], &[], None).unwrap();
    assert!(r.declined);
    assert_eq!(r.code, 1);
}

#[test]
fn pty_logs_raw_bytes() {
    let d = tempfile::tempdir().unwrap();
    write_script(d.path(), "e", "printf '\\033[31mred\\033[0m\\n'");
    let mut log = port_cli::runner::logging::SessionLog::create(d.path(), "t", false).unwrap();
    run_headless(&Executor::with_path(d.path()), "e", &[], &[], Some(&mut log)).unwrap();
    assert!(std::fs::read_to_string(log.path()).unwrap().contains("\u{1b}[31mred"));
}

#[test]
fn terminal_fallback_rules() {
    assert_eq!(choose_ui_mode(true, true, false, true), UiMode::Compact);
    assert_eq!(choose_ui_mode(false, true, false, true), UiMode::Plain);
    assert_eq!(choose_ui_mode(true, false, false, true), UiMode::Plain);
    assert_eq!(choose_ui_mode(true, true, true, true), UiMode::Plain);
    assert_eq!(choose_ui_mode(true, true, false, false), UiMode::Plain);
}

#[test]
fn root_checks() {
    assert!(require_root(0, "update", "update").is_ok());
    assert!(require_root(1000, "install", "install vim").unwrap_err().to_string().contains("sudo port install vim"));
}
