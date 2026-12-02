//! `port rebuild`: rebuild an installed package with temporary build-environment overrides.
//! Portage does the build; overrides live only in the emerge child's environment.
use super::{CommandStep, RunMode, Workflow};
use crate::backend::portageq::Toolchain;
use crate::backend::vdb::{split_pf, InstalledPkg};
use crate::config::Config;
use crate::errors::PortError;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Var {
    Cflags,
    Cxxflags,
    Ldflags,
    Fflags,
    Fcflags,
    /// Only affects Rust packages (cargo.eclass reads it from the environment). Portage does not
    /// store it in the install record, so `port verify` can show it was requested but not confirm it.
    Rustflags,
}

impl Var {
    pub const ALL: [Var; 6] = [Var::Cflags, Var::Cxxflags, Var::Ldflags, Var::Fflags, Var::Fcflags, Var::Rustflags];
    pub fn name(self) -> &'static str {
        match self {
            Var::Cflags => "CFLAGS",
            Var::Cxxflags => "CXXFLAGS",
            Var::Ldflags => "LDFLAGS",
            Var::Fflags => "FFLAGS",
            Var::Fcflags => "FCFLAGS",
            Var::Rustflags => "RUSTFLAGS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Replace,
    Append,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Replace => "replace",
            Mode::Append => "append",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    pub var: Var,
    pub mode: Mode,
    pub value: String,
}

/// Flags must be non-empty, free of control characters, and start with '-'.
pub fn validate_flags(var: Var, v: &str) -> Result<String, PortError> {
    let t = v.trim();
    let bad = |m: &str| PortError::Config(format!("invalid value for {}: {m}", var.name()));
    if t.is_empty() {
        return Err(bad("empty"));
    }
    if t.chars().any(|c| c.is_control()) {
        return Err(bad("contains control characters or newlines"));
    }
    if !t.starts_with('-') {
        return Err(bad(&format!("'{t}' does not look like compiler flags (expected a leading '-')")));
    }
    Ok(t.to_string())
}

// ---------- installed target selection ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub cat_pn: String,
    pub version: String,
    pub slot: String,
    pub repo: String,
}

impl Target {
    pub fn from_installed(p: &InstalledPkg) -> Self {
        Self { cat_pn: p.atom(), version: p.version.clone(), slot: p.slot.clone(), repo: p.repo.clone() }
    }
    /// Exact installed instance: =cat/pn-ver:slot::repo
    pub fn atom(&self) -> String {
        let mut a = format!("={}-{}", self.cat_pn, self.version);
        if !self.slot.is_empty() {
            a.push(':');
            a.push_str(&self.slot);
        }
        if !self.repo.is_empty() {
            a.push_str("::");
            a.push_str(&self.repo);
        }
        a
    }
    /// --reinstall-atoms only accepts cat/pn or cat/pn:slot (no version, no ::repo).
    pub fn reinstall_atom(&self) -> String {
        if self.slot.is_empty() {
            self.cat_pn.clone()
        } else {
            format!("{}:{}", self.cat_pn, self.slot)
        }
    }
    /// Same exact version, progressively less qualified: full, without ::repo, without :slot.
    pub fn atom_candidates(&self) -> Vec<Target> {
        let mut v = vec![self.clone()];
        if !self.repo.is_empty() {
            v.push(Target { repo: String::new(), ..self.clone() });
        }
        if !self.slot.is_empty() {
            v.push(Target { repo: String::new(), slot: String::new(), ..self.clone() });
        }
        v
    }
    pub fn cpv(&self) -> String {
        format!("{}-{}", self.cat_pn, self.version)
    }
    pub fn label(&self) -> String {
        format!(
            "{}-{}  slot {}  repo {}",
            self.cat_pn,
            self.version,
            if self.slot.is_empty() { "?" } else { &self.slot },
            if self.repo.is_empty() { "?" } else { &self.repo }
        )
    }
}

/// What a query asks for: category/name plus optional exact version and slot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    pub cat_pn: String,
    pub version: Option<String>,
    pub slot: Option<String>,
}

pub fn parse_query(q: &str) -> Query {
    let had_eq = q.starts_with('=') || q.starts_with('~');
    let mut s = q.trim_start_matches(|c: char| "=<>~!".contains(c));
    if let Some(i) = s.find('[') {
        s = &s[..i];
    }
    let s = s.split("::").next().unwrap_or(s);
    let (main, slot) = match s.split_once(':') {
        Some((m, sl)) => (m, Some(sl.split('/').next().unwrap_or(sl).to_string()).filter(|x| !x.is_empty() && x != "*")),
        None => (s, None),
    };
    if had_eq {
        if let Some((cat, pf)) = main.split_once('/') {
            if let Some((pn, ver)) = split_pf(pf) {
                return Query { cat_pn: format!("{cat}/{pn}"), version: Some(ver), slot };
            }
        }
    }
    Query { cat_pn: main.to_string(), version: None, slot }
}

