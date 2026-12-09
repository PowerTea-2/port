//! port's own package index: every version in every repository with its slot, keywords, USE
//! flags and visibility, in one binary file, so lookups need no subprocess (eix, portageq).
//!
//! Built from the repositories' metadata cache (`metadata/md5-cache`), or for repositories without
//! one from Portage's generated cache (`/var/cache/edb/dep`) or the ebuild itself. Fresh when the
//! directories and config files it was built from have not changed; queries stat them (~1 ms).
//! A stale index is rebuilt by root, or ignored (callers fall back to eix).
pub mod atom;
pub mod rules;
pub mod version;

use crate::backend::eix::{Candidate, VersionInfo};
use crate::resolver::{PackageSource, SearchMode};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use version::vercmp;

const MAGIC: &[u8; 8] = b"PORTIDX1";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ver {
    pub id: String,
    /// Position in `Header::repos`.
    pub repo: u16,
    pub slot: String,
    pub keywords: String,
    pub iuse: String,
    /// `rules::VISIBLE`, `TESTING`, `NO_KEYWORD` or `MASKED`.
    pub vis: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pkg {
    pub cat: String,
    pub name: String,
    pub desc: String,
    pub home: String,
    /// Ascending by version (then repository order).
    pub versions: Vec<Ver>,
}

impl Pkg {
    pub fn cp(&self) -> String {
        format!("{}/{}", self.cat, self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Header {
    pub repos: Vec<String>,
    /// Every directory the contents were read from, with its mtime (ns).
    pub content: Vec<(String, u64)>,
    /// Every config file the visibility was computed from, with its mtime (ns).
    pub config: Vec<(String, u64)>,
    /// What ACCEPT_KEYWORDS and ARCH were derived from (make.conf mtimes, the profile).
    pub accept_key: String,
    pub accept_keywords: String,
    pub arch: String,
}

// ---------------------------------------------------------------------------------------------
// what to read

/// The repositories and config an index is built from.
#[derive(Debug, Clone)]
pub struct Inputs {
    pub portage_dir: PathBuf,
    /// (name, location), in repos.conf order.
    pub repos: Vec<(String, PathBuf)>,
    pub main_repo: String,
    /// Portage's generated metadata for repositories without a cache (`/var/cache/edb/dep`).
    pub edb_dep: PathBuf,
}

impl Inputs {
    pub fn from_config(cfg: &crate::config::Config) -> Inputs {
        use crate::backend::repos;
        let portage_dir = cfg.paths.etc_dir.join("portage");
        let repos: Vec<(String, PathBuf)> = repos::load(Path::new(repos::DEFAULTS), &portage_dir).into_iter().filter_map(|r| Some((r.name, r.location?))).filter(|(_, l)| l.is_dir()).collect();
        Inputs { portage_dir, repos, main_repo: "gentoo".into(), edb_dep: cfg.paths.edb_dep.clone() }
    }

    fn repo_list(&self) -> Vec<crate::backend::repos::Repo> {
        self.repos.iter().map(|(n, l)| crate::backend::repos::Repo { name: n.clone(), location: Some(l.clone()), sync_type: String::new(), synced: false, auto_sync: false }).collect()
    }

    fn edb_dir(&self, loc: &Path) -> PathBuf {
        self.edb_dep.join(loc.strip_prefix("/").unwrap_or(loc))
    }
}

fn mtime(p: &Path) -> u64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64)
}

fn subdirs(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(p).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    v.sort();
    v
}

fn is_category(name: &str) -> bool {
    (name.contains('-') || name == "virtual") && !name.starts_with('.')
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Directories whose mtimes change when the contents change: a metadata cache's category
/// directories (rsync and git replace files, which updates them), else every package directory.
pub fn content_fingerprint(inp: &Inputs) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut add = |p: &Path| out.push((p.display().to_string(), mtime(p)));
    for (_, loc) in &inp.repos {
        let cache = loc.join("metadata/md5-cache");
        if cache.is_dir() {
            add(&cache);
            for c in subdirs(&cache) {
                add(&c);
            }
            continue;
        }
        add(loc);
        for c in subdirs(loc).into_iter().filter(|c| is_category(&name_of(c))) {
            add(&c);
            for p in subdirs(&c) {
                add(&p);
            }
        }
        let edb = inp.edb_dir(loc);
        add(&edb);
        for c in subdirs(&edb) {
            add(&c);
        }
    }
    out
}

/// make.conf (file or directory) and the profile: what ACCEPT_KEYWORDS and ARCH come from.
fn accept_key(inp: &Inputs) -> String {
    let mut k: Vec<String> = rules::config_files(&inp.portage_dir.join("make.conf")).iter().map(|f| format!("{}={}", f.display(), mtime(f))).collect();
    k.push(std::fs::canonicalize(inp.portage_dir.join("make.profile")).map(|p| p.display().to_string()).unwrap_or_default());
    k.push(std::env::var("ACCEPT_KEYWORDS").unwrap_or_default());
    k.join(";")
}

pub fn config_fingerprint(inp: &Inputs) -> Vec<(String, u64)> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for name in ["package.accept_keywords", "package.keywords", "package.mask", "package.unmask"] {
        let p = inp.portage_dir.join(name);
        paths.push(p.clone());
        paths.extend(rules::config_files(&p));
    }
    for d in crate::backend::profile::dirs(&inp.portage_dir, &inp.repo_list()).unwrap_or_default() {
        paths.extend(rules::config_files(&d.join("package.mask")));
    }
    for (_, loc) in &inp.repos {
        paths.extend(rules::config_files(&loc.join("profiles/package.mask")));
    }
    paths.into_iter().map(|p| (p.display().to_string(), mtime(&p))).collect()
}

// ---------------------------------------------------------------------------------------------
// building

/// The five metadata keys the index keeps, from `KEY=value` lines (md5-cache, edb flat_hash).
#[derive(Default)]
struct Meta {
    desc: String,
    home: String,
    iuse: String,
    keywords: String,
    slot: String,
}

fn parse_meta(text: &str) -> Meta {
    let mut m = Meta::default();
    for l in text.lines() {
        let Some((k, v)) = l.split_once('=') else { continue };
        match k {
            "DESCRIPTION" => m.desc = v.to_string(),
            "HOMEPAGE" => m.home = v.to_string(),
            "IUSE" => m.iuse = v.to_string(),
            "KEYWORDS" => m.keywords = v.to_string(),
            "SLOT" => m.slot = v.to_string(),
            _ => {}
        }
    }
    m
}

/// The same keys from an ebuild's own single-line assignments, when no cache has it.
fn parse_ebuild(text: &str) -> Meta {
    let mut m = Meta { slot: "0".into(), ..Default::default() };
    for l in text.lines() {
        let l = l.trim();
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = v.trim();
        let v = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(v);
        if v.contains('$') {
            continue;
        }
        match k {
            "DESCRIPTION" => m.desc = v.to_string(),
            "HOMEPAGE" => m.home = v.to_string(),
            "IUSE" => m.iuse = v.to_string(),
            "KEYWORDS" => m.keywords = v.to_string(),
            "SLOT" => m.slot = v.to_string(),
            _ => {}
        }
    }
    m
}

type Found = Vec<(String, String, Meta, String)>; // (cat, pn, meta, version)

/// One category of one repository.
fn read_unit(inp: &Inputs, loc: &Path, cat: &str) -> Found {
    let mut out = Vec::new();
    let cache = loc.join("metadata/md5-cache").join(cat);
    if cache.is_dir() {
        for e in std::fs::read_dir(&cache).into_iter().flatten().flatten() {
            let pf = name_of(&e.path());
            let Some((pn, v)) = crate::workflow::autounmask::split_pv(&pf) else { continue };
            let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
            out.push((cat.to_string(), pn.to_string(), parse_meta(&text), v.to_string()));
        }
        return out;
    }
    let edb = inp.edb_dir(loc).join(cat);
    for pdir in subdirs(&loc.join(cat)) {
        let pn = name_of(&pdir);
        for e in std::fs::read_dir(&pdir).into_iter().flatten().flatten() {
            let file = name_of(&e.path());
            let Some(pf) = file.strip_suffix(".ebuild") else { continue };
            let Some((n, v)) = crate::workflow::autounmask::split_pv(pf) else { continue };
            if n != pn {
                continue;
            }
            let meta = match std::fs::read_to_string(edb.join(pf)) {
                Ok(t) => parse_meta(&t),
                Err(_) => parse_ebuild(&std::fs::read_to_string(e.path()).unwrap_or_default()),
            };
            out.push((cat.to_string(), pn.clone(), meta, v.to_string()));
        }
    }
    out
}

/// Reads every repository (categories in parallel), then computes visibility.
pub fn build(inp: &Inputs, accept_keywords: &str, arch: &str) -> (Header, Vec<Pkg>) {
    let mut units: Vec<(usize, String)> = Vec::new();
    for (i, (_, loc)) in inp.repos.iter().enumerate() {
        let cache = loc.join("metadata/md5-cache");
        let base = if cache.is_dir() { cache } else { loc.clone() };
        units.extend(subdirs(&base).iter().map(|p| name_of(p)).filter(|c| is_category(c)).map(|c| (i, c)));
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    let results: Vec<Vec<(usize, Found)>> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((r, cat)) = units.get(i) else { break };
                        mine.push((*r, read_unit(inp, &inp.repos[*r].1, cat)));
                    }
                    mine
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    });
    let mut by_cp: HashMap<(String, String), Pkg> = HashMap::new();
    for (repo, found) in results.into_iter().flatten() {
        for (cat, pn, m, v) in found {
            let p = by_cp.entry((cat.clone(), pn.clone())).or_insert_with(|| Pkg { cat, name: pn, ..Default::default() });
            let newest = p.versions.iter().all(|x| vercmp(&v, &x.id).is_ge());
            if newest || p.desc.is_empty() {
                p.desc = m.desc;
                p.home = m.home;
            }
            p.versions.push(Ver { id: v, repo: repo as u16, slot: m.slot, keywords: m.keywords, iuse: m.iuse, vis: 0 });
        }
    }
    let mut pkgs: Vec<Pkg> = by_cp.into_values().collect();
    pkgs.sort_by(|a, b| (&a.cat, &a.name).cmp(&(&b.cat, &b.name)));
    for p in &mut pkgs {
        p.versions.sort_by(|a, b| vercmp(&a.id, &b.id).then(a.repo.cmp(&b.repo)));
    }
    let header = Header {
        repos: inp.repos.iter().map(|(n, _)| n.clone()).collect(),
        content: content_fingerprint(inp),
        config: Vec::new(),
        accept_key: accept_key(inp),
        accept_keywords: accept_keywords.to_string(),
        arch: arch.to_string(),
    };
    let mut out = (header, pkgs);
    apply_rules(inp, &mut out.0, &mut out.1);
    out
}

