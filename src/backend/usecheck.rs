//! Which installed packages `--newuse` / `--changed-use` would rebuild, decided by Portage's own
//! USE computation (profile, make.conf, package.use, forced and masked flags) for every
//! installed version still in a repository. Runs as one Python process split over a few forked
//! workers, so it costs about a second where `emerge -uDN @world` spends its whole resolution.
use crate::runner::executor::Executor;

/// Same comparison as Portage's `depgraph._reinstall_for_flags`, for the installed version.
const SCRIPT: &str = r#"
import os, sys
mode, jobs = sys.argv[1], max(1, int(sys.argv[2]))
import portage
eroot = portage.settings["EROOT"]
vardb = portage.db[eroot]["vartree"].dbapi
portdb = portage.db[eroot]["porttree"].dbapi
cpvs = sorted(vardb.cpv_all())
keys = [k for k in getattr(portage.config, "_setcpv_aux_keys", ()) if k != "repository"]

def names(iuse):
    return {f.lstrip("+-") for f in iuse.split()}

def check(chunk):
    settings = portage.config(clone=portage.settings)
    out, compared, failed = [], 0, []
    for cpv in chunk:
        try:
            o_iuse, o_use, repo = vardb.aux_get(cpv, ["IUSE", "USE", "repository"])
            src = repo if repo and portdb.findname2(cpv, myrepo=repo)[0] else None
            if src is None and not portdb.cpv_exists(cpv):
                continue
            c_iuse = names(portdb.aux_get(cpv, ["IUSE"], myrepo=src)[0])
            try:
                if not (keys and src):
                    raise LookupError
                meta = dict(zip(keys, portdb.aux_get(cpv, keys, myrepo=src)))
                meta["repository"] = src
                settings.setcpv(cpv, mydb=meta)
            except Exception:
                settings.setcpv(cpv, mydb=portdb)
            c_use = set(settings["PORTAGE_USE"].split())
            forced = set(settings.useforce) | set(settings.usemask)
        except Exception as e:
            failed.append("%s: %s" % (cpv, e))
            continue
        compared += 1
        o_iuse, o_use = names(o_iuse), set(o_use.split())
        was, now = o_iuse & o_use, c_iuse & c_use
        flags = [("+" if f in now else "-") + f for f in sorted(was ^ now) if f != "test"]
        if mode == "newuse":
            flags += [("iuse+" if f in c_iuse else "iuse-") + f for f in sorted((o_iuse ^ c_iuse) - forced) if f != "test"]
        if flags:
            out.append(str(cpv) + "\t" + " ".join(flags))
    return out, compared, failed

chunks = [cpvs[i::jobs] for i in range(jobs)]
if jobs == 1:
    results = [check(cpvs)]
else:
    import multiprocessing
    with multiprocessing.get_context("fork").Pool(jobs) as pool:
        results = pool.map(check, chunks)
compared, failed = 0, []
for lines, c, f in results:
    for line in lines:
        print(line)
    compared += c
    failed += f
for f in failed[:3]:
    print("FAILED\t" + f.replace("\n", " "))
print("END", len(cpvs), compared, len(failed))
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `--newuse`: flags added to or removed from IUSE count too.
    NewUse,
    /// `--changed-use`: only flags that were turned on or off.
    ChangedUse,
}

/// One installed package Portage would rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rebuild {
    /// `cat/pf`
    pub cpf: String,
    /// Flags now on (`+x`) or off (`-x`).
    pub use_changed: Vec<String>,
    /// Flags added to (`+x`) or removed from (`-x`) the ebuild's IUSE.
    pub iuse_changed: Vec<String>,
}

impl Rebuild {
    pub fn detail(&self) -> String {
        let mut parts = Vec::new();
        if !self.use_changed.is_empty() {
            parts.push(format!("USE {}", self.use_changed.join(" ")));
        }
        if !self.iuse_changed.is_empty() {
            parts.push(format!("IUSE {}", self.iuse_changed.join(" ")));
        }
        parts.join("; ")
    }
}

/// What the helper found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub installed: usize,
    /// Installed versions still in a repository, compared.
    pub compared: usize,
    /// Installed versions Portage could not compute USE for.
    pub failed: usize,
    /// The first few of those, with Portage's error.
    pub errors: Vec<String>,
    pub rebuilds: Vec<Rebuild>,
}

/// Parses the helper's output; `None` unless it ran to its last line.
pub fn parse(out: &str) -> Option<Report> {
    let mut rep = Report::default();
    for l in out.lines() {
        if let Some(end) = l.strip_prefix("END ") {
            let n: Vec<usize> = end.split_whitespace().map(str::parse).collect::<Result<_, _>>().ok()?;
            let [installed, compared, failed] = n[..] else { return None };
            return Some(Report { installed, compared, failed, ..rep });
        }
        if let Some(e) = l.strip_prefix("FAILED\t") {
            rep.errors.push(e.to_string());
            continue;
        }
        let Some((cpf, flags)) = l.split_once('\t') else { continue };
        let mut r = Rebuild { cpf: cpf.to_string(), use_changed: Vec::new(), iuse_changed: Vec::new() };
        for f in flags.split_whitespace() {
            match f.strip_prefix("iuse") {
                Some(i) => r.iuse_changed.push(i.to_string()),
                None => r.use_changed.push(f.to_string()),
            }
        }
        rep.rebuilds.push(r);
    }
    None
}

/// Runs the check: `Err` says why it could not (no Python, Portage not importable, timeout, or
/// Portage failing for most packages, so that an empty answer is never taken for "nothing").
pub fn run(exec: &Executor, mode: Mode, jobs: usize) -> Result<Report, String> {
    let m = if mode == Mode::NewUse { "newuse" } else { "changed-use" };
    let args = vec!["-c".to_string(), SCRIPT.to_string(), m.to_string(), jobs.max(1).to_string()];
    let r = exec.capture_timeout("python3", &args, std::time::Duration::from_secs(120)).map_err(|e| e.to_string())?;
    if !r.outcome.success() {
        let last = r.stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("failed").trim().to_string();
        return Err(last);
    }
    let rep = parse(&r.stdout).ok_or_else(|| "no result".to_string())?;
    if rep.failed * 2 > rep.compared + rep.failed {
        return Err(format!("Portage failed for {} of {} packages: {}", rep.failed, rep.compared + rep.failed, rep.errors.first().map_or("", String::as_str)));
    }
    Ok(rep)
}

/// Workers for the check: one per two CPUs, at most 8.
pub fn workers() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get()).div_ceil(2).clamp(1, 8)
}