pub fn matching_instances(installed: &[InstalledPkg], q: &Query) -> Vec<Target> {
    installed
        .iter()
        .filter(|p| p.atom() == q.cat_pn)
        .filter(|p| q.version.as_ref().map_or(true, |v| &p.version == v))
        .filter(|p| q.slot.as_ref().map_or(true, |s| &p.slot == s))
        .map(Target::from_installed)
        .collect()
}

// ---------- effective environment ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    pub var: Var,
    pub mode: Mode,
    pub given: String,
    pub original: Option<String>,
    pub value: String,
}

/// Replace needs no lookup. Append needs the real effective value; failure is an error,
/// never an append to an empty string.
pub fn compute_effective(
    overrides: &[Override],
    lookup: &dyn Fn(Var) -> Result<String, String>,
) -> Result<Vec<Effective>, PortError> {
    let mut out = Vec::new();
    for o in overrides {
        match o.mode {
            Mode::Replace => out.push(Effective { var: o.var, mode: o.mode, given: o.value.clone(), original: None, value: o.value.clone() }),
            Mode::Append => {
                // an unset RUSTFLAGS is simply empty; for the C-family variables a failed lookup is an error
                let looked = lookup(o.var).or_else(|e| if o.var == Var::Rustflags { Ok(String::new()) } else { Err(e) });
                let orig = looked.map_err(|e| {
                    PortError::Precondition(format!(
                        "cannot append to {}: {e}. Use --{} to replace the value instead.",
                        o.var.name(),
                        o.var.name().to_lowercase()
                    ))
                })?;
                let value = if orig.trim().is_empty() { o.value.clone() } else { format!("{} {}", orig.trim_end(), o.value) };
                out.push(Effective { var: o.var, mode: o.mode, given: o.value.clone(), original: Some(orig), value });
            }
        }
    }
    Ok(out)
}

/// Examples for the wizard's "extra flags" step: (flags, what they do and the catch).
pub const EXTRA_EXAMPLES: [(&str, &str); 6] = [
    ("-g", "debug symbols for gdb/backtraces; same speed, bigger files"),
    ("-fno-omit-frame-pointer", "reliable stack traces and profiling (perf); tiny slowdown"),
    ("-fno-plt", "calls shared-library functions without the PLT; small speedup on some builds"),
    ("-fno-semantic-interposition", "faster shared libraries (GCC); safe unless something interposes symbols"),
    ("-fstack-protector-strong", "hardening against stack overflows; small cost, often already on"),
    ("-D_FORTIFY_SOURCE=3", "hardening of string/memory calls; needs -O1 or higher, toolchain may already set it"),
];

/// Plain-language notes on a final flag value: which duplicate flag wins, and risky choices.
pub fn flag_notes(value: &str) -> Vec<String> {
    let toks: Vec<&str> = value.split_whitespace().collect();
    let mut notes = Vec::new();
    let olevels: Vec<&str> = toks.iter().copied().filter(|t| matches!(*t, "-O0" | "-O1" | "-O2" | "-O3" | "-Os" | "-Oz" | "-Og" | "-Ofast" | "-O")).collect();
    if olevels.len() > 1 {
        notes.push(format!("several optimization levels ({}): the LAST one wins, here {}", olevels.join(" "), olevels[olevels.len() - 1]));
    }
    let arches: Vec<&str> = toks.iter().copied().filter(|t| t.starts_with("-march=")).collect();
    if arches.len() > 1 {
        notes.push(format!("several -march values ({}): the LAST one wins, here {}", arches.join(" "), arches[arches.len() - 1]));
    }
    if toks.contains(&"-Ofast") || toks.contains(&"-ffast-math") {
        notes.push("-Ofast/-ffast-math break strict floating-point rules; many ebuilds filter them out, and some programs misbehave with them".into());
    }
    if arches.iter().any(|a| *a == "-march=native") {
        notes.push("-march=native is tuned to THIS CPU: binaries may not run on other machines (matters for binary packages and distcc)".into());
    }
    notes
}