/// (Re)computes every version's visibility and records the config it came from.
pub fn apply_rules(inp: &Inputs, h: &mut Header, pkgs: &mut [Pkg]) {
    let profile = crate::backend::profile::dirs(&inp.portage_dir, &inp.repo_list()).unwrap_or_default();
    let r = rules::Rules::load(&inp.portage_dir, &profile, &inp.repos, &inp.main_repo, &h.accept_keywords, &h.arch);
    for p in pkgs.iter_mut() {
        for v in &mut p.versions {
            let repo = h.repos.get(v.repo as usize).map_or("", String::as_str);
            v.vis = r.visibility(&p.cat, &p.name, &v.id, &v.slot, repo, &v.keywords);
        }
    }
    h.config = config_fingerprint(inp);
}

// ---------------------------------------------------------------------------------------------
// file format: magic, header, package count, record offsets, names ("cat/pn\n"), records

struct W(Vec<u8>);
impl W {
    fn u32(&mut self, n: usize) {
        self.0.extend_from_slice(&(n as u32).to_le_bytes());
    }
    fn u64(&mut self, n: u64) {
        self.0.extend_from_slice(&n.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len());
        self.0.extend_from_slice(s.as_bytes());
    }
}

struct R<'a> {
    b: &'a [u8],
    at: usize,
}
impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn u32(&mut self) -> Option<usize> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize)
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn str(&mut self) -> Option<&'a str> {
        let n = self.u32()?;
        std::str::from_utf8(self.take(n)?).ok()
    }
}

