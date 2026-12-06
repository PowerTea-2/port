//! Larry the Cow: static original ASCII art plus one line, shown once per launch on the dashboard.
//! Message sources are strictly separated: FACTS (only from preflight checks that succeeded and found
//! something) win; FLAVOR lines appear only when there are no facts. A failed, missing or timed-out
//! check produces no statement at all. No timers, no animation, no network, no subprocesses.
use crate::preflight::{Fact, State, Task};

pub const MAX_LINE: usize = 72;
const MAX_FILE_BYTES: usize = 64 * 1024;
const MAX_FLAVOR_LINES: usize = 200;
/// Never repeat any of the last N shown lines.
pub const RECENT: usize = 3;

pub const ART: [&str; 4] = [
    r"  ^__^   ",
    r"  (oo)\_______",
    r"  (__)\       )\/\",
    r"      ||----w |",
];

pub const DEFAULT_FLAVOR: [&str; 6] = [
    "Moo. Everything you asked for is waiting at the menu.",
    "A tidy world file is a happy world file.",
    "Read the news before you sync, not after.",
    "Slow builds are just patient compilers.",
    "emerge --ask is a good habit.",
    "Portage never forgets a dependency. Mostly.",
];

/// Removes escape sequences and control characters (`\x00-\x08`, `\x0b-\x1f`, `\x7f`); tab and newline
/// become spaces. Returns None for empty or over-long lines.
pub fn sanitize(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.peek() {
                Some('[') => {
                    it.next();
                    for n in it.by_ref() {
                        if ('\x40'..='\x7e').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    it.next();
                    for n in it.by_ref() {
                        if n == '\x07' || n == '\x1b' {
                            break;
                        }
                    }
                }
                _ => {
                    it.next();
                }
            },
            '\t' | '\n' | '\r' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let out = out.trim().to_string();
    (!out.is_empty() && out.chars().count() <= MAX_LINE).then_some(out)
}

/// `lines = ["...", ...]` from larry.toml; every line sanitized, bad ones dropped, oversized files rejected.
pub fn parse_flavor(text: &str) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct F {
        lines: Vec<String>,
    }
    if text.len() > MAX_FILE_BYTES {
        return Vec::new();
    }
    toml::from_str::<F>(text).map(|f| f.lines.iter().take(MAX_FLAVOR_LINES).filter_map(|l| sanitize(l)).collect()).unwrap_or_default()
}

pub fn flavor_or_default(custom: Vec<String>) -> Vec<String> {
    if custom.is_empty() { DEFAULT_FLAVOR.iter().map(|s| s.to_string()).collect() } else { custom }
}

/// Larry never appears with --no-tui, --json, a non-TTY, or NO_COLOR, or when switched off.
pub fn enabled(cfg_larry: bool, no_tui: bool, json: bool, stdout_tty: bool, no_color: bool) -> bool {
    cfg_larry && !no_tui && !json && stdout_tty && !no_color
}

/// Facts Larry may state: only checks that ran and found something to act on.
pub fn fact_lines(facts: &[Fact]) -> Vec<String> {
    facts
        .iter()
        .filter(|f| f.state == State::Attention)
        .filter_map(|f| {
            let n = f.count.unwrap_or(0);
            sanitize(&match f.task {
                Task::News => format!("{n} unread news item(s): sudo port news read."),
                Task::PendingConfig => format!("{n} config update(s) are waiting: dispatch-conf."),
                Task::PreservedLibs => "Preserved libraries are waiting for a rebuild.".to_string(),
                Task::Glsa => format!("{n} security advisory(ies) affect this system."),
                Task::Updates => format!("{n} package update(s) are available: port updates."),
                Task::DiskSpace => format!("Disk space is low: {}.", f.detail),
                Task::EixIndex => format!("The eix index needs a refresh: {}.", f.detail),
            })
        })
        .collect()
}

pub struct Mood {
    /// A step just failed: no jokes.
    pub after_failure: bool,
    /// A destructive confirmation is on screen: no jokes.
    pub destructive: bool,
}

/// One line for this launch: a fact if any exists, otherwise flavor. `day` seeds flavor choice.
pub fn choose(facts: &[String], flavor: &[String], recent: &[String], mood: &Mood, day: u64) -> Option<String> {
    if mood.after_failure || mood.destructive {
        return None;
    }
    if let Some(f) = facts.iter().find(|f| !recent.contains(f)).or_else(|| facts.first()) {
        return Some(f.clone()); // facts may repeat while they remain true
    }
    let fresh: Vec<&String> = flavor.iter().filter(|l| !recent.contains(l)).collect();
    (!fresh.is_empty()).then(|| fresh[(day as usize) % fresh.len()].clone())
}