/// Rust/Go packages compile their own code without CFLAGS: say so when the package inherits their eclass.
pub fn ecosystem_note(inherited: &str) -> Option<String> {
    let has = |e: &str| inherited.split_whitespace().any(|x| x == e);
    if has("cargo") {
        Some("this package builds Rust code (cargo): CFLAGS/CXXFLAGS/LDFLAGS reach only its C/C++ parts and the linker; the Rust code itself follows RUSTFLAGS and the release profile (try --append-rustflags '-C target-cpu=native')".into())
    } else if has("go-module") {
        Some("this package is built with Go: CFLAGS/CXXFLAGS/LDFLAGS reach only cgo parts; Go code ignores them".into())
    } else {
        None
    }
}

pub fn env_pairs(eff: &[Effective]) -> Vec<(String, String)> {
    eff.iter().map(|e| (e.var.name().to_string(), e.value.clone())).collect()
}

// ---------- Portage invocation ----------

/// Binary-package options in a user's EMERGE_DEFAULT_OPTS: (kept tokens, removed tokens).
/// Handles long options (--usepkg, --usepkgonly, --getbinpkg, --getbinpkgonly, with or without =value)
/// and the short flags -k -K -g -G, including clusters like -kv.
pub fn strip_binpkg(opts: &str) -> (Vec<String>, Vec<String>) {
    let (mut kept, mut removed) = (Vec::new(), Vec::new());
    for tok in opts.split_whitespace() {
        if let Some(long) = tok.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or("");
            if matches!(name, "usepkg" | "usepkgonly" | "getbinpkg" | "getbinpkgonly") {
                removed.push(tok.to_string());
            } else {
                kept.push(tok.to_string());
            }
        } else if tok.starts_with('-') && tok.len() > 1 {
            let letters: String = tok[1..].chars().filter(|c| !"kKgG".contains(*c)).collect();
            if letters.len() != tok.len() - 1 {
                removed.push(tok.to_string());
            }
            if !letters.is_empty() {
                kept.push(format!("-{letters}"));
            }
        } else {
            kept.push(tok.to_string());
        }
    }
    (kept, removed)
}

/// How this rebuild is guaranteed to come from source, without any `=n` flags
/// (Portage treats `--usepkgonly=n` as present, which breaks resolution).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourcePolicy {
    pub extra_args: Vec<String>,
    pub note: String,
    /// Fallback variant: leave out the explicit `--usepkg=n`-style flags (some Portage setups reject
    /// them) and keep binaries out through `--ignore-default-opts` plus `FEATURES=-buildpkg` instead.
    pub omit_source_flags: bool,
}

pub fn source_policy(default_opts: Result<String, String>) -> SourcePolicy {
    match default_opts {
        Err(e) => SourcePolicy {
            extra_args: Vec::new(),
            note: format!("Source ebuild (could not read EMERGE_DEFAULT_OPTS: {e}; no binary options are added by port)"),
            omit_source_flags: false,
        },
        Ok(opts) => {
            let (kept, removed) = strip_binpkg(&opts);
            if removed.is_empty() {
                SourcePolicy {
                    extra_args: Vec::new(),
                    note: "Source ebuild (no binary options are enabled in EMERGE_DEFAULT_OPTS)".into(),
                    omit_source_flags: false,
                }
            } else {
                let mut extra = vec!["--ignore-default-opts".to_string()];
                extra.extend(kept);
                SourcePolicy {
                    extra_args: extra,
                    note: format!(
                        "Source ebuild (EMERGE_DEFAULT_OPTS enables binaries via {}; ignored for this rebuild, your other default options are kept)",
                        removed.join(" ")
                    ),
                    omit_source_flags: false,
                }
            }
        }
    }
}

/// Forces a source build: all four binary-package options off. `--getbinpkgonly` must be
/// included or Portage may still refuse to fall back to source. Pinned by fixture tests.
pub const SOURCE_ONLY_FLAGS: [&str; 4] = ["--usepkg=n", "--usepkgonly=n", "--getbinpkg=n", "--getbinpkgonly=n"];
/// An experimental build must never land in PKGDIR, even with FEATURES=buildpkg.
pub const BUILDPKG_OFF: &str = "--buildpkg=n";

/// Rebuilds exactly the installed instance. No unmerge, no --deep, no --emptytree;
/// --oneshot keeps the world file as is. Portage builds from source unless defaults say otherwise.
pub fn emerge_args(t: &Target, quiet_build: bool, policy: &SourcePolicy) -> Vec<String> {
    args_with(t, quiet_build, policy, false)
}

/// The same invocation as a one-shot `--pretend` (stable, uncolored output for parsing).
pub fn pretend_args(t: &Target, policy: &SourcePolicy) -> Vec<String> {
    let mut a = args_with(t, false, policy, true);
    a.insert(a.len() - 1, "--color=n".into());
    a.insert(a.len() - 1, "--nospinner".into());
    a
}

