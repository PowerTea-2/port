//! Golden tests over real Portage/eix output captured with `contrib/capture-fixtures.sh`
//! (tests/fixtures/real/). Each fixture is parsed by the parser that handles its shape; the
//! result is summarised and compared with `<fixture>.golden`. `UPDATE_GOLDEN=1` (re)writes the
//! golden files: review them before committing. No fixture present means nothing to check.
use port_cli::backend::{eix, portageq};
use port_cli::workflow::{autounmask, diagnose, preview};
use std::path::{Path, PathBuf};

const HEADER_KEYS: [&str; 5] = ["# portage:", "# captured:", "# scenario:", "# command:", "# exit:"];

struct Fixture {
    path: PathBuf,
    portage: String,
    body: String,
}

fn load(p: &Path) -> Fixture {
    let text = std::fs::read_to_string(p).unwrap();
    let mut portage = String::new();
    let mut body = Vec::new();
    for l in text.lines() {
        if let Some(v) = l.strip_prefix("# portage:") {
            portage = v.trim().to_string();
        } else if !HEADER_KEYS.iter().any(|k| l.starts_with(k)) {
            body.push(l);
        }
    }
    let mut body = body.join("\n");
    body.push('\n');
    Fixture { path: p.to_path_buf(), portage, body }
}

fn lines(s: &str) -> Vec<String> {
    s.lines().map(String::from).collect()
}

/// A stable, human-readable summary of what the parsers make of a fixture.
fn summarise(name: &str, body: &str) -> String {
    let mut out = Vec::new();
    let ls = lines(body);
    if name.ends_with(".xml") {
        let c = eix::parse_xml(body);
        out.push(format!("eix candidates: {}", c.len()));
        out.extend(c.iter().take(20).map(|c| {
            let best = c.best_version().map(|v| format!("{}::{}", v.id, v.repository)).unwrap_or_default();
            format!("  {}  {}  [{}]", c.atom(), best, c.status())
        }));
    } else if name.starts_with("envvar") {
        let mut m: Vec<(String, String)> = portageq::parse_envvars(body, &[]).into_iter().collect();
        m.sort();
        out.push(format!("variables: {}", m.len()));
        out.extend(m.iter().map(|(k, v)| format!("  {k}={v}")));
    } else if name.starts_with("info") {
        out.push(format!("has Portage line: {}", ls.iter().any(|l| l.starts_with("Portage "))));
    } else if name.starts_with("buildfail") {
        out.push(format!("build failure class: {}", diagnose::classify_build(&ls).name()));
    } else {
        let changes = autounmask::parse(&ls);
        out.push(format!("autounmask changes: {}", changes.len()));
        out.extend(changes.iter().map(|c| format!("  {:?} {}", c.kind, c.entry)));
        match preview::parse(body) {
            Ok(p) => {
                out.push(format!("plan entries: {} (complete: {})", p.entries.len(), p.complete));
                out.extend(p.entries.iter().map(|e| format!("  [{}] {} ({})", e.tag, e.cpv, e.cat_pn)));
            }
            Err(e) => out.push(format!("plan: not parsed ({})", e.reason)),
        }
        for d in diagnose::analyze(&ls, &[]) {
            out.push(format!("diagnosis: {}", d.title));
            out.extend(d.retries.iter().map(|r| format!("  retry: {}", r.label())));
        }
    }
    out.join("\n") + "\n"
}

/// What a fixture's name promises its parser must find.
fn expectations(name: &str, body: &str) {
    let ls = lines(body);
    if name.starts_with("pretend-autounmask") {
        assert!(!autounmask::parse(&ls).is_empty(), "{name}: no autounmask changes parsed");
    }
    if name.starts_with("pretend-blocker") || name.starts_with("pretend-slotconflict") {
        assert!(!diagnose::analyze(&ls, &[]).is_empty(), "{name}: no diagnosis");
    }
    if name.ends_with(".xml") {
        assert!(!eix::parse_xml(body).is_empty(), "{name}: no eix candidates");
    }
    if name.starts_with("envvar") {
        assert!(!portageq::parse_envvars(body, &[]).is_empty(), "{name}: no variables");
    }
}

#[test]
fn real_fixtures_match_their_golden_summaries() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|p| {
        let n = p.file_name().unwrap().to_string_lossy();
        !n.ends_with(".golden") && !n.ends_with(".md") && !n.starts_with('.')
    });
    files.sort();
    let update = std::env::var_os("UPDATE_GOLDEN").is_some();
    for p in files {
        let f = load(&p);
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!f.portage.is_empty(), "{name}: missing '# portage:' header");
        expectations(&name, &f.body);
        let got = summarise(&name, &f.body);
        let golden = f.path.with_file_name(format!("{name}.golden"));
        if update {
            std::fs::write(&golden, &got).unwrap();
            continue;
        }
        match std::fs::read_to_string(&golden) {
            Ok(want) => assert_eq!(got, want, "{name} (Portage {}): summary changed; rerun with UPDATE_GOLDEN=1 if intended", f.portage),
            Err(_) => panic!("{name}: no golden file; run UPDATE_GOLDEN=1 cargo test --features test-shims --test real_fixtures"),
        }
    }
}

#[test]
fn harness_reads_headers_and_summarises() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("pretend-autounmask.txt");
    std::fs::write(&p, "# portage: Portage 3.0.66 (python 3.12)\n# captured: 2026-12-01T00:00Z\n# scenario: x\n# command: emerge -pv a/b\nThe following keyword changes are necessary to proceed:\n# required by a/b (argument)\n=a/b-1 ~amd64\n\n# exit: 1\n").unwrap();
    let f = load(&p);
    assert_eq!(f.portage, "Portage 3.0.66 (python 3.12)");
    assert!(f.body.contains("# required by a/b") && !f.body.contains("# exit"));
    expectations("pretend-autounmask.txt", &f.body);
    assert!(summarise("pretend-autounmask.txt", &f.body).starts_with("autounmask changes: 1\n  Keyword =a/b-1 ~amd64\n"));
}
