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

pub fn check_all() -> Vec<String> {
    vec!["--check".into(), "all".into()]
}