fn args_with(t: &Target, quiet_build: bool, policy: &SourcePolicy, pretend: bool) -> Vec<String> {
    let atom = t.atom();
    let mut a: Vec<String> = policy.extra_args.clone();
    a.push(if pretend { "--pretend" } else { "--ask" }.into());
    a.extend(["--verbose", "--oneshot"].iter().map(|s| s.to_string()));
    if quiet_build {
        a.push("--quiet-build=y".into());
    }
    if !policy.omit_source_flags {
        a.push(BUILDPKG_OFF.into());
        a.extend(SOURCE_ONLY_FLAGS.iter().map(|f| f.to_string()));
    }
    a.push("--reinstall-atoms".into());
    a.push(t.reinstall_atom());
    a.push(atom);
    a
}

/// Failing package (from Portage's own `* ERROR:` / `Failed to emerge` lines) and the last output lines.
pub fn failure_summary(lines: &[String], tail: usize) -> (Option<String>, Vec<String>) {
    let mut pkg = None;
    for l in lines {
        let t = l.trim_start_matches(|c: char| c == ' ' || c == '*' || c == '>').trim();
        if let Some(r) = t.strip_prefix("ERROR: ") {
            if let Some(p) = r.split_whitespace().next() {
                pkg = Some(p.to_string());
            }
        } else if let Some(r) = t.strip_prefix("Failed to emerge ") {
            pkg = Some(r.split(',').next().unwrap_or(r).trim().to_string());
        }
    }
    let skip = lines.len().saturating_sub(tail);
    (pkg, lines[skip..].to_vec())
}

pub const STEP: &str = "Rebuild package";

pub fn build(t: &Target, eff: &[Effective], cfg: &Config, policy: &SourcePolicy) -> Workflow {
    Workflow {
        name: "Rebuild".into(),
        invocation: format!("rebuild {}", t.cat_pn),
        steps: vec![CommandStep::new(STEP, "emerge", emerge_args(t, cfg.output.quiet_build, policy))
            .root()
            .mode(RunMode::Progress)
            .env({
                let mut e = env_pairs(eff);
                if policy.omit_source_flags {
                    e.push(("FEATURES".to_string(), "-buildpkg".to_string()));
                }
                e
            })
            .note("source ebuild")],
        stop_on_failure: true,
    }
}

pub fn preview(requested: &str, t: &Target, eff: &[Effective], policy: &SourcePolicy, argv: &[String]) -> String {
    let mut s = String::new();
    s.push_str(&format!("Target:             {}\n", t.cat_pn));
    if requested != t.cat_pn {
        s.push_str(&format!("Requested as:       {requested}\n"));
    }
    s.push_str(&format!("Installed version:  {}\n", t.version));
    s.push_str(&format!("Slot:               {}\n", if t.slot.is_empty() { "(unknown)" } else { &t.slot }));
    s.push_str(&format!("Repository:         {}\n", if t.repo.is_empty() { "(unknown)" } else { &t.repo }));
    s.push_str(&format!("Atom:               {}\n", t.atom()));
    s.push_str("Operation:          Rebuild installed version (no unmerge, no version change)\n");
    s.push_str(&format!("Build source:       {}\n\n", policy.note));
    s.push_str("Compiler environment:\n");
    for v in Var::ALL {
        match eff.iter().find(|e| e.var == v) {
            None => s.push_str(&format!("  {:<9} unchanged\n", format!("{}:", v.name()))),
            Some(e) => {
                s.push_str(&format!("  {:<9} [{}] {}\n", format!("{}:", v.name()), e.mode.name(), e.given));
                s.push_str(&format!("{:<13}effective: {}\n", "", e.value));
            }
        }
    }
    s.push_str("\nScope:\n  Overrides apply to the whole emerge process: every package compiled during this\n  transaction (including any dependency Portage decides to rebuild), not only the target.\n  Per-package entries in /etc/portage/package.env, if any, may still take precedence.\n");
    s.push_str("\nWorld file:\n  Unchanged (--oneshot)\n");
    s.push_str(&format!("\nExact command:\n  emerge {}\n", argv.join(" ")));
    s
}