fn encode_header(w: &mut W, h: &Header) {
    w.u32(h.repos.len());
    for r in &h.repos {
        w.str(r);
    }
    for list in [&h.content, &h.config] {
        w.u32(list.len());
        for (p, m) in list {
            w.str(p);
            w.u64(*m);
        }
    }
    w.str(&h.accept_key);
    w.str(&h.accept_keywords);
    w.str(&h.arch);
}

fn decode_header(r: &mut R) -> Option<Header> {
    let mut h = Header::default();
    for _ in 0..r.u32()? {
        h.repos.push(r.str()?.to_string());
    }
    for list in [&mut h.content, &mut h.config] {
        for _ in 0..r.u32()? {
            list.push((r.str()?.to_string(), r.u64()?));
        }
    }
    h.accept_key = r.str()?.to_string();
    h.accept_keywords = r.str()?.to_string();
    h.arch = r.str()?.to_string();
    Some(h)
}

pub fn encode(h: &Header, pkgs: &[Pkg]) -> Vec<u8> {
    let mut recs = W(Vec::new());
    let mut offsets = Vec::with_capacity(pkgs.len());
    let mut names = String::new();
    for p in pkgs {
        offsets.push(recs.0.len());
        names.push_str(&p.cat);
        names.push('/');
        names.push_str(&p.name);
        names.push('\n');
        for s in [&p.cat, &p.name, &p.desc, &p.home] {
            recs.str(s);
        }
        recs.u32(p.versions.len());
        for v in &p.versions {
            recs.str(&v.id);
            recs.u32(v.repo as usize);
            recs.str(&v.slot);
            recs.str(&v.keywords);
            recs.str(&v.iuse);
            recs.0.push(v.vis);
        }
    }
    let mut w = W(MAGIC.to_vec());
    encode_header(&mut w, h);
    w.u32(pkgs.len());
    for o in offsets {
        w.u32(o);
    }
    w.str(&names);
    w.0.extend_from_slice(&recs.0);
    w.0
}

