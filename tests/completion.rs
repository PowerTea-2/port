//! Package-name completion: candidates from a fixture tree and vdb; the glue in each shell's script.
use port_cli::completion::{package_names, script};
use port_cli::config::Config;

#[test]
fn names_from_repositories_and_vdb() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    for p in ["repo/app-editors/vim", "repo/app-editors/neovim", "repo/virtual/editor", "repo/www-client/firefox", "repo/profiles/x", "repo/metadata/md5-cache", "vdb/app-misc/gone-1"] {
        std::fs::create_dir_all(r.join(p)).unwrap();
    }
    std::fs::create_dir_all(r.join("etc/portage")).unwrap();
    std::fs::write(r.join("etc/portage/repos.conf"), format!("[gentoo]\nlocation = {}/repo\n", r.display())).unwrap();
    let mut cfg = Config::default();
    cfg.paths.vdb = r.join("vdb");
    cfg.paths.etc_dir = r.join("etc");
    assert_eq!(package_names(&cfg, false, "vi"), ["vim", "virtual/editor"]);
    assert_eq!(package_names(&cfg, false, "app-e"), ["app-editors/neovim", "app-editors/vim"]);
    assert_eq!(package_names(&cfg, false, "go"), ["gone"], "installed from a repository that is gone");
    assert_eq!(package_names(&cfg, true, ""), ["app-misc/gone", "gone"]);
    assert!(package_names(&cfg, false, "md5").is_empty() && package_names(&cfg, false, "x").is_empty(), "no non-category dirs");
}

#[test]
fn scripts_carry_the_package_glue() {
    use clap_complete::Shell::*;
    let cmd = || port_cli::entry::command();
    let b = script(Bash, cmd(), "port");
    assert!(b.contains("_port_packages()") && b.trim_end().ends_with("complete -F _port_packages -o bashdefault -o default port"), "ours is the last complete line");
    let z = script(Zsh, cmd(), "port");
    assert!(z.starts_with("#compdef port"));
    assert!(z.find("_port_packages() {").unwrap() < z.find("\n_port() {").unwrap(), "helper defined before the main function");
    assert!(z.contains(":_port_packages' \\") && !z.contains("packages -- Packages (names or atoms):_default"));
    let f = script(Fish, cmd(), "port");
    assert!(f.contains("__fish_seen_subcommand_from remove rebuild why rollback' -f -a '(port __packages --installed"));
}
