//! The ebuild must build offline: its CRATES equal Cargo.lock, and its version is Cargo.toml's.
//! Fix a failure with `contrib/update-crates.sh` (and `git mv` the ebuild after a version bump).
use std::collections::BTreeSet;

fn lock_crates() -> BTreeSet<String> {
    let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.lock")).unwrap();
    let mut out = BTreeSet::new();
    for pkg in lock.split("[[package]]").skip(1) {
        let field = |k: &str| pkg.lines().find_map(|l| l.strip_prefix(&format!("{k} = \""))?.strip_suffix('"').map(String::from));
        if field("source").is_some_and(|s| s.starts_with("registry+")) {
            out.insert(format!("{}-{}", field("name").unwrap(), field("version").unwrap()));
        }
    }
    out
}

#[test]
fn ebuild_crates_match_cargo_lock_and_version_matches() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/packaging/overlay/app-admin/port");
    let want = format!("port-{}.ebuild", env!("CARGO_PKG_VERSION"));
    let ebuilds: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".ebuild")).collect();
    assert_eq!(ebuilds, vec![want.clone()], "one ebuild, named after the Cargo.toml version");
    let text = std::fs::read_to_string(format!("{dir}/{want}")).unwrap();
    let block = text.split("CRATES=\"").nth(1).unwrap().split("\n\"").next().unwrap();
    let listed: BTreeSet<String> = block.split_whitespace().map(String::from).collect();
    let lock = lock_crates();
    let missing: Vec<_> = lock.difference(&listed).collect();
    let extra: Vec<_> = listed.difference(&lock).collect();
    assert!(missing.is_empty() && extra.is_empty(), "run contrib/update-crates.sh\nmissing: {missing:?}\nextra: {extra:?}");
}
