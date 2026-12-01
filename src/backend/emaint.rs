/// Preferred synchronisation command for the installed Portage.
/// `emaint sync -a` syncs every configured repository (any sync-type);
/// `emerge --sync` is the equivalent on very old installations.
pub fn sync_command(has_emaint: bool) -> (String, Vec<String>) {
    if has_emaint {
        ("emaint".into(), vec!["sync".into(), "-a".into()])
    } else {
        ("emerge".into(), vec!["--sync".into()])
    }
}

/// `Action: sync for repo: X, returned code = N` lines → one line of synced repositories and one
/// line per failed repository.
pub fn summarize_sync(lines: &[String]) -> Vec<String> {
    let mut ok = Vec::new();
    let mut failed = Vec::new();
    for l in lines {
        let Some(rest) = l.trim().strip_prefix("Action: sync for repo: ") else { continue };
        let Some((repo, code)) = rest.split_once(", returned code = ") else { continue };
        if code.trim() == "0" {
            ok.push(repo.trim().to_string());
        } else {
            failed.push(format!("{} (exit {})", repo.trim(), code.trim()));
        }
    }
    let mut out = Vec::new();
    if !ok.is_empty() {
        out.push(format!("synced: {}", ok.join(", ")));
    }
    for f in failed {
        out.push(format!("FAILED to sync: {f} (details in the session log)"));
    }
    out
}

pub fn check_all() -> Vec<String> {
    vec!["--check".into(), "all".into()]
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn sync_summary_lists_repos_and_failures() {
        let l: Vec<String> = ["Action: sync for repo: gentoo, returned code = 0", "noise", "Action: sync for repo: guru, returned code = 1", "Action: sync for repo: steam-overlay, returned code = 0"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(summarize_sync(&l), ["synced: gentoo, steam-overlay", "FAILED to sync: guru (exit 1) (details in the session log)"]);
    }
}
