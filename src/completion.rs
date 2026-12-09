//! Shell completion: clap's generated script plus package names. The names come from a hidden
//! `port __packages [--installed] [PREFIX]`, read from the repositories and the vdb (no eix, no root).
use crate::config::Config;
use std::collections::BTreeSet;
use std::path::Path;

/// Subcommands whose positional arguments are installed packages.
const INSTALLED: &[&str] = &["remove", "rebuild", "why", "rollback"];
/// Subcommands whose positional arguments are any package.
const ANY: &[&str] = &["install", "emerge", "fetch", "info", "use"];

/// `cat/pkg` directories under one repository (categories have a `-` in their name, or are `virtual`).
fn tree_packages(repo: &Path, out: &mut BTreeSet<String>) {
    for c in std::fs::read_dir(repo).into_iter().flatten().flatten() {
        let cat = c.file_name().to_string_lossy().into_owned();
        if !(cat.contains('-') || cat == "virtual") || !c.path().is_dir() {
            continue;
        }
        for p in std::fs::read_dir(c.path()).into_iter().flatten().flatten() {
            if p.path().is_dir() {
                out.insert(format!("{cat}/{}", p.file_name().to_string_lossy()));
            }
        }
    }
}

/// Completion candidates for `prefix`: bare names and `cat/pkg` that start with it.
pub fn package_names(cfg: &Config, installed_only: bool, prefix: &str) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let bare = !prefix.contains('/');
    let mut add = |cp: &str| {
        if cp.starts_with(prefix) {
            out.insert(cp.to_string());
        }
        if let Some((_, name)) = cp.split_once('/').filter(|(_, n)| bare && n.starts_with(prefix)) {
            out.insert(name.to_string());
        }
    };
    for p in crate::backend::vdb::scan_names(&cfg.paths.vdb) {
        add(&p.atom());
    }
    if installed_only {
        return out.into_iter().collect();
    }
    // port's index lists every package in one read; read-only here (never rebuilt on <Tab>)
    if let Some(l) = cfg.paths.index.as_ref().and_then(|p| crate::index::Loaded::open(p)) {
        l.names().for_each(&mut add);
    } else {
        let mut all = BTreeSet::new();
        let portage = cfg.paths.etc_dir.join("portage");
        for r in crate::backend::repos::load(Path::new(crate::backend::repos::DEFAULTS), &portage) {
            if let Some(loc) = r.location {
                tree_packages(&loc, &mut all);
            }
        }
        all.iter().for_each(|cp| add(cp));
    }
    out.into_iter().collect()
}

fn words(list: &[&str]) -> String {
    list.join(" ")
}

/// Shell code appended to clap's script so package arguments complete to package names.
pub fn package_glue(shell: clap_complete::Shell, bin: &str) -> String {
    use clap_complete::Shell::*;
    let installed = words(INSTALLED);
    let any = words(ANY);
    match shell {
        Bash => format!(
            r#"
# package names for package arguments (port __packages reads the repositories and the vdb)
_{bin}_packages() {{
    local cur=${{COMP_WORDS[COMP_CWORD]}} sub= i
    for ((i = 1; i < COMP_CWORD; i++)); do
        case ${{COMP_WORDS[i]}} in
            --config) ((i++)) ;;
            -*) ;;
            *) sub=${{COMP_WORDS[i]}}; break ;;
        esac
    done
    if [[ -n $sub && $cur != -* ]]; then
        local flag=
        case " {installed} " in *" $sub "*) flag=--installed ;; esac
        case " {installed} {any} " in *" $sub "*)
            COMPREPLY=( $(compgen -W "$({bin} __packages $flag -- "$cur" 2>/dev/null)" -- "$cur") )
            return 0 ;;
        esac
    fi
    _{bin} "$@"
}}
complete -F _{bin}_packages -o bashdefault -o default {bin}
"#
        ),
        Zsh => format!(
            r#"
# package names for package arguments (port __packages reads the repositories and the vdb)
_{bin}_packages() {{
    local -a pkgs flag
    [[ $curcontext == *-command-({ialt}):* ]] && flag=(--installed)
    pkgs=(${{(f)"$({bin} __packages $flag -- "$PREFIX" 2>/dev/null)"}})
    compadd -a pkgs
}}
"#,
            ialt = INSTALLED.join("|")
        ),
        Fish => format!(
            "\n# package names for package arguments (port __packages reads the repositories and the vdb)\n\
             complete -c {bin} -n '__fish_seen_subcommand_from {installed}' -f -a '({bin} __packages --installed -- (commandline -ct) 2>/dev/null)'\n\
             complete -c {bin} -n '__fish_seen_subcommand_from {any}' -f -a '({bin} __packages -- (commandline -ct) 2>/dev/null)'\n"
        ),
        _ => String::new(),
    }
}

/// clap's script for `shell` with package-name completion added (bash, zsh, fish).
pub fn script(shell: clap_complete::Shell, mut cmd: clap::Command, bin: &str) -> String {
    let mut buf = Vec::new();
    clap_complete::generate(shell, &mut cmd, bin, &mut buf);
    let mut s = String::from_utf8_lossy(&buf).into_owned();
    if shell == clap_complete::Shell::Zsh {
        // package positionals call the helper instead of file completion; the helper must exist before
        // compdef runs the main function, so it goes in front of it
        s = s
            .lines()
            .map(|l| {
                let pkg = l.starts_with("'*::packages") || l.starts_with("':package") || l.starts_with("'::packages");
                if pkg && l.ends_with(":_default' \\") { l.replace(":_default' \\", &format!(":_{bin}_packages' \\")) } else { l.to_string() }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let glue = package_glue(shell, bin);
        return match s.find(&format!("\n_{bin}() {{")) {
            Some(at) => format!("{}{glue}{}", &s[..at + 1], &s[at + 1..]),
            None => s + &glue,
        };
    }
    s + &package_glue(shell, bin)
}
