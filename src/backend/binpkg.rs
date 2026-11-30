//! Read-only binary package status. Asks Portage (`portageq envvar`) wherever possible;
//! parses only the simple INI of binrepos.conf. Never downloads or modifies anything.
use crate::config::{BinpkgMode, Config};
use crate::runner::executor::Executor;
use std::path::{Path, PathBuf};

const SECRET_KEYS: [&str; 8] = ["token", "key", "secret", "pass", "auth", "sig", "cred", "session"];

fn redact_query(tail: &str) -> String {
    let Some((path, rest)) = tail.split_once('?') else { return tail.to_string() };
    let (query, frag) = match rest.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (rest, None),
    };
    let q: Vec<String> = query
        .split('&')
        .map(|kv| match kv.split_once('=') {
            Some((k, _)) if SECRET_KEYS.iter().any(|s| k.to_lowercase().contains(s)) => format!("{k}=***"),
            _ => kv.to_string(),
        })
        .collect();
    format!("{path}?{}{}", q.join("&"), frag.map(|f| format!("#{f}")).unwrap_or_default())
}

/// Removes user info (user:password@) and secret-looking query values.
pub fn redact_url(u: &str) -> String {
    let Some(i) = u.find("://") else { return u.to_string() };
    let (scheme, rest) = u.split_at(i + 3);
    let end = rest.find(|c| c == '/' || c == '?' || c == '#').unwrap_or(rest.len());
    let (auth, tail) = rest.split_at(end);
    let auth = match auth.rfind('@') {
        Some(p) => format!("***@{}", &auth[p + 1..]),
        None => auth.to_string(),
    };
    format!("{scheme}{auth}{}", redact_query(tail))
}

/// Redacts every URL-looking token in free text (e.g. PORTAGE_BINHOST).
pub fn redact_text(s: &str) -> String {
    s.split_whitespace()
        .map(|t| if t.contains("://") { redact_url(t) } else { t.to_string() })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinRepo {
    pub name: String,
    pub uri: String, // always redacted
    pub priority: Option<String>,
}

/// Minimal INI: [section] key = value, # and ; comments.
pub fn parse_binrepos(text: &str) -> Vec<BinRepo> {
    let mut out: Vec<BinRepo> = Vec::new();
    let mut cur: Option<usize> = None;
    for raw in text.lines() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if let Some(n) = l.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
            if n.eq_ignore_ascii_case("DEFAULT") {
                cur = None;
            } else {
                out.push(BinRepo { name: n.trim().to_string(), uri: String::new(), priority: None });
                cur = Some(out.len() - 1);
            }
            continue;
        }
        let (Some(i), Some((k, v))) = (cur, l.split_once('=')) else { continue };
        match k.trim() {
            "sync-uri" => out[i].uri = redact_url(v.trim()),
            "priority" => out[i].priority = Some(v.trim().to_string()),
            _ => {}
        }
    }
    out.retain(|r| !r.uri.is_empty());
    out
}

pub fn read_binrepos(portage_dir: &Path) -> Vec<BinRepo> {
    let p = portage_dir.join("binrepos.conf");
    let mut files: Vec<PathBuf> = Vec::new();
    if p.is_file() {
        files.push(p);
    } else if let Ok(rd) = std::fs::read_dir(&p) {
        files = rd.flatten().map(|e| e.path()).filter(|f| f.is_file()).collect();
        files.sort();
    }
    files
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .flat_map(|t| parse_binrepos(&t))
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub mode: BinpkgMode,
    pub portageq: bool,
    pub pkgdir: Option<String>,
    pub pkgdir_exists: Option<bool>,
    pub format: Option<String>,
    pub binhost: Option<String>, // redacted
    pub features: Vec<String>,
    pub default_opts: Option<String>, // redacted
    pub repos: Vec<BinRepo>,
}

const VARS: [&str; 5] = ["PKGDIR", "BINPKG_FORMAT", "PORTAGE_BINHOST", "FEATURES", "EMERGE_DEFAULT_OPTS"];

fn parse_envvar_output(out: &str) -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    for l in out.lines() {
        if let Some((k, v)) = l.split_once('=') {
            let k = k.trim();
            if VARS.contains(&k) {
                m.insert(k.to_string(), v.trim().trim_matches(|c| c == '"' || c == '\'').to_string());
            }
        }
    }
    m
}

