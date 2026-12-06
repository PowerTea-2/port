//! `port verify`: compares Portage's own install record (/var/db/pkg/<cat>/<pf>/) with the
//! rebuild journal. Read-only.
use super::journal::Record;
use crate::runner::logging::civil_from_epoch;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct Entry {
    pub exists: bool,
    pub build_time: Option<u64>,
    pub flags: BTreeMap<String, String>,
}

pub fn read_entry(dir: &Path) -> Entry {
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok().map(|t| t.trim().to_string());
    let mut e = Entry { exists: dir.is_dir(), build_time: read("BUILD_TIME").and_then(|t| t.parse().ok()), ..Default::default() };
    for v in crate::backend::vdb::RECORDED_VARS {
        if let Some((_, t)) = crate::backend::vdb::recorded_flag(dir, v) {
            e.flags.insert(v.to_string(), t);
        }
    }
    e
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Check {
    pub ok: bool,
    pub label: String,
    pub detail: String,
    /// Cannot be verified from Portage's install record; shown but never fails the result.
    pub info: bool,
}

pub fn utc(t: u64) -> String {
    let (y, mo, d, h, mi, s) = civil_from_epoch(t);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC")
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn add(c: &mut Vec<Check>, ok: bool, label: &str, detail: String) {
    c.push(Check { ok, label: label.into(), detail, info: false });
}

pub fn verify(rec: &Record, installed_versions: &[String], e: &Entry) -> Vec<Check> {
    let mut c = Vec::new();
    add(&mut c, rec.state == "success", "Portage reported success", format!("journal state: {}, exit {}", rec.state, rec.exit));
    let same = installed_versions.contains(&rec.installed_version);
    add(&mut c, 
        same && installed_versions.len() == 1,
        "same version still installed (not upgraded)",
        format!("installed: {}; rebuilt: {}", if installed_versions.is_empty() { "(none)".into() } else { installed_versions.join(", ") }, rec.installed_version),
    );
    add(&mut c, e.exists, "install record found", "/var/db/pkg entry".into());
    match e.build_time {
        Some(t) => add(&mut c, 
            t >= rec.start,
            "installed build is newer than the rebuild start",
            format!("BUILD_TIME {} vs rebuild start {}", utc(t), utc(rec.start)),
        ),
        None => add(&mut c, false, "installed build is newer than the rebuild start", "BUILD_TIME missing".into()),
    }
    for o in &rec.overrides {
        let got = e.flags.get(&o.var).map(|s| norm(s));
        if got.is_none() && matches!(o.var.as_str(), "FFLAGS" | "FCFLAGS" | "RUSTFLAGS") {
            // Portage's install record only stores CFLAGS, CXXFLAGS and LDFLAGS.
            c.push(Check {
                ok: true,
                label: format!("{} not recorded by Portage (cannot be verified)", o.var),
                detail: "Portage does not store this variable in the install record".into(),
                info: true,
            });
            continue;
        }
        let want = if !o.effective.is_empty() { norm(&o.effective) } else { norm(&o.value) };
        let ok = match (&got, o.mode.as_str(), o.effective.is_empty()) {
            (Some(g), _, false) => *g == want,
            (Some(g), "replace", true) => *g == want,
            (Some(g), _, true) => g.ends_with(&want),
            (None, _, _) => false,
        };
        add(&mut c, 
            ok,
            &format!("{} recorded by Portage matches the request", o.var),
            format!("[{}] wanted: {}\n          recorded: {}", o.mode, want, got.unwrap_or_else(|| "(not recorded)".into())),
        );
    }
    c
}

pub fn all_ok(c: &[Check]) -> bool {
    c.iter().all(|x| x.ok || x.info)
}

pub fn render(rec: &Record, checks: &[Check]) -> String {
    let mut s = format!("Verify {}\n  last rebuild: {}  ({})\n\n", rec.atom, utc(rec.start), rec.state.to_uppercase());
    for c in checks {
        let mark = if c.info { "·" } else if c.ok { "✓" } else { "✗" };
        s.push_str(&format!("  {mark} {}\n      {}\n", c.label, c.detail));
    }
    s.push_str(if all_ok(checks) {
        "\nResult: the installed package was rebuilt by that run, with the requested flags.\n"
    } else {
        "\nResult: NOT confirmed — see the ✗ lines. (Portage records the flags it was given; ebuilds may still filter or override some at compile time. Check the build log for the actual compiler lines.)\n"
    });
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::journal::OverrideRec;

    fn rec() -> Record {
        Record {
            id: "1".into(),
            state: "success".into(),
            requested: "a".into(),
            installed_version: "1.0".into(),
            slot: "0".into(),
            atom: "=a/b-1.0:0".into(),
            start: 1000,
            end: 1100,
            exit: 0,
            log: String::new(),
            overrides: vec![OverrideRec { var: "CFLAGS".into(), mode: "append".into(), value: "-flto".into(), effective: "-O2 -flto".into() }],
            recorded: vec![],
        }
    }
    fn entry(bt: u64, cflags: &str) -> Entry {
        Entry { exists: true, build_time: Some(bt), flags: [("CFLAGS".to_string(), cflags.to_string())].into() }
    }

    #[test]
    fn passes_when_everything_matches() {
        let c = verify(&rec(), &["1.0".into()], &entry(1090, "-O2  -flto"));
        assert!(all_ok(&c), "{c:?}");
        assert!(render(&rec(), &c).contains("rebuilt by that run"));
    }

    #[test]
    fn detects_stale_build_flags_and_upgrade() {
        assert!(!all_ok(&verify(&rec(), &["1.0".into()], &entry(900, "-O2 -flto"))));
        assert!(!all_ok(&verify(&rec(), &["1.0".into()], &entry(1090, "-O2"))));
        assert!(!all_ok(&verify(&rec(), &["1.1".into()], &entry(1090, "-O2 -flto"))));
        assert!(!all_ok(&verify(&rec(), &["1.0".into(), "1.1".into()], &entry(1090, "-O2 -flto"))));
        let mut r = rec();
        r.state = "failed".into();
        assert!(!all_ok(&verify(&r, &["1.0".into()], &entry(1090, "-O2 -flto"))));
    }

    #[test]
    fn unrecordable_fortran_flags_do_not_fail() {
        let mut r = rec();
        for v in ["FFLAGS", "FCFLAGS"] {
            r.overrides.push(OverrideRec { var: v.into(), mode: "append".into(), value: "-O3".into(), effective: "-O2 -O3".into() });
        }
        let c = verify(&r, &["1.0".into()], &entry(1090, "-O2 -flto"));
        assert!(all_ok(&c), "{c:?}");
        assert_eq!(c.iter().filter(|x| x.info).count(), 2);
        assert!(render(&r, &c).contains("·"));
        // but a missing CFLAGS record still fails
        let mut e = entry(1090, "x");
        e.flags.clear();
        assert!(!all_ok(&verify(&rec(), &["1.0".into()], &e)));
    }

    #[test]
    fn reads_vdb_entry() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("BUILD_TIME"), "1234\n").unwrap();
        std::fs::write(d.path().join("CFLAGS"), "-O3 -pipe\n").unwrap();
        let e = read_entry(d.path());
        assert_eq!(e.build_time, Some(1234));
        assert_eq!(e.flags["CFLAGS"], "-O3 -pipe");
        assert!(!read_entry(&d.path().join("nope")).exists);
    }
}
