mod common;
use common::*;
use port_cli::errors::PortError;
use port_cli::resolver::eix::EixSource;
use port_cli::resolver::selection::Prompter;
use port_cli::resolver::{resolve_all, resolve_query, Resolution, ResolverOptions};
use port_cli::runner::executor::Executor;
use std::collections::VecDeque;

struct Script {
    answers: VecDeque<String>,
    said: Vec<String>,
}
impl Script {
    fn new(a: &[&str]) -> Self {
        Self { answers: a.iter().map(|s| s.to_string()).collect(), said: vec![] }
    }
}
impl Prompter for Script {
    fn ask(&mut self, _: &str) -> std::io::Result<Option<String>> {
        Ok(self.answers.pop_front())
    }
    fn say(&mut self, t: &str) {
        self.said.push(t.into());
    }
}

fn opts() -> ResolverOptions {
    ResolverOptions { fuzzy: true, distance: 2, auto_select_exact: true }
}

#[test]
fn exact_atoms_need_no_eix() {
    let empty = tempfile::tempdir().unwrap();
    let exec = Executor::with_path(empty.path());
    let src = EixSource { exec: &exec };
    let mut p = Script::new(&[]);
    let q = vec!["app-editors/neovim".to_string(), "=dev-libs/foo-1.0".into(), "@world".into()];
    let atoms = resolve_all(&src, &[], &q, &opts(), &mut p).unwrap();
    assert_eq!(atoms, q);
}

#[test]
fn missing_eix_is_reported_not_faked() {
    let empty = tempfile::tempdir().unwrap();
    let exec = Executor::with_path(empty.path());
    let src = EixSource { exec: &exec };
    let err = resolve_query(&src, &[], "nvim", &opts()).unwrap_err();
    match err {
        PortError::ToolMissing { tool, package, .. } => {
            assert_eq!(tool, "eix");
            assert_eq!(package, "app-portage/eix");
        }
        e => panic!("{e}"),
    }
}

#[test]
fn nvim_is_ambiguous_and_never_silently_chosen() {
    let d = tempfile::tempdir().unwrap();
    fake_eix(d.path());
    let exec = Executor::with_path(d.path());
    let src = EixSource { exec: &exec };
    match resolve_query(&src, &[], "nvim", &opts()).unwrap() {
        Resolution::Ambiguous(r) => {
            let names: Vec<_> = r.iter().map(|x| x.candidate.atom()).collect();
            assert!(names.contains(&"app-editors/neovim".to_string()));
            assert!(names.contains(&"app-editors/vim".to_string()));
            assert!(!names.contains(&"www-client/firefox".to_string()));
        }
        r => panic!("{r:?}"),
    }
}

#[test]
fn numbered_multi_selection() {
    let d = tempfile::tempdir().unwrap();
    fake_eix(d.path());
    let exec = Executor::with_path(d.path());
    let src = EixSource { exec: &exec };
    let mut p = Script::new(&["1,2"]);
    let atoms = resolve_all(&src, &[], &["nvim".to_string()], &opts(), &mut p).unwrap();
    assert_eq!(atoms.len(), 2);
    assert!(p.said[0].contains("PORT / PACKAGE RESOLVER"));
    assert!(p.said[0].contains("Installed: No"));
}

#[test]
fn invalid_then_valid_selection_and_cancel() {
    let d = tempfile::tempdir().unwrap();
    fake_eix(d.path());
    let exec = Executor::with_path(d.path());
    let src = EixSource { exec: &exec };
    let mut p = Script::new(&["9", "x", "2"]);
    assert_eq!(resolve_all(&src, &[], &["nvim".to_string()], &opts(), &mut p).unwrap().len(), 1);
    let mut p = Script::new(&["q"]);
    assert!(matches!(resolve_all(&src, &[], &["nvim".to_string()], &opts(), &mut p), Err(PortError::Cancelled)));
}

#[test]
fn refine_query() {
    let d = tempfile::tempdir().unwrap();
    fake_eix(d.path());
    let exec = Executor::with_path(d.path());
    let src = EixSource { exec: &exec };
    let mut p = Script::new(&["r", "firefox"]);
    let atoms = resolve_all(&src, &[], &["nvim".to_string()], &opts(), &mut p).unwrap();
    assert_eq!(atoms, vec!["www-client/firefox"]);
}

#[test]
fn unique_exact_resolves_without_prompt() {
    let d = tempfile::tempdir().unwrap();
    fake_eix(d.path());
    let exec = Executor::with_path(d.path());
    let src = EixSource { exec: &exec };
    let mut p = Script::new(&[]);
    let atoms = resolve_all(&src, &[], &["firefox".to_string()], &opts(), &mut p).unwrap();
    assert_eq!(atoms, vec!["www-client/firefox"]);
}

#[test]
fn no_match_never_guesses() {
    let d = tempfile::tempdir().unwrap();
    fake_eix(d.path());
    let exec = Executor::with_path(d.path());
    let src = EixSource { exec: &exec };
    let mut p = Script::new(&[]);
    let r = resolve_all(&src, &[], &["qqqqqqqq".to_string()], &opts(), &mut p);
    assert!(matches!(r, Err(PortError::NoMatch(_))));
}

#[test]
fn eix_called_with_xml_and_no_shell() {
    let d = tempfile::tempdir().unwrap();
    fake_eix(d.path());
    let exec = Executor::with_path(d.path());
    let src = EixSource { exec: &exec };
    let _ = resolve_query(&src, &[], "gtk+", &opts());
    let args = std::fs::read_to_string(d.path().join("eix.args")).unwrap();
    assert!(args.contains("--xml"));
    assert!(args.contains("-f -s"));
    assert!(args.contains("gtk\\+"));
}

#[test]
fn eix_database_error_is_surfaced() {
    let d = tempfile::tempdir().unwrap();
    write_script(d.path(), "eix", "echo \"Can't open the database file\" >&2; exit 3");
    let exec = Executor::with_path(d.path());
    let src = EixSource { exec: &exec };
    assert!(matches!(resolve_query(&src, &[], "vim", &opts()), Err(PortError::Eix(_))));
}
