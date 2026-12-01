//! `emerge --pretend` output parsing. All parsing of Portage's plan lives here.
//! Parsed data is **estimated**: it is derived from human-readable output. On any doubt this
//! returns `ParseError` carrying the raw text; it never returns a partial guess.
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Text between the brackets, e.g. `ebuild   R    `.
    pub tag: String,
    pub cpv: String,
    pub cat_pn: String,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Lines before the first plan entry (news, mask and keyword notes). Always surfaced.
    pub warnings: Vec<String>,
    pub entries: Vec<Entry>,
    /// True when Portage's `Total: N packages` line was seen and matches the entries found
    /// (**confirmed**). False means the plan is only **estimated**: no end marker was present.
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub reason: String,
    pub raw: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cannot parse emerge --pretend output: {}", self.reason)
    }
}
impl std::error::Error for ParseError {}

fn err(reason: &str, raw: &str) -> ParseError {
    ParseError { reason: reason.into(), raw: raw.into() }
}

fn is_entry_line(l: &str) -> bool {
    let t = l.trim_start();
    t.starts_with("[ebuild") || t.starts_with("[blocks") || t.starts_with("[binary") || t.starts_with("[nomerge")
}

/// `Total: 2 packages (1 upgrade), ...` -> 2
fn total_count(line: &str) -> Option<usize> {
    let r = line.trim().strip_prefix("Total: ")?;
    let (n, rest) = r.split_once(' ')?;
    (rest.starts_with("package")).then(|| n.parse().ok()).flatten()
}