/// Writes atomically (temporary file, then rename), readable by everyone.
pub fn save(path: &Path, h: &Header, pkgs: &[Pkg]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).custom_flags(libc::O_NOFOLLOW).open(&tmp)?;
    f.write_all(&encode(h, pkgs))?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// An index file in memory; package records are decoded only when asked for.
pub struct Loaded {
    buf: Vec<u8>,
    pub header: Header,
    offsets: Vec<u32>,
    /// Every "cat/pn\n", validated once.
    text: String,
    /// (start, slash, end) of each "cat/pn" in `text`, sorted like the packages.
    names: Vec<(u32, u32, u32)>,
    records: usize,
}

impl Loaded {
    pub fn from_bytes(buf: Vec<u8>) -> Option<Loaded> {
        if buf.get(..8)? != MAGIC {
            return None;
        }
        let mut r = R { b: &buf, at: 8 };
        let header = decode_header(&mut r)?;
        let n = r.u32()?;
        let mut offsets = Vec::with_capacity(n);
        for _ in 0..n {
            offsets.push(r.u32()? as u32);
        }
        let text = r.str()?.to_string();
        let mut names = Vec::with_capacity(n);
        let (mut s, mut slash) = (0, 0);
        for (i, b) in text.bytes().enumerate() {
            match b {
                b'/' => slash = i,
                b'\n' => {
                    names.push((s as u32, slash.max(s) as u32, i as u32));
                    s = i + 1;
                }
                _ => {}
            }
        }
        if names.len() != n {
            return None;
        }
        let records = r.at;
        Some(Loaded { buf, header, offsets, text, names, records })
    }

