//! eix integration: XML output parsing and index staleness checks.
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VersionInfo {
    pub id: String,
    pub repository: String,
    pub slot: String,
    pub keywords: String,
    /// Hard-masked (package.mask, profile, ...): not installable without an unmask.
    pub masked: bool,
    /// `<mask type="..."/>` children of the version (eix 0.36+ XML), e.g. `keyword`, `missing_keyword`.
    pub masks: Vec<String>,
}

/// How available a version is for this system, from eix's mask elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Visibility {
    /// No mask: installable as is.
    Visible,
    /// Masked only by a testing keyword (`~arch`).
    Testing,
    /// No keyword for this arch at all (`**`, typically live ebuilds).
    NoKeyword,
    /// package.mask / profile mask.
    Masked,
}

impl VersionInfo {
    pub fn visibility(&self) -> Visibility {
        if self.masked {
            return Visibility::Masked;
        }
        let mut v = Visibility::Visible;
        for m in &self.masks {
            let this = match m.as_str() {
                "keyword" | "alien_unstable" | "minus_unstable" => Visibility::Testing,
                "missing_keyword" | "alien_stable" | "minus_keyword" | "minus_asterisk" => Visibility::NoKeyword,
                _ => Visibility::Masked,
            };
            v = v.max(this);
        }
        v
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Candidate {
    pub category: String,
    pub name: String,
    pub description: String,
    pub homepage: String,
    pub versions: Vec<VersionInfo>,
    /// Installed versions (filled from the vdb).
    pub installed: Vec<String>,
}

impl Candidate {
    pub fn atom(&self) -> String {
        format!("{}/{}", self.category, self.name)
    }

    /// Newest installable version, else newest testing one, else newest without hard mask, else newest.
    pub fn best_version(&self) -> Option<&VersionInfo> {
        [Visibility::Visible, Visibility::Testing, Visibility::NoKeyword]
            .iter()
            .find_map(|want| self.versions.iter().rev().find(|v| v.visibility() == *want))
            .or_else(|| self.versions.last())
    }

    /// What the best version needs: `available` (installable as is; real eix XML has no keywords
    /// attribute, so whether that means stable or testing depends on your ACCEPT_KEYWORDS),
    /// `stable`/`testing (~arch)` when keywords are known, or the mask that stands in the way.
    pub fn status(&self) -> String {
        let Some(v) = self.best_version() else { return "unknown".into() };
        match v.visibility() {
            Visibility::Testing => "testing (~arch)".into(),
            Visibility::NoKeyword => "no keywords (**)".into(),
            Visibility::Masked => "masked".into(),
            Visibility::Visible if v.keywords.split_whitespace().any(|k| k.starts_with('~')) => "testing (~arch)".into(),
            Visibility::Visible if !v.keywords.trim().is_empty() => "stable".into(),
            Visibility::Visible => "available".into(),
        }
    }

    pub fn is_installed(&self) -> bool {
        !self.installed.is_empty()
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parse_attrs(tag: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let b = tag.as_bytes();
    let mut i = 0;
    while i < b.len() {
        // find '='
        let Some(eq) = tag[i..].find('=') else { break };
        let eq = i + eq;
        let key_start = tag[..eq]
            .rfind(|c: char| c.is_whitespace())
            .map(|p| p + 1)
            .unwrap_or(0);
        let key = tag[key_start..eq].trim().to_string();
        let rest = &tag[eq + 1..];
        let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            i = eq + 1;
            continue;
        };
        let Some(end) = rest[1..].find(q) else { break };
        map.insert(key, unescape(&rest[1..1 + end]));
        i = eq + 1 + 1 + end + 1;
    }
    map
}

/// Parses `eix --xml` output. Tolerant: unknown tags and attributes are ignored.
pub fn parse_xml(xml: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut category = String::new();
    let mut cur: Option<Candidate> = None;
    let mut text_target: Option<&'static str> = None;
    let mut text = String::new();
    let mut in_version = false;
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        if text_target.is_some() {
            text.push_str(&rest[..lt]);
        }
        rest = &rest[lt..];
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        if let Some(close) = tag.strip_prefix('/') {
            match close.trim() {
                "category" => category.clear(),
                "version" => in_version = false,
                "package" => {
                    if let Some(c) = cur.take() {
                        out.push(c);
                    }
                }
                "description" | "homepage" => {
                    if let (Some(c), Some(t)) = (cur.as_mut(), text_target) {
                        let v = unescape(text.trim());
                        if t == "description" {
                            c.description = v;
                        } else {
                            c.homepage = v;
                        }
                    }
                    text_target = None;
                    text.clear();
                }
                _ => {}
            }
            continue;
        }
        let self_closing = tag.ends_with('/');
        let body = tag.trim_end_matches('/');
        let (name, attrs_src) = match body.find(char::is_whitespace) {
            Some(p) => (&body[..p], &body[p..]),
            None => (body, ""),
        };
        match name {
            "category" => category = parse_attrs(attrs_src).remove("name").unwrap_or_default(),
            "package" => {
                if let Some(c) = cur.take() {
                    out.push(c);
                }
                cur = Some(Candidate {
                    category: category.clone(),
                    name: parse_attrs(attrs_src).remove("name").unwrap_or_default(),
                    ..Default::default()
                });
                if self_closing {
                    out.extend(cur.take());
                }
            }
            "description" | "homepage" if !self_closing => {
                text_target = Some(if name == "description" { "description" } else { "homepage" });
                text.clear();
            }
            "version" => {
                if let Some(c) = cur.as_mut() {
                    let mut a = parse_attrs(attrs_src);
                    let masked = ["masked", "mask", "masks"]
                        .iter()
                        .any(|k| a.get(*k).map_or(false, |v| !v.is_empty() && v != "0" && v != "false"));
                    c.versions.push(VersionInfo {
                        id: a.remove("id").unwrap_or_default(),
                        repository: a
                            .remove("repository")
                            .or_else(|| a.remove("overlay"))
                            // eix omits the attribute for the main tree
                            .unwrap_or_else(|| "gentoo".into()),
                        slot: a.remove("slot").unwrap_or_default(),
                        keywords: a.remove("keywords").unwrap_or_default(),
                        masked,
                        masks: Vec::new(),
                    });
                    in_version = !self_closing;
                }
            }
            "mask" if in_version => {
                if let Some(v) = cur.as_mut().and_then(|c| c.versions.last_mut()) {
                    v.masks.push(parse_attrs(attrs_src).remove("type").unwrap_or_else(|| "unknown".into()));
                }
            }
            _ => {}
        }
    }
    if let Some(c) = cur.take() {
        out.push(c);
    }
    out.retain(|c| !c.category.is_empty() && !c.name.is_empty());
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum IndexState {
    Fresh,
    Stale { repo: String },
    Missing,
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The eix index is stale when any repository was synced after it was built.
pub fn index_state(cache: &Path, repos_dir: &Path) -> IndexState {
    let Some(built) = mtime(cache) else {
        return IndexState::Missing;
    };
    let Ok(entries) = std::fs::read_dir(repos_dir) else {
        return IndexState::Fresh;
    };
    for e in entries.flatten() {
        let md = e.path().join("metadata");
        let synced = ["timestamp.chk", "timestamp"]
            .iter()
            .filter_map(|f| mtime(&md.join(f)))
            .max();
        if let Some(s) = synced {
            if s > built + std::time::Duration::from_secs(1) {
                return IndexState::Stale {
                    repo: e.file_name().to_string_lossy().into_owned(),
                };
            }
        }
    }
    IndexState::Fresh
}

pub fn stale_hint(state: &IndexState) -> Option<String> {
    match state {
        IndexState::Fresh => None,
        IndexState::Missing => Some(
            "The eix index does not exist. Build it with:  sudo eix-update".into(),
        ),
        IndexState::Stale { repo } => Some(format!(
            "The eix index is older than the last sync of '{repo}'; results may be outdated. Refresh with:  sudo eix-update  (or sudo port sync)"
        )),
    }
}

pub fn regex_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const SAMPLE: &str = r#"<?xml version="1.0"?>
<eixdump version="2">
<category name="app-editors">
<package name="neovim">
<description>Vim-fork focused on extensibility &amp; usability</description>
<homepage>https://neovim.io/</homepage>
<version id="0.9.5" keywords="amd64" repository="gentoo"/>
<version id="0.10.0" keywords="~amd64" repository="gentoo"/>
</package>
<package name="vim">
<description>Vim, an improved vi-style text editor</description>
<version id="9.1.0" keywords="amd64" repository="gentoo"/>
</package>
</category>
</eixdump>"#;

    #[test]
    fn parses_packages() {
        let c = parse_xml(SAMPLE);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].atom(), "app-editors/neovim");
        assert!(c[0].description.contains("& usability"));
        assert_eq!(c[0].versions.len(), 2);
        assert_eq!(c[0].best_version().unwrap().id, "0.10.0");
        assert_eq!(c[0].status(), "testing (~arch)");
        assert_eq!(c[1].status(), "stable");
        assert_eq!(c[1].versions[0].repository, "gentoo");
    }

    #[test]
    fn empty_and_garbage() {
        assert!(parse_xml("").is_empty());
        assert!(parse_xml("<eixdump></eixdump>").is_empty());
        assert!(parse_xml("<<<").is_empty());
    }

    #[test]
    fn staleness() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("portage.eix");
        let repos = d.path().join("repos");
        let md = repos.join("gentoo/metadata");
        std::fs::create_dir_all(&md).unwrap();
        assert_eq!(index_state(&cache, &repos), IndexState::Missing);
        std::fs::write(&cache, "x").unwrap();
        let chk = md.join("timestamp.chk");
        std::fs::write(&chk, "x").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&cache).unwrap().set_modified(old).unwrap();
        assert_eq!(index_state(&cache, &repos), IndexState::Stale { repo: "gentoo".into() });
        assert!(stale_hint(&IndexState::Stale { repo: "gentoo".into() }).unwrap().contains("eix-update"));
        let now = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(&cache).unwrap().set_modified(now).unwrap();
        assert_eq!(index_state(&cache, &repos), IndexState::Fresh);
    }

    #[test]
    fn escapes_regex() {
        assert_eq!(regex_escape("gtk+"), "gtk\\+");
    }

    #[test]
    fn mask_elements_of_eix_0_36_xml() {
        let xml = r#"<eixdump version="16"><category name="app-editors"><package name="vim"><description>V</description>
<version id="9.1" EAPI="8"></version>
<version id="9.2" EAPI="8" repository="gentoo"><mask type="keyword"/></version>
<version id="9999" EAPI="8"><mask type="missing_keyword"/></version>
</package><package name="old"><version id="1" repository="guru"><mask type="profile"/></version></package>
<package name="live"><version id="9999"><mask type="missing_keyword"/></version></package></category></eixdump>"#;
        let c = parse_xml(xml);
        assert_eq!(c.len(), 3);
        let vis: Vec<Visibility> = c[0].versions.iter().map(|v| v.visibility()).collect();
        assert_eq!(vis, [Visibility::Visible, Visibility::Testing, Visibility::NoKeyword]);
        assert_eq!(c[0].versions[0].repository, "gentoo", "main tree has no repository attribute");
        assert_eq!(c[0].best_version().unwrap().id, "9.1");
        assert_eq!(c[0].status(), "available");
        assert_eq!((c[1].status().as_str(), c[1].versions[0].repository.as_str()), ("masked", "guru"));
        assert_eq!(c[2].status(), "no keywords (**)");
    }
}