// ---------- interactive choices ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opt {
    Keep,
    O2,
    O3,
    Ofast,
    Os,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cpu {
    Keep,
    Native,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lto {
    None,
    Full,
    Thin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    pub opt: Opt,
    pub cpu: Cpu,
    pub lto: Lto,
    pub extra: String,
}

impl Default for Choices {
    fn default() -> Self {
        Self { opt: Opt::Keep, cpu: Cpu::Keep, lto: Lto::None, extra: String::new() }
    }
}

pub fn opt_options() -> Vec<(Opt, &'static str, &'static str)> {
    vec![
        (Opt::Keep, "Keep current", "No change to the optimization level."),
        (Opt::O2, "-O2", "Balanced; Gentoo's usual default."),
        (Opt::O3, "-O3", "More aggressive optimization; larger binaries, rarely faster in practice."),
        (Opt::Ofast, "-Ofast", "UNSAFE: enables -ffast-math (breaks IEEE semantics); some packages misbehave or fail."),
        (Opt::Os, "-Os", "Optimize for size."),
    ]
}

pub fn cpu_options(tc: &Toolchain) -> Vec<(Cpu, String, String)> {
    let mut v = vec![(Cpu::Keep, "Keep current".to_string(), "No CPU-specific flags added.".to_string())];
    if let Some(f) = tc.cpu_flag() {
        v.push((Cpu::Native, f.to_string(), "Tune for this machine's CPU; the result may not run on other CPUs.".into()));
    }
    v
}

pub fn lto_options(tc: &Toolchain) -> Vec<(Lto, String, String)> {
    let mut v = vec![(Lto::None, "No LTO".to_string(), "Leave link-time optimization as configured.".to_string())];
    v.push((
        Lto::Full,
        format!("Full LTO ({})", tc.full_lto_flag()),
        "Whole-program optimization; slower builds, more memory; a few packages break with LTO.".into(),
    ));
    if tc.thin_lto_supported() {
        v.push((Lto::Thin, "ThinLTO (-flto=thin)".into(), "Clang only: scalable LTO; needs a ThinLTO-capable linker (lld or gold).".into()));
    }
    v
}

/// Plain-text flag chooser (the `port` CLI; `portui` uses the full-screen wizard). Each step is a
/// numbered list; Enter keeps the first entry ("keep current"). Returns None when cancelled.
pub fn text_wizard(p: &mut dyn crate::resolver::selection::Prompter, tc: &Toolchain, target: &str) -> anyhow::Result<Option<Choices>> {
    text_wizard_for(p, tc, &format!("Rebuild {target} with {}. Choices are appended to the flags it uses now.", tc.name()), Some("Rebuild with these flags? [y/N] "))
}

/// The chooser with its own heading. `confirm`: a final yes/no question (default no); `None` when
/// the caller confirms everything at once later (variant builds).
pub fn text_wizard_for(p: &mut dyn crate::resolver::selection::Prompter, tc: &Toolchain, heading: &str, confirm: Option<&str>) -> anyhow::Result<Option<Choices>> {
    fn pick<T: Copy>(p: &mut dyn crate::resolver::selection::Prompter, title: &str, opts: &[(T, String, String)]) -> anyhow::Result<Option<T>> {
        p.say(&format!("\n{title}:"));
        for (i, (_, l, d)) in opts.iter().enumerate() {
            p.say(&format!("  {}. {l}  — {d}", i + 1));
        }
        loop {
            let Some(a) = p.ask("Choose [1] (q cancels): ")? else { return Ok(None) };
            let a = a.trim();
            if a.eq_ignore_ascii_case("q") {
                return Ok(None);
            }
            if a.is_empty() {
                return Ok(Some(opts[0].0));
            }
            match a.parse::<usize>() {
                Ok(n) if (1..=opts.len()).contains(&n) => return Ok(Some(opts[n - 1].0)),
                _ => p.say(&format!("Enter a number from 1 to {}.", opts.len())),
            }
        }
    }
    p.say(heading);
    let opt: Vec<(Opt, String, String)> = opt_options().into_iter().map(|(o, l, d)| (o, l.to_string(), d.to_string())).collect();
    let Some(opt) = pick(p, "Optimization level", &opt)? else { return Ok(None) };
    let Some(cpu) = pick(p, "CPU tuning", &cpu_options(tc))? else { return Ok(None) };
    let Some(lto) = pick(p, "Link-time optimization", &lto_options(tc))? else { return Ok(None) };
    p.say("\nExtra flags for CFLAGS/CXXFLAGS (optional), for example:");
    for (f, why) in EXTRA_EXAMPLES {
        p.say(&format!("  {f:<26} {why}"));
    }
    let Some(extra) = p.ask("Extra flags (Enter for none): ")? else { return Ok(None) };
    let c = Choices { opt, cpu, lto, extra: extra.trim().to_string() };
    for o in c.overrides(tc) {
        p.say(&format!("  {}: append {}", o.var.name(), o.value));
    }
    let Some(q) = confirm else { return Ok(Some(c)) };
    let ok = p.ask(q)?.map_or(false, |a| matches!(a.trim().to_lowercase().as_str(), "y" | "yes"));
    Ok(ok.then_some(c))
}

impl Choices {
    /// All selections are appended to the user's effective flags (so -pipe etc. are kept; the last -O wins).
    pub fn overrides(&self, tc: &Toolchain) -> Vec<Override> {
        let mut parts: BTreeMap<Var, Vec<String>> = BTreeMap::new();
        let all_compile = [Var::Cflags, Var::Cxxflags, Var::Fflags, Var::Fcflags];
        let mut add = |vars: &[Var], flag: &str| {
            for v in vars {
                parts.entry(*v).or_default().push(flag.to_string());
            }
        };
        match self.opt {
            Opt::Keep => {}
            Opt::O2 => add(&all_compile, "-O2"),
            Opt::O3 => add(&all_compile, "-O3"),
            Opt::Ofast => add(&all_compile, "-Ofast"),
            Opt::Os => add(&all_compile, "-Os"),
        }
        if self.cpu == Cpu::Native {
            if let Some(f) = tc.cpu_flag() {
                add(&all_compile, f);
            }
        }
        let lto_vars = [Var::Cflags, Var::Cxxflags, Var::Fflags, Var::Fcflags, Var::Ldflags];
        match self.lto {
            Lto::None => {}
            Lto::Full => add(&lto_vars, tc.full_lto_flag()),
            Lto::Thin => add(&lto_vars, "-flto=thin"),
        }
        let extra = self.extra.trim();
        if !extra.is_empty() {
            add(&[Var::Cflags, Var::Cxxflags], extra);
        }
        parts
            .into_iter()
            .map(|(var, p)| Override { var, mode: Mode::Append, value: p.join(" ") })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::portageq::Compiler;

    fn tc(c: Compiler, march: bool) -> Toolchain {
        Toolchain { compiler: c, march_native: march, mcpu_native: false }
    }
    fn pkg(cat: &str, n: &str, v: &str, slot: &str, repo: &str) -> InstalledPkg {
        InstalledPkg { category: cat.into(), name: n.into(), version: v.into(), slot: slot.into(), repo: repo.into() }
    }

    #[test]
    fn failure_summary_finds_package_and_tail() {
        let l: Vec<String> = [" * ERROR: media-libs/mesa-24.1.0::gentoo failed (compile phase):", " * ninja: build stopped", ">>> Failed to emerge media-libs/mesa-24.1.0, Log file:"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (p, t) = failure_summary(&l, 2);
        assert_eq!(p.as_deref(), Some("media-libs/mesa-24.1.0"));
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn fallback_variant_omits_the_explicit_flags_and_disables_buildpkg_via_env() {
        let t = Target { cat_pn: "a/b".into(), version: "1".into(), slot: "0".into(), repo: "gentoo".into() };
        let mut p = SourcePolicy::default();
        p.omit_source_flags = true;
        let a = emerge_args(&t, false, &p);
        for f in SOURCE_ONLY_FLAGS.iter().chain([BUILDPKG_OFF].iter()) {
            assert!(!a.contains(&f.to_string()), "{f}");
        }
        assert!(a.contains(&"--reinstall-atoms".to_string()) && a.contains(&"--oneshot".to_string()));
        let wf = build(&t, &[], &Config::default(), &p);
        assert!(wf.steps[0].env.contains(&("FEATURES".to_string(), "-buildpkg".to_string())));
        let wf = build(&t, &[], &Config::default(), &SourcePolicy::default());
        assert!(!wf.steps[0].env.iter().any(|(k, _)| k == "FEATURES"));
    }

    #[test]
    fn notes_explain_which_duplicate_wins_and_risky_flags() {
        let n = flag_notes("-O2 -pipe -march=znver3 -Ofast -march=native -flto=auto");
        assert!(n.iter().any(|x| x.contains("LAST one wins, here -Ofast")));
        assert!(n.iter().any(|x| x.contains("LAST one wins, here -march=native")));
        assert!(n.iter().any(|x| x.contains("break strict floating-point")));
        assert!(n.iter().any(|x| x.contains("THIS CPU")));
        assert!(flag_notes("-O2 -pipe").is_empty());
    }

    #[test]
    fn rust_and_go_packages_get_an_honest_note() {
        assert!(ecosystem_note("cargo desktop xdg").unwrap().contains("RUSTFLAGS"));
        assert!(ecosystem_note("go-module").unwrap().contains("Go"));
        assert!(ecosystem_note("autotools").is_none());
        assert!(ecosystem_note("cargo-extra").is_none(), "whole-word match only");
    }

    #[test]
    fn rustflags_append_to_an_unset_value() {
        let o = [Override { var: Var::Rustflags, mode: Mode::Append, value: "-C target-cpu=native".into() }];
        let e = compute_effective(&o, &|_| Err("unset".into())).unwrap();
        assert_eq!(e[0].value, "-C target-cpu=native");
        let c = [Override { var: Var::Cflags, mode: Mode::Append, value: "-g".into() }];
        assert!(compute_effective(&c, &|_| Err("unset".into())).is_err(), "C flags still fail closed");
    }

    #[test]
    fn validates_flags() {
        assert_eq!(validate_flags(Var::Cflags, " -O3 -pipe ").unwrap(), "-O3 -pipe");
        assert!(validate_flags(Var::Cflags, "").is_err());
        assert!(validate_flags(Var::Cflags, "O3").is_err());
        assert!(validate_flags(Var::Cflags, "-O3\n-g").is_err());
        assert!(validate_flags(Var::Ldflags, "-Wl,-O1").is_ok());
    }

    #[test]
    fn exact_atom() {
        let t = Target::from_installed(&pkg("media-libs", "mesa", "24.1.0", "0", "gentoo"));
        assert_eq!(t.atom(), "=media-libs/mesa-24.1.0:0::gentoo");
        let t = Target::from_installed(&pkg("a", "b", "1-r2", "", ""));
        assert_eq!(t.atom(), "=a/b-1-r2");
    }

    #[test]
    fn atom_candidates_degrade_but_keep_version() {
        let t = Target::from_installed(&pkg("a", "b", "1.2", "0", "gentoo"));
        let c: Vec<String> = t.atom_candidates().iter().map(|x| x.atom()).collect();
        assert_eq!(c, ["=a/b-1.2:0::gentoo", "=a/b-1.2:0", "=a/b-1.2"]);
        assert_eq!(t.cpv(), "a/b-1.2");
        assert_eq!(t.atom_candidates()[2].reinstall_atom(), "a/b");
    }

    #[test]
    fn query_parsing() {
        assert_eq!(parse_query("media-libs/mesa").cat_pn, "media-libs/mesa");
        let q = parse_query("=media-libs/mesa-24.1.0:0::gentoo");
        assert_eq!((q.cat_pn.as_str(), q.version.as_deref(), q.slot.as_deref()), ("media-libs/mesa", Some("24.1.0"), Some("0")));
        assert_eq!(parse_query("dev-lang/python:3.12").slot.as_deref(), Some("3.12"));
    }

    #[test]
    fn instances_filter() {
        let inst = vec![pkg("dev-lang", "python", "3.11.9", "3.11", "gentoo"), pkg("dev-lang", "python", "3.12.3", "3.12", "gentoo"), pkg("a", "b", "1", "0", "g")];
        assert_eq!(matching_instances(&inst, &parse_query("dev-lang/python")).len(), 2);
        assert_eq!(matching_instances(&inst, &parse_query("dev-lang/python:3.12")).len(), 1);
        assert_eq!(matching_instances(&inst, &parse_query("=dev-lang/python-3.11.9")).len(), 1);
        assert!(matching_instances(&inst, &parse_query("x/y")).is_empty());
    }

    #[test]
    fn replace_and_append() {
        let lookup = |v: Var| -> Result<String, String> { Ok(format!("<{}>", v.name())) };
        let o = vec![
            Override { var: Var::Cflags, mode: Mode::Replace, value: "-O3".into() },
            Override { var: Var::Ldflags, mode: Mode::Append, value: "-flto".into() },
        ];
        let e = compute_effective(&o, &lookup).unwrap();
        assert_eq!(e[0].value, "-O3");
        assert!(e[0].original.is_none());
        assert_eq!(e[1].value, "<LDFLAGS> -flto");
        assert_eq!(e[1].original.as_deref(), Some("<LDFLAGS>"));
    }

    #[test]
    fn append_fails_without_lookup() {
        let o = vec![Override { var: Var::Cflags, mode: Mode::Append, value: "-flto".into() }];
        let e = compute_effective(&o, &|_| Err("boom".into())).unwrap_err().to_string();
        assert!(e.contains("cannot append to CFLAGS") && e.contains("boom"));
        let empty = compute_effective(&o, &|_| Ok(String::new())).unwrap();
        assert_eq!(empty[0].value, "-flto");
    }

    #[test]
    fn args_are_safe() {
        let t = Target::from_installed(&pkg("media-libs", "mesa", "24.1.0", "0", "gentoo"));
        let a = emerge_args(&t, true, &SourcePolicy::default());
        for need in ["--oneshot", "--ask", "--verbose", "--reinstall-atoms"] {
            assert!(a.contains(&need.to_string()), "{need}");
        }
        for need in ["--buildpkg=n", "--usepkg=n", "--usepkgonly=n", "--getbinpkg=n", "--getbinpkgonly=n"] {
            assert!(a.contains(&need.to_string()), "{need}");
        }
        for never in ["--unmerge", "--depclean", "--emptytree", "--deep", "--update", "--noreplace", "--nodeps", "-O"] {
            assert!(!a.contains(&never.to_string()), "{never}");
        }
        assert_eq!(a.last().unwrap(), "=media-libs/mesa-24.1.0:0::gentoo");
        let i = a.iter().position(|x| x == "--reinstall-atoms").unwrap();
        assert_eq!(a[i + 1], "media-libs/mesa:0", "Portage rejects versions/repos here");
        let w = build(&t, &[], &Config::default(), &SourcePolicy::default());
        assert_eq!(w.steps.len(), 1);
    }

    #[test]
    fn strips_binary_options_from_defaults() {
        let (k, r) = strip_binpkg("--jobs=4 --usepkg -kv --getbinpkgonly=y --with-bdeps=y -g --load-average=8 --usepkg-exclude=a/b");
        assert_eq!(k, ["--jobs=4", "-v", "--with-bdeps=y", "--load-average=8", "--usepkg-exclude=a/b"]);
        assert_eq!(r, ["--usepkg", "-kv", "--getbinpkgonly=y", "-g"]);
        assert_eq!(strip_binpkg("").1.len(), 0);
    }

    #[test]
    fn source_policy_cases() {
        let none = source_policy(Ok("--jobs=4 --ask".into()));
        assert!(none.extra_args.is_empty());
        let on = source_policy(Ok("--jobs=4 --usepkg".into()));
        assert_eq!(on.extra_args, ["--ignore-default-opts", "--jobs=4"]);
        assert!(on.note.contains("--usepkg"));
        let unknown = source_policy(Err("no portageq".into()));
        assert!(unknown.extra_args.is_empty() && unknown.note.contains("no portageq"));
    }

    #[test]
    fn choices_to_overrides() {
        let gcc = tc(Compiler::Gcc, true);
        let c = Choices { opt: Opt::O3, cpu: Cpu::Native, lto: Lto::Full, extra: "-fno-plt".into() };
        let o = c.overrides(&gcc);
        let get = |v: Var| o.iter().find(|x| x.var == v).map(|x| x.value.clone());
        assert_eq!(get(Var::Cflags).unwrap(), "-O3 -march=native -flto=auto -fno-plt");
        assert_eq!(get(Var::Ldflags).unwrap(), "-flto=auto");
        assert_eq!(get(Var::Fcflags).unwrap(), "-O3 -march=native -flto=auto");
        assert!(o.iter().all(|x| x.mode == Mode::Append));
        assert!(Choices::default().overrides(&gcc).is_empty());
        let clang = tc(Compiler::Clang, true);
        let t = Choices { lto: Lto::Thin, ..Default::default() }.overrides(&clang);
        assert_eq!(t[0].value, "-flto=thin");
    }

    #[test]
    fn capability_gating() {
        assert_eq!(lto_options(&tc(Compiler::Gcc, true)).len(), 2);
        assert_eq!(lto_options(&tc(Compiler::Clang, true)).len(), 3);
        assert_eq!(cpu_options(&tc(Compiler::Gcc, false)).len(), 1);
        assert_eq!(cpu_options(&tc(Compiler::Gcc, true)).len(), 2);
    }

    #[test]
    fn preview_shows_scope_world_and_values() {
        let t = Target::from_installed(&pkg("media-libs", "mesa", "24.1.0", "0", "gentoo"));
        let e = compute_effective(&[Override { var: Var::Cflags, mode: Mode::Append, value: "-flto".into() }], &|_| Ok("-O2 -pipe".into())).unwrap();
        let p = preview("mesa", &t, &e, &SourcePolicy { extra_args: vec![], note: "Source ebuild (x)".into(), omit_source_flags: false }, &["--oneshot".to_string(), "=media-libs/mesa-24.1.0:0::gentoo".to_string()]);
        assert!(p.contains("CFLAGS:   [append] -flto"));
        assert!(p.contains("effective: -O2 -pipe -flto"));
        assert!(p.contains("CXXFLAGS: unchanged"));
        assert!(p.contains("transaction"));
        assert!(p.contains("Unchanged (--oneshot)"));
        assert!(p.contains("Source ebuild"));
        assert!(p.contains("emerge --oneshot =media-libs/mesa-24.1.0:0::gentoo"));
    }
}
