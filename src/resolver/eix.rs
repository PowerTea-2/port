//! PackageSource backed by the real `eix` binary (XML output only).
use super::{PackageSource, SearchMode};
use crate::backend::eix::{parse_xml, regex_escape, Candidate};
use crate::errors::PortError;
use crate::runner::executor::Executor;

pub struct EixSource<'a> {
    pub exec: &'a Executor,
}

pub fn build_args(query: &str, mode: SearchMode) -> Vec<String> {
    let mut a = vec!["--xml".to_string()];
    match mode {
        SearchMode::Substring => {
            a.push("-s".into());
            a.push(regex_escape(query));
        }
        SearchMode::Exact => {
            a.extend(["-s".into(), "-e".into(), query.to_string()]);
        }
        SearchMode::Fuzzy(_) => {
            // eix's -f takes no "=N" form; its default distance is 2.
            // port re-checks the configured distance itself when ranking.
            a.extend(["-f".into(), "-s".into(), query.to_string()]);
        }
        SearchMode::Atom => {
            a.extend(["-A".into(), "-e".into(), query.to_string()]);
        }
    }
    a
}

impl PackageSource for EixSource<'_> {
    /// One eix process per mode, all at once (each is ~35 ms of mostly start-up and index reading).
    fn search_all(&self, query: &str, modes: &[SearchMode]) -> Vec<Result<Vec<Candidate>, PortError>> {
        std::thread::scope(|sc| {
            let handles: Vec<_> = modes.iter().map(|m| sc.spawn(move || self.search(query, *m))).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(PortError::Eix("eix search thread failed".into())))).collect()
        })
    }

    fn search(&self, query: &str, mode: SearchMode) -> Result<Vec<Candidate>, PortError> {
        if self.exec.which("eix").is_none() {
            return Err(PortError::eix_missing());
        }
        let r = self
            .exec
            .capture("eix", &build_args(query, mode))
            .map_err(|e| PortError::Eix(e.to_string()))?;
        if r.stdout.contains("<eixdump") || r.stdout.contains("<category") {
            return Ok(parse_xml(&r.stdout));
        }
        // eix exits 1 with no output when nothing matches.
        if r.outcome.code() <= 1 && r.stderr.trim().is_empty() {
            return Ok(Vec::new());
        }
        let msg = r.stderr.trim();
        Err(PortError::Eix(if msg.is_empty() {
            format!("exit code {}", r.outcome.code())
        } else {
            msg.to_string()
        }))
    }
}
