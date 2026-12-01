//! Thin wrappers over `portageq` (Portage's supported query interface) and a
//! compiler capability probe. Read-only; never reconstructs make.conf inheritance.
use crate::runner::executor::Executor;

/// `portageq envvar VAR` — the effective value. Errors instead of guessing an empty value.
pub fn envvar(exec: &Executor, var: &str) -> Result<String, String> {
    if exec.which("portageq").is_none() {
        return Err("portageq is not installed (it ships with sys-apps/portage)".into());
    }
    let r = exec
        .capture("portageq", &["envvar".into(), var.into()])
        .map_err(|e| format!("portageq envvar {var}: {e}"))?;
    if !r.outcome.success() {
        let msg = r.stderr.trim();
        return Err(format!(
            "portageq envvar {var} failed (exit {}){}",
            r.outcome.code(),
            if msg.is_empty() { String::new() } else { format!(": {msg}") }
        ));
    }
    Ok(r.stdout.strip_suffix('\n').unwrap_or(&r.stdout).to_string())
}

/// One `portageq envvar -v A B C` call for several variables (output lines `NAME="value"`).
/// Values missing from the output are simply absent from the map.
pub fn envvars(exec: &Executor, names: &[&str]) -> Result<std::collections::HashMap<String, String>, String> {
    if exec.which("portageq").is_none() {
        return Err("portageq is not installed (it ships with sys-apps/portage)".into());
    }
    let mut args = vec!["envvar".to_string(), "-v".to_string()];
    args.extend(names.iter().map(|n| n.to_string()));
    let r = exec.capture("portageq", &args).map_err(|e| format!("portageq envvar: {e}"))?;
    if !r.outcome.success() {
        return Err(format!("portageq envvar failed (exit {})", r.outcome.code()));
    }
    Ok(parse_envvars(&r.stdout, names))
}

/// Undoes the shell quoting Portage applies to a value (`'a'"'"'b'` is `a'b`). A value that is
/// not one well-formed shell word is kept with only its outer quotes removed.
fn unquote(v: &str) -> String {
    match shell_words::split(v) {
        Ok(w) if w.len() == 1 => w.into_iter().next().unwrap_or_default(),
        Ok(w) if w.is_empty() => String::new(),
        _ => v.trim_matches(|c| c == '"' || c == '\'').to_string(),
    }
}

/// Parses `portageq envvar -v` output (`NAME="value"` per line); empty `names` keeps every variable.
pub fn parse_envvars(stdout: &str, names: &[&str]) -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    for l in stdout.lines() {
        if let Some((k, v)) = l.split_once('=') {
            let k = k.trim();
            let ok = !k.is_empty() && k.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            if ok && (names.is_empty() || names.contains(&k)) {
                m.insert(k.to_string(), unquote(v.trim()));
            }
        }
    }
    m
}

pub fn eroot() -> String {
    std::env::var("EROOT")
        .or_else(|_| std::env::var("ROOT"))
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/".into())
}

/// `portageq best_visible EROOT ATOM`: Some(cpv) when a visible ebuild matches; None otherwise.
/// Err when portageq is unavailable (the caller then lets emerge decide).
pub fn best_visible(exec: &Executor, atom: &str) -> Result<Option<String>, String> {
    if exec.which("portageq").is_none() {
        return Err("portageq not installed".into());
    }
    let r = exec
        .capture("portageq", &["best_visible".into(), eroot(), atom.into()])
        .map_err(|e| e.to_string())?;
    let out = r.stdout.trim();
    Ok((r.outcome.success() && !out.is_empty()).then(|| out.to_string()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compiler {
    Gcc,
    Clang,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct Toolchain {
    pub compiler: Compiler,
    pub march_native: bool,
    pub mcpu_native: bool,
}

impl Toolchain {
    pub fn cpu_flag(&self) -> Option<&'static str> {
        if self.march_native {
            Some("-march=native")
        } else if self.mcpu_native {
            Some("-mcpu=native")
        } else {
            None
        }
    }
    pub fn full_lto_flag(&self) -> &'static str {
        if self.compiler == Compiler::Gcc { "-flto=auto" } else { "-flto" }
    }
    pub fn thin_lto_supported(&self) -> bool {
        self.compiler == Compiler::Clang
    }
    pub fn name(&self) -> &'static str {
        match self.compiler {
            Compiler::Gcc => "GCC",
            Compiler::Clang => "Clang",
            Compiler::Unknown => "unknown compiler",
        }
    }
}

/// Probes the compiler Portage would use (CC from portageq, else `cc`). Preprocess-only; builds nothing.
pub fn probe(exec: &Executor) -> Toolchain {
    let cc_line = envvar(exec, "CC").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "cc".into());
    let mut parts = cc_line.split_whitespace().map(String::from);
    let prog = parts.next().unwrap_or_else(|| "cc".into());
    let base: Vec<String> = parts.collect();
    let run = |extra: &[&str]| {
        let mut a = base.clone();
        a.extend(extra.iter().map(|s| s.to_string()));
        exec.capture(&prog, &a)
    };
    let compiler = match run(&["--version"]) {
        Ok(r) if r.outcome.success() => {
            let t = format!("{}{}", r.stdout, r.stderr).to_lowercase();
            if t.contains("clang") {
                Compiler::Clang
            } else if t.contains("gcc") || t.contains("free software foundation") {
                Compiler::Gcc
            } else {
                Compiler::Unknown
            }
        }
        _ => Compiler::Unknown,
    };
    let accepts = |flag: &str| run(&[flag, "-E", "-x", "c", "/dev/null", "-o", "/dev/null"]).map_or(false, |r| r.outcome.success());
    let march_native = compiler != Compiler::Unknown && accepts("-march=native");
    let mcpu_native = compiler != Compiler::Unknown && !march_native && accepts("-mcpu=native");
    Toolchain { compiler, march_native, mcpu_native }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envvar_values_are_shell_unquoted() {
        let out = "MAKEOPTS=-j12\nEMERGE_DEFAULT_OPTS='--with-bdeps=y --usepkg-exclude '\"'\"'media-libs/mesa llvm-core/llvm'\"'\"''\nFEATURES='sandbox userpriv'\nEMPTY=''\n";
        let m = parse_envvars(out, &[]);
        assert_eq!(m["MAKEOPTS"], "-j12");
        assert_eq!(m["EMERGE_DEFAULT_OPTS"], "--with-bdeps=y --usepkg-exclude 'media-libs/mesa llvm-core/llvm'");
        assert_eq!(m["FEATURES"], "sandbox userpriv");
        assert_eq!(m["EMPTY"], "");
    }
}