    pub fn open(path: &Path) -> Option<Loaded> {
        Loaded::from_bytes(std::fs::read(path).ok()?)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// "cat/pn" of package `i`.
    pub fn name(&self, i: usize) -> &str {
        let (a, _, e) = self.names[i];
        &self.text[a as usize..e as usize]
    }

    /// (category, package name) of package `i`.
    fn split(&self, i: usize) -> (&str, &str) {
        let (a, s, e) = self.names[i];
        (&self.text[a as usize..s as usize], self.text.get(s as usize + 1..e as usize).unwrap_or(""))
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        (0..self.len()).map(|i| self.name(i))
    }

    pub fn find(&self, cp: &str) -> Option<usize> {
        // records are sorted by (cat, pn), which is not plain byte order of "cat/pn"
        let q = cp.split_once('/')?;
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.split(mid).cmp(&q) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    pub fn get(&self, i: usize) -> Option<Pkg> {
        let mut r = R { b: &self.buf, at: self.records + *self.offsets.get(i)? as usize };
        let mut p = Pkg { cat: r.str()?.into(), name: r.str()?.into(), desc: r.str()?.into(), home: r.str()?.into(), versions: Vec::new() };
        for _ in 0..r.u32()? {
            p.versions.push(Ver { id: r.str()?.into(), repo: r.u32()? as u16, slot: r.str()?.into(), keywords: r.str()?.into(), iuse: r.str()?.into(), vis: *r.take(1)?.first()? });
        }
        Some(p)
    }

    pub fn all(&self) -> Vec<Pkg> {
        (0..self.len()).filter_map(|i| self.get(i)).collect()
    }

    pub fn candidate(&self, i: usize) -> Option<Candidate> {
        let p = self.get(i)?;
        let repo = |r: u16| self.header.repos.get(r as usize).cloned().unwrap_or_default();
        Some(Candidate {
            category: p.cat,
            name: p.name,
            description: p.desc,
            homepage: p.home,
            versions: p
                .versions
                .into_iter()
                .map(|v| {
                    let masks = match v.vis {
                        rules::TESTING => vec!["keyword".to_string()],
                        rules::NO_KEYWORD => vec!["missing_keyword".to_string()],
                        _ => Vec::new(),
                    };
                    VersionInfo { repository: repo(v.repo), slot: v.slot, keywords: v.keywords, masked: v.vis == rules::MASKED, masks, iuse: v.iuse.split_whitespace().map(String::from).collect(), id: v.id }
                })
                .collect(),
            installed: Vec::new(),
        })
    }
}

/// ASCII case-insensitive substring test without allocating (package names are ASCII).
fn contains_nocase(hay: &str, needle: &str) -> bool {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

impl PackageSource for Loaded {
    fn search(&self, query: &str, mode: SearchMode) -> Result<Vec<Candidate>, crate::errors::PortError> {
        let q = query.to_ascii_lowercase();
        let hit = |i: usize| -> bool {
            let name = self.split(i).1;
            match mode {
                SearchMode::Substring => contains_nocase(name, &q),
                SearchMode::Exact => name.eq_ignore_ascii_case(&q),
                SearchMode::Atom if q.contains('/') => self.name(i).eq_ignore_ascii_case(&q),
                SearchMode::Atom => name.eq_ignore_ascii_case(&q),
                SearchMode::Fuzzy(d) => {
                    let d = usize::from(d.max(1));
                    // the distance is at least the length difference: most names never get here
                    name.len().abs_diff(q.len()) <= d && crate::resolver::matching::levenshtein_nocase(name, &q) <= d
                }
            }
        };
        Ok((0..self.len()).filter(|&i| hit(i)).filter_map(|i| self.candidate(i)).collect())
    }
}

// ---------------------------------------------------------------------------------------------
// using it

/// ACCEPT_KEYWORDS and ARCH as Portage computes them (profile + make.conf + environment).
pub fn accept_from_portageq(exec: &crate::runner::executor::Executor) -> Option<(String, String)> {
    let r = exec.capture("portageq", &["envvar".into(), "-v".into(), "ACCEPT_KEYWORDS".into(), "ARCH".into()]).ok().filter(|r| r.outcome.success())?;
    let get = |k: &str| r.stdout.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).map(|v| v.trim().trim_matches('"').to_string());
    let (a, arch) = (get("ACCEPT_KEYWORDS")?, get("ARCH")?);
    (!arch.is_empty()).then_some((a, arch))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Fresh,
    /// The repositories are unchanged; a config file that decides visibility changed.
    ConfigChanged,
    Stale,
}

pub fn freshness(h: &Header, inp: &Inputs) -> Freshness {
    if h.repos != inp.repos.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>() || h.content != content_fingerprint(inp) || h.accept_key != accept_key(inp) {
        return Freshness::Stale;
    }
    if h.config != config_fingerprint(inp) {
        return Freshness::ConfigChanged;
    }
    Freshness::Fresh
}

/// Builds (or refreshes) the index at `path`. Returns the package and version counts.
pub fn refresh(cfg: &crate::config::Config, exec: &crate::runner::executor::Executor, path: &Path) -> Result<(usize, usize), String> {
    let inp = Inputs::from_config(cfg);
    let old = Loaded::open(path);
    let (a, arch) = match old.as_ref().filter(|o| o.header.accept_key == accept_key(&inp)) {
        Some(o) => (o.header.accept_keywords.clone(), o.header.arch.clone()),
        None => accept_from_portageq(exec).ok_or("portageq could not tell ACCEPT_KEYWORDS and ARCH")?,
    };
    let (h, pkgs) = match old {
        Some(o) if freshness(&o.header, &inp) == Freshness::ConfigChanged => {
            let mut h = o.header.clone();
            let mut pkgs = o.all();
            apply_rules(&inp, &mut h, &mut pkgs);
            (h, pkgs)
        }
        _ => build(&inp, &a, &arch),
    };
    save(path, &h, &pkgs).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok((pkgs.len(), pkgs.iter().map(|p| p.versions.len()).sum()))
}

/// The index when it can be trusted now: fresh, or fresh but for visibility (recomputed in
/// memory, and saved when this process may write it). A stale index is rebuilt when this process
/// may write it (root), else None: callers fall back to eix.
pub fn open_fresh(cfg: &crate::config::Config, exec: &crate::runner::executor::Executor, euid: u32) -> Option<Loaded> {
    let path = cfg.paths.index.as_ref()?;
    let inp = Inputs::from_config(cfg);
    let writable = euid == 0 && !crate::commands::dry_run();
    let l = Loaded::open(path);
    match l.as_ref().map(|l| freshness(&l.header, &inp)) {
        Some(Freshness::Fresh) => l,
        Some(Freshness::ConfigChanged) => {
            let l = l?;
            let mut h = l.header.clone();
            let mut pkgs = l.all();
            apply_rules(&inp, &mut h, &mut pkgs);
            if writable {
                let _ = save(path, &h, &pkgs);
            }
            Loaded::from_bytes(encode(&h, &pkgs))
        }
        _ if writable && !inp.repos.is_empty() => {
            refresh(cfg, exec, path).ok()?;
            Loaded::open(path)
        }
        _ => None,
    }
}

/// One package a fast update upgrades, decided from the index alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// `cat/pn:slot`, or `cat/pn` for a @world entry whose newest version is in a new slot.
    pub atom: String,
    pub installed: String,
    pub available: String,
}

/// What `emerge --update --deep @world` would upgrade by version, without asking Portage: for every
/// installed slot, the newest visible version in that slot when it is newer (`cat/pn:slot`); for
/// every plain `cat/pn` in @world, its newest visible version when that is in a slot not
/// installed and newer than everything installed (`cat/pn`). USE changes are not looked at.
pub fn update_targets(l: &Loaded, installed: &[crate::backend::vdb::InstalledPkg], world: &[String]) -> Vec<Target> {
    use std::collections::BTreeMap;
    let mut by_cp: BTreeMap<String, Vec<&crate::backend::vdb::InstalledPkg>> = BTreeMap::new();
    for p in installed {
        by_cp.entry(p.atom()).or_default().push(p);
    }
    let main = |s: &str| s.split('/').next().unwrap_or("").to_string();
    let mut out: Vec<Target> = Vec::new();
    let pkg_of = |cp: &str| l.find(cp).and_then(|i| l.get(i));
    for (cp, inst) in &by_cp {
        let Some(pkg) = pkg_of(cp) else { continue };
        let visible: Vec<&Ver> = pkg.versions.iter().filter(|v| v.vis == rules::VISIBLE).collect();
        for p in inst {
            // versions are sorted oldest first
            let Some(best) = visible.iter().rev().find(|v| p.slot.is_empty() || main(&v.slot) == p.slot) else { continue };
            if vercmp(&best.id, &p.version).is_gt() && !inst.iter().any(|q| q.version == best.id) {
                let atom = if p.slot.is_empty() { cp.clone() } else { format!("{cp}:{}", p.slot) };
                if !out.iter().any(|t| t.atom == atom) {
                    out.push(Target { atom, installed: p.version.clone(), available: best.id.clone() });
                }
            }
        }
    }
    for w in world {
        let plain = w.split_once('/').is_some_and(|(c, n)| !c.is_empty() && !n.is_empty() && !w.contains(|ch: char| "<>=~:[@*!".contains(ch)));
        if !plain {
            continue;
        }
        let Some(pkg) = pkg_of(w) else { continue };
        let Some(best) = pkg.versions.iter().rev().find(|v| v.vis == rules::VISIBLE) else { continue };
        let inst = by_cp.get(w.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        let newest = inst.iter().map(|p| p.version.as_str()).max_by(|a, b| vercmp(a, b));
        let new_slot = !inst.iter().any(|p| p.slot.is_empty() || p.slot == main(&best.slot));
        if new_slot && newest.is_none_or(|n| vercmp(&best.id, n).is_gt()) && !out.iter().any(|t| t.atom == *w) {
            out.push(Target { atom: w.clone(), installed: newest.unwrap_or("-").to_string(), available: best.id.clone() });
        }
    }
    out
}

/// Installed packages as candidates with every version the index knows (for `port updates`).
pub fn installed_candidates(l: &Loaded, installed: &[crate::backend::vdb::InstalledPkg]) -> Vec<Candidate> {
    let mut cps: Vec<String> = installed.iter().map(|p| p.atom()).collect();
    cps.dedup();
    let mut out: Vec<Candidate> = cps.iter().filter_map(|cp| l.find(cp)).filter_map(|i| l.candidate(i)).collect();
    crate::resolver::fill_installed(&mut out, installed);
    out
}
