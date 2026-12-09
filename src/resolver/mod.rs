pub mod eix;
pub mod matching;
pub mod selection;
pub mod validate;
pub use validate::validate_query;

use crate::backend::eix::Candidate;
use crate::backend::vdb::InstalledPkg;
use crate::errors::PortError;
use matching::{decide, rank, Decision, MatchKind, Ranked};
use selection::{choose, Prompter, Selection};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SearchMode {
    Substring,
    Exact,
    Fuzzy(u8),
    Atom,
}

pub trait PackageSource {
    fn search(&self, query: &str, mode: SearchMode) -> Result<Vec<Candidate>, PortError>;
    /// Several searches; sources backed by a subprocess may run them concurrently.
    fn search_all(&self, query: &str, modes: &[SearchMode]) -> Vec<Result<Vec<Candidate>, PortError>> {
        modes.iter().map(|m| self.search(query, *m)).collect()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ResolverOptions {
    pub fuzzy: bool,
    pub distance: u8,
    pub auto_select_exact: bool,
}

impl ResolverOptions {
    pub fn from_config(c: &crate::config::ResolverConfig) -> Self {
        Self {
            fuzzy: c.fuzzy_matching,
            distance: c.fuzzy_distance,
            auto_select_exact: c.auto_select_exact,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Resolution {
    /// Category-qualified atom, version atom or set: handed to Portage untouched.
    Passthrough(String),
    Resolved(Candidate, MatchKind),
    Ambiguous(Vec<Ranked>),
    NoMatch { suggestions: Vec<Candidate> },
}

/// Anything already shaped like a Portage atom or set is never fuzzy-resolved.
pub fn is_atom(q: &str) -> bool {
    q.starts_with(|c: char| "=<>~!@".contains(c)) || q.contains('/')
}

pub fn fill_installed(cands: &mut [Candidate], installed: &[InstalledPkg]) {
    let mut by: std::collections::HashMap<(&str, &str), Vec<String>> = std::collections::HashMap::new();
    for p in installed {
        by.entry((p.category.as_str(), p.name.as_str())).or_default().push(p.version.clone());
    }
    for c in cands {
        c.installed = by.get(&(c.category.as_str(), c.name.as_str())).cloned().unwrap_or_default();
    }
}

/// Installed packages as candidates (used for removal and info).
pub struct VdbSource<'a> {
    pub installed: &'a [InstalledPkg],
}

impl PackageSource for VdbSource<'_> {
    fn search(&self, _q: &str, _m: SearchMode) -> Result<Vec<Candidate>, PortError> {
        let mut map: Vec<Candidate> = Vec::new();
        let mut at: std::collections::HashMap<(&str, &str), usize> = std::collections::HashMap::new();
        for p in self.installed {
            match at.get(&(p.category.as_str(), p.name.as_str())) {
                Some(&i) => map[i].installed.push(p.version.clone()),
                None => {
                    at.insert((p.category.as_str(), p.name.as_str()), map.len());
                    map.push(Candidate { category: p.category.clone(), name: p.name.clone(), installed: vec![p.version.clone()], ..Default::default() });
                }
            }
        }
        Ok(map)
    }
}

pub fn merge(into: &mut Vec<Candidate>, more: Vec<Candidate>) {
    let mut seen: std::collections::HashSet<(String, String)> = into.iter().map(|x| (x.category.clone(), x.name.clone())).collect();
    for c in more {
        if seen.insert((c.category.clone(), c.name.clone())) {
            into.push(c);
        }
    }
}

/// Collects and ranks candidates for a name query (substring, then fuzzy).
pub fn gather(
    src: &dyn PackageSource,
    installed: &[InstalledPkg],
    query: &str,
    opts: &ResolverOptions,
) -> Result<Vec<Ranked>, PortError> {
    let dist = if opts.fuzzy { opts.distance } else { 0 };
    let modes: Vec<SearchMode> = if dist > 0 { vec![SearchMode::Substring, SearchMode::Fuzzy(dist)] } else { vec![SearchMode::Substring] };
    let mut results = src.search_all(query, &modes).into_iter();
    let mut cands = results.next().unwrap_or_else(|| Ok(Vec::new()))?;
    for r in results {
        merge(&mut cands, r?);
    }
    fill_installed(&mut cands, installed);
    Ok(rank(query, cands, dist as usize))
}

pub fn resolve_query(
    src: &dyn PackageSource,
    installed: &[InstalledPkg],
    query: &str,
    opts: &ResolverOptions,
) -> Result<Resolution, PortError> {
    if is_atom(query) {
        return Ok(Resolution::Passthrough(query.to_string()));
    }
    let dist = if opts.fuzzy { opts.distance } else { 0 };
    let ranked = gather(src, installed, query, opts)?;
    match decide(query, ranked, opts.auto_select_exact) {
        Decision::Resolved(c, k) => Ok(Resolution::Resolved(c, k)),
        Decision::Ambiguous(r) => Ok(Resolution::Ambiguous(r)),
        Decision::None => {
            let mut suggestions = Vec::new();
            if opts.fuzzy {
                let wide = (dist + 2).min(5);
                let mut c = src.search(query, SearchMode::Fuzzy(wide))?;
                fill_installed(&mut c, installed);
                suggestions = rank(query, c, wide as usize)
                    .into_iter()
                    .take(5)
                    .map(|r| r.candidate)
                    .collect();
            }
            Ok(Resolution::NoMatch { suggestions })
        }
    }
}

/// Resolves every query to atoms, asking the user wherever the intent is ambiguous.
pub fn resolve_all(
    src: &dyn PackageSource,
    installed: &[InstalledPkg],
    queries: &[String],
    opts: &ResolverOptions,
    p: &mut dyn Prompter,
) -> Result<Vec<String>, PortError> {
    let mut atoms: Vec<String> = Vec::new();
    // also checks what eix or the vdb returned before it is used
    let push = |a: String, atoms: &mut Vec<String>| -> Result<(), PortError> {
        validate_query(&a)?;
        if !atoms.contains(&a) {
            atoms.push(a);
        }
        Ok(())
    };
    for q in queries {
        let mut query = q.clone();
        loop {
            // nothing that is not Portage's own syntax reaches emerge, a config file or a path
            validate_query(&query)?;
            match resolve_query(src, installed, &query, opts)? {
                Resolution::Passthrough(a) => {
                    push(a, &mut atoms)?;
                    break;
                }
                Resolution::Resolved(c, kind) => {
                    let how = match kind {
                        MatchKind::Exact => "exact match".to_string(),
                        MatchKind::Fuzzy(d) => format!("fuzzy match, distance {d}"),
                        _ => "name match".to_string(),
                    };
                    p.say(&format!("Resolved '{query}' -> {} ({how})", c.atom()));
                    push(c.atom(), &mut atoms)?;
                    break;
                }
                Resolution::Ambiguous(r) => {
                    let cands: Vec<Candidate> = r.into_iter().take(15).map(|x| x.candidate).collect();
                    match choose(p, &query, &cands).map_err(|e| PortError::Selection(e.to_string()))? {
                        Selection::Chosen(list) => {
                            for c in list {
                                push(c.atom(), &mut atoms)?;
                            }
                            break;
                        }
                        Selection::Refine(nq) => query = nq,
                        Selection::Cancel => return Err(PortError::Cancelled),
                    }
                }
                Resolution::NoMatch { suggestions } => {
                    let mut m = format!("No package matches '{query}'.");
                    if suggestions.is_empty() {
                        m.push_str("\nTry a shorter query, or check that the eix index is current (sudo eix-update).");
                    } else {
                        m.push_str("\nClosest names:");
                        for s in &suggestions {
                            m.push_str(&format!("\n  {}", s.atom()));
                        }
                        m.push_str("\nNothing was selected; re-run with one of these atoms.");
                    }
                    p.say(&m);
                    return Err(PortError::NoMatch(query));
                }
            }
        }
    }
    Ok(atoms)
}