pub fn render(msg: &str, greeting: Option<&str>) -> Vec<String> {
    let mut v: Vec<String> = ART.iter().map(|s| s.to_string()).collect();
    v[0].push_str(&format!("< {msg} >"));
    if let Some(g) = greeting {
        v[1].push_str(&format!("   Hello, {g}."));
    }
    v
}

/// `$SUDO_USER` (never root), else `$USER` if not root.
pub fn greeting_name() -> Option<String> {
    let ok = |n: &String| !n.is_empty() && n != "root" && n.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)) && n.len() <= 32;
    std::env::var("SUDO_USER").ok().filter(ok).or_else(|| std::env::var("USER").ok().filter(ok))
}

pub fn load_recent(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path).map(|t| t.lines().filter_map(sanitize).collect()).unwrap_or_default()
}

pub fn save_recent(path: &std::path::Path, mut recent: Vec<String>, shown: &str) {
    recent.push(shown.to_string());
    let skip = recent.len().saturating_sub(RECENT);
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _ = std::fs::write(path, recent[skip..].join("\n"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(task: Task, state: State, count: Option<u64>) -> Fact {
        Fact { task, state, detail: "x".into(), count, elapsed_ms: 0, provisional: false }
    }

    #[test]
    fn sanitizer_strips_escapes_and_controls_and_rejects_long() {
        assert_eq!(sanitize("\x1b[31mred\x1b[0m cow").as_deref(), Some("red cow"));
        assert_eq!(sanitize("a\x07b\x00c\x7fd").as_deref(), Some("abcd"));
        assert_eq!(sanitize("\x1b]0;title\x07hi").as_deref(), Some("hi"));
        assert_eq!(sanitize("line\nbreak").as_deref(), Some("line break"));
        assert!(sanitize(&"x".repeat(MAX_LINE + 1)).is_none());
        assert!(sanitize("\x1b[2J").is_none());
        let t = parse_flavor("lines = [\"ok\", \"\\u001b[2Jbad\\u0007\", \"\"]");
        assert_eq!(t, vec!["ok".to_string(), "bad".to_string()]);
        assert!(parse_flavor(&format!("lines = [\"{}\"]", "y".repeat(MAX_FILE_BYTES))).is_empty());
        assert!(parse_flavor("not toml").is_empty());
    }

    #[test]
    fn larry_states_only_facts_backed_by_successful_checks() {
        let facts = vec![fact(Task::News, State::Unavailable, None), fact(Task::PendingConfig, State::Clean, Some(0)), fact(Task::Glsa, State::Unavailable, None)];
        assert!(fact_lines(&facts).is_empty(), "failed/clean checks yield no facts");
        let facts = vec![fact(Task::News, State::Attention, Some(2)), fact(Task::Glsa, State::Unavailable, None)];
        let l = fact_lines(&facts);
        assert_eq!(l.len(), 1);
        assert!(l[0].contains("2 unread"));
        assert!(!l.iter().any(|x| x.to_lowercase().contains("advis")), "unavailable glsa check is never mentioned");
    }

    #[test]
    fn facts_beat_flavor_and_flavor_never_repeats_recent_or_follows_failure() {
        let flavor: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let calm = Mood { after_failure: false, destructive: false };
        assert_eq!(choose(&["fact".into()], &flavor, &[], &calm, 0).as_deref(), Some("fact"));
        let r = choose(&[], &flavor, &["a".into(), "b".into()], &calm, 5).unwrap();
        assert_eq!(r, "c");
        assert!(choose(&[], &flavor, &flavor, &calm, 0).is_none());
        assert!(choose(&[], &flavor, &[], &Mood { after_failure: true, destructive: false }, 0).is_none());
        assert!(choose(&["fact".into()], &flavor, &[], &Mood { after_failure: false, destructive: true }, 0).is_none());
    }

    #[test]
    fn off_switches() {
        assert!(enabled(true, false, false, true, false));
        for (l, nt, j, tty, nc) in [(false, false, false, true, false), (true, true, false, true, false), (true, false, true, true, false), (true, false, false, false, false), (true, false, false, true, true)] {
            assert!(!enabled(l, nt, j, tty, nc));
        }
    }

    #[test]
    fn recent_store_keeps_last_n_and_render_has_bubble() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("recent");
        let mut r = Vec::new();
        for l in ["1", "2", "3", "4"] {
            save_recent(&p, r.clone(), l);
            r = load_recent(&p);
        }
        assert_eq!(r, vec!["2".to_string(), "3".to_string(), "4".to_string()]);
        let art = render("Moo", Some("alice"));
        assert!(art[0].contains("< Moo >") && art[1].contains("Hello, alice."));
    }
}
