//! Numbered selection ("1", "1,2,3") shared by menus and package pickers.
use crate::backend::eix::Candidate;
use crate::errors::PortError;
use std::io::{BufRead, Write};

/// Parses comma/space separated 1-based numbers, preserving entry order.
pub fn parse_selection(input: &str, max: usize, allow_duplicates: bool) -> Result<Vec<usize>, PortError> {
    let mut out = Vec::new();
    let cleaned = input.trim();
    if cleaned.is_empty() {
        return Err(PortError::Selection("nothing selected".into()));
    }
    for tok in cleaned.split(|c: char| c == ',' || c.is_whitespace()).filter(|t| !t.is_empty()) {
        let n: usize = tok
            .parse()
            .map_err(|_| PortError::Selection(format!("'{tok}' is not a number")))?;
        if n == 0 || n > max {
            return Err(PortError::Selection(format!("{n} is out of range 1-{max}")));
        }
        if !allow_duplicates && out.contains(&n) {
            continue;
        }
        out.push(n);
    }
    Ok(out)
}

pub trait Prompter {
    fn ask(&mut self, prompt: &str) -> std::io::Result<Option<String>>;
    fn say(&mut self, text: &str);
}

/// A yes/no question whose default is no: only `y` or `yes` (any case) count as yes; Enter, end of
/// input and anything else are no.
pub fn confirm(p: &mut dyn Prompter, question: &str) -> std::io::Result<bool> {
    Ok(p.ask(question)?.is_some_and(|a| matches!(a.trim().to_lowercase().as_str(), "y" | "yes")))
}

pub struct StdioPrompter;

impl Prompter for StdioPrompter {
    fn ask(&mut self, prompt: &str) -> std::io::Result<Option<String>> {
        let mut out = std::io::stdout();
        write!(out, "{prompt}")?;
        out.flush()?;
        let mut line = String::new();
        let n = std::io::stdin().lock().read_line(&mut line)?;
        Ok(if n == 0 { None } else { Some(line.trim().to_string()) })
    }
    fn say(&mut self, text: &str) {
        println!("{text}");
    }
}

#[derive(Debug)]
pub enum Selection {
    Chosen(Vec<Candidate>),
    Cancel,
    Refine(String),
}

pub fn render_candidates(query: &str, cands: &[Candidate]) -> String {
    let mut s = format!("PORT / PACKAGE RESOLVER\n\nSearch query: {query}\n\nFound {} matching package{}:\n\n", cands.len(), if cands.len() == 1 { "" } else { "s" });
    for (i, c) in cands.iter().enumerate() {
        let inst = if c.is_installed() { format!("Yes ({})", c.installed.join(", ")) } else { "No".into() };
        s.push_str(&format!("  {:>2}. {}\n", i + 1, c.atom()));
        if !c.description.is_empty() {
            s.push_str(&format!("      {}\n", c.description));
        }
        let ver = c.best_version().map(|v| v.id.clone()).unwrap_or_else(|| "-".into());
        let repo = c.best_version().map(|v| v.repository.clone()).filter(|r| !r.is_empty());
        s.push_str(&format!(
            "      Version: {ver}  Status: {}{}  Installed: {inst}\n",
            c.status(),
            repo.map(|r| format!("  Repo: {r}")).unwrap_or_default()
        ));
    }
    s
}

pub fn choose(p: &mut dyn Prompter, query: &str, cands: &[Candidate]) -> std::io::Result<Selection> {
    p.say(&render_candidates(query, cands));
    p.say("Enter numbers (e.g. 1 or 1,2,3), 'r' to refine the query, 'q' to cancel.");
    loop {
        let Some(line) = p.ask("Select:\n> ")? else {
            return Ok(Selection::Cancel);
        };
        let l = line.trim();
        match l {
            "" | "q" | "Q" | "c" | "cancel" => return Ok(Selection::Cancel),
            "r" | "R" => {
                return Ok(match p.ask("New query: ")? {
                    Some(q) if !q.trim().is_empty() => Selection::Refine(q.trim().to_string()),
                    _ => Selection::Cancel,
                })
            }
            _ => {}
        }
        match parse_selection(l, cands.len(), false) {
            Ok(ix) => return Ok(Selection::Chosen(ix.into_iter().map(|i| cands[i - 1].clone()).collect())),
            Err(e) => p.say(&format!("{e}")),
        }
    }
}

#[cfg(test)]
pub struct Scripted {
    pub answers: std::collections::VecDeque<String>,
    pub said: Vec<String>,
}
#[cfg(test)]
impl Prompter for Scripted {
    fn ask(&mut self, _p: &str) -> std::io::Result<Option<String>> {
        Ok(self.answers.pop_front())
    }
    fn say(&mut self, t: &str) {
        self.said.push(t.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lists() {
        assert_eq!(parse_selection("1", 3, false).unwrap(), vec![1]);
        assert_eq!(parse_selection("1,2,3", 3, false).unwrap(), vec![1, 2, 3]);
        assert_eq!(parse_selection("3, 1", 3, false).unwrap(), vec![3, 1]);
        assert_eq!(parse_selection("2 2", 3, false).unwrap(), vec![2]);
        assert_eq!(parse_selection("2,2", 3, true).unwrap(), vec![2, 2]);
    }

    #[test]
    fn rejects_bad() {
        assert!(parse_selection("", 3, false).is_err());
        assert!(parse_selection("0", 3, false).is_err());
        assert!(parse_selection("4", 3, false).is_err());
        assert!(parse_selection("a", 3, false).is_err());
    }
}
