//! Every package argument is checked before it reaches emerge, a config file or a path. Portage
//! takes atoms as plain arguments, so a "package" such as `--config-root=/home/u/x` would become an
//! emerge option, and `../../x` a path outside /etc/portage. Only Portage's own name syntax passes.
use crate::errors::PortError;

/// Characters Portage allows in category and package names (PMS 3.1.1/3.1.2).
fn name_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with(['-', '.', '+']) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+_.-".contains(c)) && s != "." && s != ".."
}

/// Repository names (PMS 3.1.5): letters, digits, `_` and `-`, not starting with `-`.
pub fn repo_name_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
}

fn slot_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "+_.-/=*".contains(c)) && !s.starts_with(['-', '.'])
}

fn use_dep_ok(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || "+_@-.,=!?()".contains(c))
}

/// Checks one user-supplied package argument: a plain name (`vim`), an atom
/// (`[op]cat/pn[-ver][:slot][::repo][use]`) or a set (`@world`).
pub fn validate_query(q: &str) -> Result<(), PortError> {
    let bad = |why: &str| Err(PortError::Selection(format!("'{q}' is not a package name or atom: {why}")));
    if q.is_empty() {
        return bad("empty");
    }
    if q.starts_with('-') {
        return bad("it starts with '-' (options are not accepted as packages)");
    }
    if q.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return bad("it contains spaces or control characters");
    }
    if let Some(set) = q.strip_prefix('@') {
        return if name_ok(set) { Ok(()) } else { bad("invalid set name") };
    }
    let op_len = q.find(|c: char| !"=<>~!".contains(c)).unwrap_or(q.len());
    let (op, rest) = q.split_at(op_len);
    if !["", "=", ">=", "<=", "<", ">", "~"].contains(&op) {
        return bad("unknown operator (blockers are not packages)");
    }
    // [use] suffix
    let rest = match rest.find('[') {
        Some(i) => {
            let u = &rest[i..];
            if !u.ends_with(']') || !use_dep_ok(&u[1..u.len() - 1]) {
                return bad("invalid USE dependency");
            }
            &rest[..i]
        }
        None => rest,
    };
    // ::repo
    let rest = match rest.split_once("::") {
        Some((a, repo)) => {
            if !repo_name_ok(repo) {
                return bad("invalid repository name");
            }
            a
        }
        None => rest,
    };
    // :slot
    let rest = match rest.split_once(':') {
        Some((a, slot)) => {
            if !slot_ok(slot) {
                return bad("invalid slot");
            }
            a
        }
        None => rest,
    };
    let rest = if op == "=" { rest.strip_suffix('*').unwrap_or(rest) } else { rest };
    match rest.split_once('/') {
        None if op.is_empty() => {
            if name_ok(rest) {
                Ok(()) // plain name, resolved through eix or the vdb
            } else {
                bad("invalid characters")
            }
        }
        None => bad("a versioned atom needs category/name"),
        Some((cat, pv)) => {
            if !name_ok(cat) || pv.contains('/') {
                return bad("invalid category");
            }
            if op.is_empty() {
                return if name_ok(pv) { Ok(()) } else { bad("invalid package name") };
            }
            match crate::workflow::autounmask::split_pv(pv) {
                Some((n, _)) if name_ok(n) => Ok(()),
                _ => bad("an operator needs a version (=cat/pkg-1.0)"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_portage_syntax() {
        for ok in [
            "vim", "app-editors/vim", "=app-editors/vim-9.1.0", ">=dev-libs/foo-1.2_rc3-r1", "~x/y-1", "=x/y-1*", "app-editors/vim:0",
            "=sys-apps/which-2.23:0::gentoo", "dev-qt/qtbase:6/6.7", "dev-libs/openssl:0=", "media-libs/mesa[vulkan,-llvm]", "@world", "@preserved-rebuild",
            "dev-cpp/gtest", "x11-libs/gtk+", "net-misc/curl::guru", "gui-wm/hyprland-9999",
        ] {
            assert!(validate_query(ok).is_ok(), "{ok}: {:?}", validate_query(ok));
        }
    }

    #[test]
    fn refuses_options_paths_and_junk() {
        for bad in [
            "--config-root=/home/u/evil", "-p", "--root=/x/y", "../../../../tmp/evil", "../x", "a/../b", "./x", "x/y/z", "a b", "x/y\n", "",
            "!x/y", "!!x/y", "=x/y", ">=x", "x/y::-repo", "x/y::re po", "x/y[a b]", "@-x", "@../x", "x/y:", ".hidden/pkg", "cat/-pkg",
        ] {
            assert!(validate_query(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn repo_names() {
        assert!(repo_name_ok("guru") && repo_name_ok("steam-overlay") && repo_name_ok("my_repo2"));
        assert!(!repo_name_ok("--sync") && !repo_name_ok("a/b") && !repo_name_ok("") && !repo_name_ok("a b"));
    }
}