pub fn parse(output: &str) -> Result<Plan, ParseError> {
    if !output.is_empty() && !output.ends_with('\n') {
        return Err(err("output does not end with a newline (truncated?)", output));
    }
    let mut warnings = Vec::new();
    let mut entries = Vec::new();
    let mut total = None;
    for line in output.lines() {
        if let Some(n) = total_count(line) {
            total = Some(n);
            continue;
        }
        if is_entry_line(line) {
            let t = line.trim_start();
            let close = t.find(']').ok_or_else(|| err("plan line without closing ']' (truncated?)", output))?;
            let tag = t[1..close].to_string();
            let rest = t[close + 1..].trim_start();
            let token = rest.split_whitespace().next().ok_or_else(|| err("plan line without a package", output))?;
            let cpv_part = token.split(':').next().unwrap_or(token);
            let (cat, pf) = cpv_part.split_once('/').ok_or_else(|| err("plan line without category/package", output))?;
            let (pn, _ver) = crate::backend::vdb::split_pf(pf).ok_or_else(|| err("plan line without a version", output))?;
            entries.push(Entry { tag, cpv: cpv_part.to_string(), cat_pn: format!("{cat}/{pn}"), raw: line.to_string() });
        } else if entries.is_empty() && !line.trim().is_empty() {
            warnings.push(line.to_string());
        }
    }
    if entries.is_empty() {
        // `Total: 0 packages` is a complete, confirmed empty plan (nothing to do); anything else
        // without entries cannot be trusted.
        if total == Some(0) {
            return Ok(Plan { warnings, entries, complete: true });
        }
        return Err(err("no plan entries found", output));
    }
    let mergeable = entries.iter().filter(|e| e.tag.starts_with("ebuild") || e.tag.starts_with("binary")).count();
    if let Some(n) = total {
        if n != mergeable {
            return Err(err(&format!("`Total: {n} packages` does not match the {mergeable} plan entries found (truncated or reordered?)"), output));
        }
    }
    Ok(Plan { warnings, entries, complete: total.is_some() })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Buckets {
    pub target: Vec<Entry>,
    /// Other packages merely rebuilt at the same version (soname / slot-operator rebuilds).
    pub expected: Vec<Entry>,
    /// New installs, upgrades, downgrades, blockers, anything else.
    pub unexpected: Vec<Entry>,
}

fn is_rebuild(tag: &str) -> bool {
    let flags = tag.strip_prefix("ebuild").unwrap_or("");
    let has = |c: char| flags.contains(c);
    (has('R') || has('r')) && !has('N') && !has('U') && !has('D') && !has('B')
}

pub fn bucket(plan: &Plan, target_cat_pn: &str) -> Buckets {
    let mut b = Buckets::default();
    for e in &plan.entries {
        if e.cat_pn == target_cat_pn {
            b.target.push(e.clone());
        } else if e.tag.starts_with("ebuild") && is_rebuild(&e.tag) {
            b.expected.push(e.clone());
        } else {
            b.unexpected.push(e.clone());
        }
    }
    b
}

pub fn render(plan: &Plan, b: &Buckets) -> String {
    let mut s = String::from(if plan.complete {
        "Transaction preview (confirmed: entry count matches Portage's Total line):\n"
    } else {
        "Transaction preview (ESTIMATED from `emerge --pretend`; no end marker seen):\n"
    });
    for w in &plan.warnings {
        s.push_str(&format!("  note: {w}\n"));
    }
    let sect = |s: &mut String, title: &str, v: &[Entry]| {
        s.push_str(&format!("  {title}:\n"));
        if v.is_empty() {
            s.push_str("    (none)\n");
        }
        for e in v {
            s.push_str(&format!("    {}\n", e.raw.trim()));
        }
    };
    sect(&mut s, "Target", &b.target);
    sect(&mut s, "Expected rebuilds of other packages (same version)", &b.expected);
    sect(&mut s, "Unexpected", &b.unexpected);
    if !b.unexpected.is_empty() {
        s.push_str("\n  !! WARNING: this transaction contains packages you did not ask for\n     (installs, upgrades, downgrades or blockers). Review them before continuing.\n");
    }
    s
}

/// Portage versions the parser and flag set were written against. A different version is
/// not an error: one warning is printed and the parser still refuses to guess.
pub const TESTED_PORTAGE: ((u32, u32, u32), (u32, u32, u32)) = ((3, 0, 0), (3, 0, 99));

/// `Portage 3.0.65 (python 3.12.3-final-0, ...)` -> (3, 0, 65)
pub fn parse_portage_version(text: &str) -> Option<(u32, u32, u32)> {
    let v = text.split_whitespace().nth(1)?;
    let mut it = v.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

/// Some(warning) when the version is unknown or outside the tested range.
pub fn version_warning(version_output: &str) -> Option<String> {
    let (lo, hi) = TESTED_PORTAGE;
    match parse_portage_version(version_output) {
        Some(v) if v >= lo && v <= hi => None,
        Some(v) => Some(format!(
            "Portage {}.{}.{} is outside the tested range {}.{}.{} - {}.{}.{}; output parsing may be unreliable (port will show raw output instead of guessing)",
            v.0, v.1, v.2, lo.0, lo.1, lo.2, hi.0, hi.1, hi.2
        )),
        None => Some("could not determine the Portage version from `emerge --version`; output parsing may be unreliable".into()),
    }
}

static WARNED: std::sync::Once = std::sync::Once::new();

/// Prints the version warning at most once per process.
pub fn warn_once(version_output: &str) {
    if let Some(w) = version_warning(version_output) {
        WARNED.call_once(|| eprintln!("warning: {w}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parsing_and_range() {
        assert_eq!(parse_portage_version("Portage 3.0.65 (python 3.12.3-final-0, default/linux/amd64/23.0, gcc-14)"), Some((3, 0, 65)));
        assert!(version_warning("Portage 3.0.65 (python 3.12)").is_none());
        assert!(version_warning("Portage 3.1.0 (python 3.13)").unwrap().contains("outside the tested range"));
        assert!(version_warning("garbage").unwrap().contains("could not determine"));
    }

    #[test]
    fn total_line_confirms_or_rejects() {
        let ok = "[ebuild   R    ] a/b-1:0::g\n\nTotal: 1 package (1 reinstall), Size of downloads: 0 KiB\n";
        let p = parse(ok).unwrap();
        assert!(p.complete);
        assert!(render(&p, &bucket(&p, "a/b")).contains("confirmed"));
        let bad = "[ebuild   R    ] a/b-1:0::g\nTotal: 2 packages (2 reinstalls), Size of downloads: 0 KiB\n";
        assert!(parse(bad).is_err());
        let est = parse("[ebuild   R    ] a/b-1:0::g\n").unwrap();
        assert!(!est.complete);
        assert!(render(&est, &bucket(&est, "a/b")).contains("ESTIMATED"));
    }

    const OK: &str = "\
These are the packages that would be merged, in order:

Calculating dependencies  ... done!
[ebuild   R    ] media-libs/mesa-24.1.0:0::gentoo  USE=\"X -llvm\" 0 KiB
[ebuild   R    ] x11-libs/libdrm-2.4.120:0::gentoo  0 KiB
";

    #[test]
    fn parses_and_buckets() {
        let p = parse(OK).unwrap();
        assert_eq!(p.entries.len(), 2);
        let b = bucket(&p, "media-libs/mesa");
        assert_eq!((b.target.len(), b.expected.len(), b.unexpected.len()), (1, 1, 0));
    }

    #[test]
    fn upgrade_and_new_are_unexpected() {
        let t = "[ebuild     U  ] dev-libs/foo-2.0:0::gentoo [1.0]\n[ebuild  N     ] dev-libs/bar-1:0::gentoo\n[ebuild   R    ] a/b-1\n";
        let b = bucket(&parse(t).unwrap(), "a/b");
        assert_eq!((b.target.len(), b.unexpected.len()), (1, 2));
        assert!(render(&parse(t).unwrap(), &b).contains("WARNING"));
    }

    #[test]
    fn leading_warnings_are_kept() {
        let t = format!(" * IMPORTANT: 2 news items need reading for repository 'gentoo'.\n{OK}");
        let p = parse(&t).unwrap();
        assert!(p.warnings.iter().any(|w| w.contains("news items")));
        assert!(render(&p, &bucket(&p, "media-libs/mesa")).contains("note:  * IMPORTANT"));
    }

    #[test]
    fn truncated_or_empty_is_an_error_with_raw_text() {
        let e = parse("[ebuild   R   media-libs/mesa-24.1.0").unwrap_err();
        assert!(e.raw.contains("mesa") && e.reason.contains("truncated"));
        assert!(parse("Nothing to merge.\n").is_err());
        // Portage 3.0.83 on an up-to-date system (real output)
        let p = parse("These are the packages that would be merged, in order:\n\nCalculating dependencies ... done!\n\nTotal: 0 packages, Size of downloads: 0 KiB\n").unwrap();
        assert!(p.entries.is_empty() && p.complete);
        assert!(parse("[ebuild   R    ] \n").is_err());
        assert!(parse("[ebuild   R    ] noversion/pkg\n").is_err());
    }
}