pub fn gather(cfg: &Config, exec: &Executor) -> Status {
    let mut s = Status { mode: cfg.binpkg.mode, ..Default::default() };
    s.repos = read_binrepos(&cfg.paths.etc_dir.join("portage"));
    if exec.which("portageq").is_some() {
        s.portageq = true;
        let mut args = vec!["envvar".to_string(), "-v".to_string()];
        args.extend(VARS.iter().map(|v| v.to_string()));
        if let Ok(r) = exec.capture("portageq", &args) {
            if r.outcome.success() {
                let m = parse_envvar_output(&r.stdout);
                let nonempty = |k: &str| m.get(k).filter(|v| !v.is_empty()).cloned();
                s.pkgdir = nonempty("PKGDIR");
                s.pkgdir_exists = s.pkgdir.as_ref().map(|p| Path::new(p).is_dir());
                s.format = nonempty("BINPKG_FORMAT");
                s.binhost = nonempty("PORTAGE_BINHOST").map(|v| redact_text(&v));
                s.default_opts = nonempty("EMERGE_DEFAULT_OPTS").map(|v| redact_text(&v));
                s.features = nonempty("FEATURES")
                    .map(|f| {
                        f.split_whitespace()
                            .filter(|x| x.contains("binpkg") || x.contains("pkg") || *x == "getbinpkg")
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
            }
        }
    }
    s
}

impl Status {
    pub fn remote_configured(&self) -> bool {
        !self.repos.is_empty() || self.binhost.is_some() || self.features.iter().any(|f| f == "getbinpkg")
    }

    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        if !self.portageq {
            w.push("portageq not found; PKGDIR, format and FEATURES could not be read.".into());
        }
        if matches!(self.mode, BinpkgMode::Remote | BinpkgMode::RemoteOnly) && self.repos.is_empty() && self.binhost.is_none() {
            w.push(format!(
                "Policy '{}' needs a remote binary repository, but none was detected (binrepos.conf / PORTAGE_BINHOST).",
                self.mode.name()
            ));
        }
        if self.mode == BinpkgMode::LocalOnly && self.pkgdir_exists == Some(false) {
            w.push("Policy 'local-only' selected, but PKGDIR does not exist; nothing can be installed.".into());
        }
        if let Some(o) = &self.default_opts {
            let flags = ["--usepkg", "--usepkgonly", "--getbinpkg", "--getbinpkgonly", "-k", "-K", "-g", "-G"];
            let hits: Vec<&str> = o.split_whitespace().filter(|t| flags.contains(t)).collect();
            if !hits.is_empty() {
                w.push(format!(
                    "EMERGE_DEFAULT_OPTS already contains {}; Portage combines it with port's policy.",
                    hits.join(" ")
                ));
            }
        }
        w
    }

    pub fn render(&self) -> String {
        let opt = |v: &Option<String>| v.clone().unwrap_or_else(|| "(unknown)".into());
        let mut s = String::from("Binary packages\n");
        s.push_str(&format!("  Policy (port):     {}\n", self.mode.describe()));
        s.push_str(&format!(
            "  PKGDIR:            {}{}\n",
            opt(&self.pkgdir),
            match self.pkgdir_exists {
                Some(true) => "  (exists)",
                Some(false) => "  (does not exist)",
                None => "",
            }
        ));
        s.push_str(&format!("  Format:            {}\n", opt(&self.format)));
        if self.repos.is_empty() {
            s.push_str("  binrepos.conf:     no repositories found\n");
        } else {
            for r in &self.repos {
                s.push_str(&format!(
                    "  Remote repo:       {} -> {}{}\n",
                    r.name,
                    r.uri,
                    r.priority.as_ref().map(|p| format!("  (priority {p})")).unwrap_or_default()
                ));
            }
        }
        if let Some(b) = &self.binhost {
            s.push_str(&format!("  PORTAGE_BINHOST:   {b}\n"));
        }
        if !self.features.is_empty() {
            s.push_str(&format!("  FEATURES (pkg):    {}\n", self.features.join(" ")));
        }
        s.push_str(&format!(
            "  Remote retrieval:  {}\n",
            if self.remote_configured() { "appears configured" } else { "not detected" }
        ));
        for w in self.warnings() {
            s.push_str(&format!("  ! {w}\n"));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_userinfo_and_tokens() {
        assert_eq!(redact_url("https://bob:s3cr@t@bins.example.org/gentoo"), "https://***@bins.example.org/gentoo");
        assert_eq!(redact_url("https://h.example/p?token=abc&x=1"), "https://h.example/p?token=***&x=1");
        assert_eq!(redact_url("https://h.example/p?a=1#frag"), "https://h.example/p?a=1#frag");
        assert_eq!(redact_url("not a url"), "not a url");
        assert_eq!(
            redact_text("https://u:p@a.example/x https://b.example/y"),
            "https://***@a.example/x https://b.example/y"
        );
    }

    #[test]
    fn parses_binrepos() {
        let r = parse_binrepos(
            "# c\n[DEFAULT]\nx=1\n[gentoobinhost]\npriority = 1\nsync-uri = https://user:pw@distfiles.example/binpackages/\n[empty]\n",
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].uri, "https://***@distfiles.example/binpackages/");
        assert_eq!(r[0].priority.as_deref(), Some("1"));
        assert!(!format!("{r:?}").contains("pw"));
    }
}
