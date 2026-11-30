//! Compact installation screen. Progress comes only from real Portage events:
//! package completion counts and build-log phase markers. No invented percentages.
use super::theme::Theme;
use super::Tui;
use crate::config::Config;
use crate::runner::executor::Executor;
use crate::runner::logging::{fmt_duration, read_tail, SessionLog};
use crate::runner::pty::PtySession;
use crate::runner::term::LineAssembler;
use crate::workflow::{CommandStep, StepOutcome};
use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Gauge, Paragraph, Wrap},
    Frame,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Waiting,
    Fetching,
    Building,
    Binary,
    Unpacking,
    Preparing,
    Configuring,
    Compiling,
    Testing,
    Installing,
    Merging,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Waiting => "Waiting",
            Stage::Fetching => "Fetching sources",
            Stage::Building => "Building",
            Stage::Binary => "Installing binary package",
            Stage::Unpacking => "Unpacking",
            Stage::Preparing => "Preparing",
            Stage::Configuring => "Configuring",
            Stage::Compiling => "Compiling",
            Stage::Testing => "Testing",
            Stage::Installing => "Installing",
            Stage::Merging => "Merging to system",
        }
    }
}

/// Maps one (ANSI-stripped) line of Portage output or build.log to a stage.
pub fn stage_for_line(line: &str) -> Option<Stage> {
    let l = line.trim_start_matches(|c: char| c == '>' || c == '*' || c.is_whitespace());
    if l.starts_with("Completed installing") || l.starts_with("Installing (") {
        Some(Stage::Merging)
    } else if l.starts_with("Install ") || l.starts_with("Installing ") {
        Some(Stage::Installing)
    } else if l.starts_with("Test phase") || l.starts_with("Test ") {
        Some(Stage::Testing)
    } else if l.starts_with("Source compiled") {
        Some(Stage::Installing)
    } else if l.starts_with("Compiling source") {
        Some(Stage::Compiling)
    } else if l.starts_with("Source configured") {
        Some(Stage::Compiling)
    } else if l.starts_with("Configuring source") {
        Some(Stage::Configuring)
    } else if l.starts_with("Preparing source") || l.starts_with("Source prepared") {
        Some(Stage::Preparing)
    } else if l.starts_with("Unpacking source") || l.starts_with("Unpacking") {
        Some(Stage::Unpacking)
    } else if l.starts_with("Downloading") || l.starts_with("Fetching") {
        Some(Stage::Fetching)
    } else {
        None
    }
}

pub fn stage_from_build_log(text: &str) -> Option<Stage> {
    let mut a = LineAssembler::new(4096);
    let mut lines = a.feed(text.as_bytes());
    if !a.partial().is_empty() {
        lines.push(a.partial().to_string());
    }
    lines
        .iter()
        .rev()
        .filter(|l| l.trim_start().starts_with(">>>"))
        .find_map(|l| stage_for_line(l))
}

#[derive(Debug, Clone, Default)]
pub struct Failure {
    pub package: String,
    pub phase: String,
    pub log: Option<String>,
}

/// Live state derived solely from what Portage printed.
#[derive(Debug, Clone)]
pub struct InstallState {
    pub current: Option<String>,
    pub total: Option<usize>,
    pub completed: Vec<String>,
    /// Packages Portage itself announced as binary ("Emerging binary").
    pub binary: Vec<String>,
    pub current_binary: Option<bool>,
    pub stage: Stage,
    pub failure: Option<Failure>,
    pub warnings: Vec<String>,
    pub saw_quit: bool,
    pub awaiting_input: bool,
    pub started: Instant,
}

fn counter(line: &str, keyword: &str) -> Option<(usize, usize, String, bool)> {
    let l = line.trim_start_matches(|c: char| c == '>' || c == '*' || c.is_whitespace());
    let mut rest = l.strip_prefix(keyword)?.trim_start();
    let mut binary = false;
    if let Some(r) = rest.strip_prefix("binary") {
        binary = true;
        rest = r.trim_start();
    }
    let inner = rest.strip_prefix('(')?;
    let (nm, after) = inner.split_once(')')?;
    let (n, m) = nm.split_once(" of ")?;
    let pkg = after.split_whitespace().next()?.to_string();
    Some((n.trim().parse().ok()?, m.trim().parse().ok()?, pkg, binary))
}

pub fn looks_like_prompt(partial: &str) -> bool {
    let t = partial.trim_end();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_lowercase();
    lower.contains("yes/no")
        || lower.contains("[y/n]")
        || lower.contains("(y/n)")
        || t.ends_with('?')
        || t.ends_with(':')
        || t.ends_with(">")
        || t.ends_with(']')
}

impl InstallState {
    pub fn new() -> Self {
        Self {
            current: None,
            total: None,
            completed: Vec::new(),
            binary: Vec::new(),
            current_binary: None,
            stage: Stage::Waiting,
            failure: None,
            warnings: Vec::new(),
            saw_quit: false,
            awaiting_input: false,
            started: Instant::now(),
        }
    }

    pub fn feed_line(&mut self, raw: &str) {
        let line = raw.trim();
        if line.is_empty() {
            return;
        }
        for kw in ["Emerging", "Installing"] {
            if let Some((_, m, pkg, bin)) = counter(line, kw) {
                self.total = Some(m);
                if kw == "Emerging" {
                    self.current_binary = Some(bin);
                    if bin && !self.binary.contains(&pkg) {
                        self.binary.push(pkg.clone());
                    }
                }
                if self.current.as_deref() != Some(pkg.as_str()) {
                    self.stage = if bin { Stage::Binary } else { Stage::Building };
                }
                self.current = Some(pkg);
                if kw == "Installing" {
                    self.stage = Stage::Merging;
                }
                return;
            }
        }
        if let Some((_, m, pkg, _)) = counter(line, "Completed") {
            self.total = Some(m);
            if !self.completed.contains(&pkg) {
                self.completed.push(pkg);
            }
            self.current = None;
            self.current_binary = None;
            self.stage = Stage::Waiting;
            return;
        }
        if let Some(rest) = line.trim_start_matches(|c: char| c == '>' || c.is_whitespace()).strip_prefix("Jobs:") {
            if let Some((_, tail)) = rest.split_once(" of ") {
                if let Some(t) = tail.split_whitespace().next().and_then(|x| x.parse().ok()) {
                    self.total = Some(t);
                }
            }
            return;
        }
        if line.contains("ERROR:") && line.contains(" failed (") {
            let after = line.split_once("ERROR:").map(|x| x.1.trim()).unwrap_or("");
            let pkg = after.split_whitespace().next().unwrap_or("").to_string();
            let phase = after
                .split_once('(')
                .and_then(|x| x.1.split_once(" phase"))
                .map(|x| x.0.to_string())
                .unwrap_or_default();
            self.failure = Some(Failure { package: pkg, phase, log: None });
            return;
        }
        if line.contains("build log is located at") {
            let log = line.split('\'').nth(1).map(str::to_string);
            if let Some(f) = self.failure.as_mut() {
                f.log = log;
            }
            return;
        }
        if line.trim_end() == "Quitting." || line.ends_with("Quitting.") {
            self.saw_quit = true;
            return;
        }
        if let Some(st) = stage_for_line(line) {
            if self.current.is_some() {
                self.stage = st;
            }
            return;
        }
        let up = line.to_uppercase();
        if (up.contains("WARN") || up.contains("QA NOTICE") || line.starts_with("!!!")) && self.warnings.len() < 200 {
            self.warnings.push(line.to_string());
        }
    }

    pub fn ratio(&self) -> Option<f64> {
        let t = self.total?;
        (t > 0).then(|| (self.completed.len() as f64 / t as f64).min(1.0))
    }
}

impl Default for InstallState {
    fn default() -> Self {
        Self::new()
    }
}

pub fn build_log_path(tmpdir: &std::path::Path, pkg: &str) -> Option<PathBuf> {
    // "cat/pf::repo" -> tmpdir/cat/pf/temp/build.log
    let atom = pkg.split("::").next()?;
    let (cat, pf) = atom.split_once('/')?;
    Some(tmpdir.join(cat).join(pf).join("temp/build.log"))
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Compact,
    Raw { auto: bool },
    Log,
}

fn key_bytes(code: KeyCode, mods: KeyModifiers) -> Vec<u8> {
    match code {
        KeyCode::Char(c) if mods.contains(KeyModifiers::CONTROL) && c.is_ascii() => vec![(c as u8) & 0x1f],
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => b"\x1b[A".to_vec(),
        KeyCode::Down => b"\x1b[B".to_vec(),
        KeyCode::Right => b"\x1b[C".to_vec(),
        KeyCode::Left => b"\x1b[D".to_vec(),
        KeyCode::Delete => b"\x1b[3~".to_vec(),
        _ => Vec::new(),
    }
}

struct Screen<'a> {
    title: &'a str,
    state: &'a InstallState,
    view: View,
    lines: Vec<String>,
    scroll: usize,
    cancel: u8,
    help: bool,
    animations: bool,
    recent: bool,
    log_title: String,
    note: String,
}

fn spinner(on: bool, since: Instant) -> &'static str {
    const F: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    if on {
        F[(since.elapsed().as_millis() / 80) as usize % F.len()]
    } else {
        "…"
    }
}

fn draw(f: &mut Frame, s: &Screen, th: &Theme) {
    let area = f.size();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(1)])
        .split(area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(th.accent))
        .title(Span::styled(
            format!(" PORT · {} ", s.title),
            Style::default().fg(th.highlight).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(th.base).fg(th.text));
    let inner = block.inner(rows[0]);
    f.render_widget(block, rows[0]);

    match s.view {
        View::Compact => draw_compact(f, inner, s, th),
        View::Raw { auto } => {
            let note = if s.state.awaiting_input || auto {
                "Portage is waiting for input — your keys go to Portage. "
            } else {
                "Raw output — keys go to Portage. "
            };
            draw_lines(f, inner, s, th, &format!("{note}F2: back, PgUp/PgDn: scroll"));
        }
        View::Log => draw_lines(f, inner, s, th, &format!("{} — Esc: back, PgUp/PgDn: scroll", s.log_title)),
    }

    let hint = match s.view {
        View::Compact if s.help => "L: build log · R: raw output (answer prompts there) · Q: request cancellation (press again to force) · H: hide help".to_string(),
        View::Compact if s.cancel > 0 => "Cancellation requested — waiting for Portage to stop (Q again: terminate)".to_string(),
        View::Compact => "[L] View log  [R] Raw output  [Q] Request cancellation  [H] Help".to_string(),
        View::Raw { .. } => "[F2] Back to progress  [PgUp/PgDn] Scroll".to_string(),
        View::Log => "[Esc] Back  [PgUp/PgDn] Scroll".to_string(),
    };
    f.render_widget(
        Paragraph::new(Span::styled(format!(" {hint}"), Style::default().fg(th.subtle))),
        rows[1],
    );
}

fn draw_lines(f: &mut Frame, area: Rect, s: &Screen, th: &Theme, header: &str) {
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);
    f.render_widget(
        Paragraph::new(Span::styled(header.to_string(), Style::default().fg(th.warn))),
        parts[0],
    );
    let h = parts[1].height as usize;
    let end = s.lines.len().saturating_sub(s.scroll);
    let start = end.saturating_sub(h);
    let text: Vec<Line> = s.lines[start..end].iter().map(|l| Line::from(l.as_str())).collect();
    f.render_widget(Paragraph::new(text).style(Style::default().fg(th.text)), parts[1]);
}

fn draw_compact(f: &mut Frame, area: Rect, s: &Screen, th: &Theme) {
    let st = s.state;
    let recent_h: u16 = if s.recent { 5 } else { 0 };
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(5),
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(recent_h),
        ])
        .split(area);
    let spin = spinner(s.animations, st.started);
    let cur = match &st.current {
        Some(p) => match st.current_binary {
            Some(true) => format!("Installing: {p}  [binary package]"),
            Some(false) => format!("Installing: {p}  [compiled from source]"),
            None => format!("Installing: {p}"),
        },
        None if st.awaiting_input => "Waiting for confirmation…".to_string(),
        None => "Resolving / waiting for next package…".to_string(),
    };
    f.render_widget(
        Paragraph::new(Span::styled(cur, Style::default().fg(th.text).add_modifier(Modifier::BOLD))),
        parts[0],
    );
    match st.ratio() {
        Some(r) => {
            let label = format!("{:>3}%  ({}/{} packages)", (r * 100.0).round() as u32, st.completed.len(), st.total.unwrap_or(0));
            f.render_widget(
                Gauge::default()
                    .gauge_style(Style::default().fg(th.ok).bg(th.surface))
                    .ratio(r)
                    .label(label),
                parts[2],
            );
        }
        None => f.render_widget(
            Paragraph::new(Span::styled(format!("{spin} package count not known yet"), Style::default().fg(th.subtle))),
            parts[2],
        ),
    }
    let stage = if st.current.is_some() { format!("{} {spin}", st.stage.label()) } else { st.stage.label().to_string() };
    let stats = vec![
        Line::from(vec![
            Span::styled("Packages completed:  ", Style::default().fg(th.subtle)),
            Span::raw(match st.total {
                Some(t) => format!("{} / {t}", st.completed.len()),
                None => format!("{}", st.completed.len()),
            }),
        ]),
        Line::from(vec![Span::styled("Current stage:       ", Style::default().fg(th.subtle)), Span::raw(stage)]),
        Line::from(vec![
            Span::styled("Elapsed time:        ", Style::default().fg(th.subtle)),
            Span::raw(fmt_duration(st.started.elapsed().as_secs())),
        ]),
        Line::from(vec![
            Span::styled("Binary packages:     ", Style::default().fg(th.subtle)),
            Span::raw(s.note.clone()),
        ]),
    ];
    f.render_widget(Paragraph::new(stats), parts[4]);
    f.render_widget(Paragraph::new(Span::styled("Completed", Style::default().fg(th.accent))), parts[5]);
    let h = parts[6].height as usize;
    let mut items: Vec<Line> = st
        .completed
        .iter()
        .rev()
        .take(h.saturating_sub(1).max(1))
        .rev()
        .map(|p| {
            let tag = if st.binary.contains(p) { "  (binary)" } else { "" };
            Line::from(vec![Span::styled("✓ ", Style::default().fg(th.ok)), Span::raw(format!("{p}{tag}"))])
        })
        .collect();
    if let Some(c) = &st.current {
        items.push(Line::from(vec![Span::styled(format!("{spin} "), Style::default().fg(th.warn)), Span::raw(c.clone())]));
    }
    f.render_widget(Paragraph::new(items), parts[6]);
    if s.recent && recent_h > 0 {
        let mut text: Vec<Line> = Vec::new();
        if let Some(w) = st.warnings.last() {
            text.push(Line::from(Span::styled(format!("! {w}"), Style::default().fg(th.warn))));
        }
        let n = (recent_h as usize).saturating_sub(text.len());
        let tail: Vec<&String> = s.lines.iter().rev().filter(|l| !l.trim().is_empty()).take(n).collect();
        for l in tail.into_iter().rev() {
            text.push(Line::from(Span::styled(l.clone(), Style::default().fg(th.subtle))));
        }
        f.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), parts[7]);
    }
}

pub struct ProgressResult {
    pub outcome: StepOutcome,
    pub summary: String,
    pub lines: Vec<String>,
}

fn tail_lines(path: &std::path::Path) -> Option<Vec<String>> {
    let t = read_tail(path, 96 * 1024).ok()?;
    let mut a = LineAssembler::new(4000);
    a.feed(t.as_bytes());
    let mut v: Vec<String> = a.lines().iter().cloned().collect();
    if !a.partial().is_empty() {
        v.push(a.partial().to_string());
    }
    Some(v)
}

pub fn run_progress(
    exec: &Executor,
    step: &CommandStep,
    cfg: &Config,
    theme: &Theme,
    mut log: Option<&mut SessionLog>,
) -> Result<ProgressResult> {
    let mut tui = Tui::enter().context("tui-init")?;
    let size = tui.terminal.size()?;
    let (rows, cols) = (size.height.saturating_sub(4), size.width.saturating_sub(4));
    let mut session = PtySession::spawn(exec, &step.program, &step.arguments, &step.env, rows, cols)?;
    let mut asm = LineAssembler::new(3000);
    let mut state = InstallState::new();
    let mut view = View::Compact;
    let (mut scroll, mut cancel, mut help) = (0usize, 0u8, false);
    let mut last_data = Instant::now();
    let mut sent_input: Option<Instant> = None;
    let mut last_stage_probe = Instant::now();
    let mut log_cache: Vec<String> = Vec::new();
    let mut log_title = String::new();
    let mut last_log_read = Instant::now() - Duration::from_secs(5);
    
    loop {
        if crate::runner::signals::take_term() {
            session.forward_termination();
        }
        if crate::runner::signals::take_winch() {
            if let Ok(sz) = tui.terminal.size() {
                session.resize(sz.height.saturating_sub(4), sz.width.saturating_sub(4));
            }
        }
        let data = session.drain();
        if !data.is_empty() {
            if let Some(l) = log.as_deref_mut() {
                l.write_raw(&data);
            }
            for line in asm.feed(&data) {
                state.feed_line(&line);
            }
            last_data = Instant::now();
            if let (View::Raw { auto: true }, Some(t)) = (view, sent_input) {
                if last_data > t && asm.partial().is_empty() {
                    view = View::Compact;
                    sent_input = None;
                    scroll = 0;
                }
            }
        }
        let waiting = session.exit_code().is_none()
            && looks_like_prompt(asm.partial())
            && last_data.elapsed() > Duration::from_millis(250);
        state.awaiting_input = waiting;
        if waiting && view == View::Compact {
            view = View::Raw { auto: true };
            scroll = 0;
        }
        if last_stage_probe.elapsed() > Duration::from_millis(700) {
            last_stage_probe = Instant::now();
            if let Some(cur) = state.current.clone() {
                if let Some(p) = build_log_path(&cfg.paths.portage_tmpdir, &cur) {
                    if let Ok(t) = read_tail(&p, 16 * 1024) {
                        if let Some(stg) = stage_from_build_log(&t) {
                            state.stage = stg;
                        }
                    }
                }
            }
        }
        if view == View::Log && last_log_read.elapsed() > Duration::from_millis(600) {
            last_log_read = Instant::now();
            let target = state
                .failure
                .as_ref()
                .and_then(|f| f.log.clone())
                .map(PathBuf::from)
                .or_else(|| state.current.as_ref().and_then(|c| build_log_path(&cfg.paths.portage_tmpdir, c)))
                .filter(|p| p.exists());
            match target {
                Some(p) => {
                    log_title = format!("Build log: {}", p.display());
                    log_cache = tail_lines(&p).unwrap_or_default();
                }
                None => {
                    log_title = "No build log yet — showing recent Portage output".into();
                    log_cache = asm.lines().iter().cloned().collect();
                }
            }
        }
        if session.finished() {
            break;
        }
        let mut shown: Vec<String> = match view {
            View::Log => log_cache.clone(),
            _ => asm.lines().iter().cloned().collect(),
        };
        if !matches!(view, View::Log) && !asm.partial().is_empty() {
            shown.push(asm.partial().to_string());
        }
        let screen = Screen {
            title: &step.name,
            state: &state,
            view,
            lines: shown,
            scroll,
            cancel,
            help,
            animations: cfg.ui.animations,
            recent: cfg.ui.show_recent_output,
            log_title: log_title.clone(),
            note: step.note.clone().unwrap_or_default().trim_start_matches("Binary packages: ").to_string(),
        };
        tui.terminal.draw(|f| draw(f, &screen, theme))?;

        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Resize(w, h) => session.resize(h.saturating_sub(4), w.saturating_sub(4)),
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    let ctrl_c = k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c');
                    match view {
                        View::Compact => match k.code {
                            KeyCode::Char('q') | KeyCode::Char('Q') => {
                                cancel = cancel.saturating_add(1);
                                match cancel {
                                    1 => {
                                        session.write(&[0x03]);
                                    }
                                    2 => session.terminate(),
                                    _ => session.kill(),
                                }
                            }
                            _ if ctrl_c => {
                                cancel = cancel.saturating_add(1);
                                match cancel {
                                    1 => {
                                        session.write(&[0x03]);
                                    }
                                    2 => session.terminate(),
                                    _ => session.kill(),
                                }
                            }
                            KeyCode::Char('l') | KeyCode::Char('L') => {
                                view = View::Log;
                                scroll = 0;
                                last_log_read = Instant::now() - Duration::from_secs(5);
                            }
                            KeyCode::Char('r') | KeyCode::Char('R') => {
                                view = View::Raw { auto: false };
                                scroll = 0;
                            }
                            KeyCode::Char('h') | KeyCode::Char('H') | KeyCode::Char('?') => help = !help,
                            _ => {}
                        },
                        View::Raw { .. } => match k.code {
                            KeyCode::F(2) => {
                                view = View::Compact;
                                scroll = 0;
                            }
                            KeyCode::PageUp => scroll += 10,
                            KeyCode::PageDown => scroll = scroll.saturating_sub(10),
                            code => {
                                let b = key_bytes(code, k.modifiers);
                                if !b.is_empty() {
                                    if matches!(code, KeyCode::Enter) {
                                        sent_input = Some(Instant::now());
                                    }
                                    session.write(&b);
                                    scroll = 0;
                                }
                            }
                        },
                        View::Log => match k.code {
                            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('l') => view = View::Compact,
                            KeyCode::PageUp => scroll += 10,
                            KeyCode::PageDown => scroll = scroll.saturating_sub(10),
                            _ => {}
                        },
                    }
                }
                _ => {}
            }
        }
    }

    let code = session.exit_code().unwrap_or(1);
    let outcome = if code == 0 {
        StepOutcome::Success
    } else if cancel > 0 {
        StepOutcome::Cancelled
    } else if state.saw_quit {
        StepOutcome::Declined
    } else {
        StepOutcome::Failed(code)
    };

    let generic = Failure { package: "emerge".into(), phase: "run".into(), log: None };
    let held = state.failure.clone().unwrap_or(generic);
    if matches!(outcome, StepOutcome::Failed(_)) {
        let fail = &held;
        // Hold the failure on screen so the user can read it or open the log.
        let mut cache = fail
            .log
            .as_ref()
            .and_then(|p| tail_lines(std::path::Path::new(p)))
            .unwrap_or_else(|| asm.lines().iter().cloned().collect());
        let mut show_log = false;
        let mut scroll = 0usize;
        loop {
            let lines: Vec<String> = if show_log { cache.clone() } else { Vec::new() };
            tui.terminal.draw(|f| {
                let area = f.size();
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(theme.err))
                    .title(" PORT · BUILD FAILED ")
                    .style(Style::default().bg(theme.base).fg(theme.text));
                let inner = block.inner(area);
                f.render_widget(block, area);
                if show_log {
                    let h = inner.height as usize;
                    let end = lines.len().saturating_sub(scroll);
                    let start = end.saturating_sub(h);
                    let t: Vec<Line> = lines[start..end].iter().map(|l| Line::from(l.as_str())).collect();
                    f.render_widget(Paragraph::new(t), inner);
                } else {
                    let t = vec![
                        Line::from(Span::styled(
                            format!("{} failed in the {} phase", fail.package, fail.phase),
                            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
                        )),
                        Line::from(""),
                        Line::from(format!("Build log: {}", fail.log.clone().unwrap_or_else(|| "(not reported)".into()))),
                        Line::from(format!("Exit code: {code}")),
                        Line::from(""),
                        Line::from(Span::styled("[L] View build log   [Enter] Leave", Style::default().fg(theme.subtle))),
                    ];
                    f.render_widget(Paragraph::new(t), inner);
                }
            })?;
            if event::poll(Duration::from_millis(100))? {
                if let Event::Key(k) = event::read()? {
                    if k.kind != KeyEventKind::Press {
                        continue;
                    }
                    match k.code {
                        KeyCode::Char('l') | KeyCode::Char('L') => show_log = !show_log,
                        KeyCode::PageUp => scroll += 10,
                        KeyCode::PageDown => scroll = scroll.saturating_sub(10),
                        KeyCode::Enter | KeyCode::Char('q') | KeyCode::Esc => break,
                        _ => {}
                    }
                }
            }
        }
        cache.clear();
    }

    drop(tui);
    let elapsed = fmt_duration(state.started.elapsed().as_secs());
    let mut summary = match &outcome {
        StepOutcome::Success => {
            let bin = state.completed.iter().filter(|p| state.binary.contains(p)).count();
            format!(
                "✓ {} package(s) completed in {elapsed} ({bin} binary, {} from source)",
                state.completed.len(),
                state.completed.len() - bin
            )
        }
        StepOutcome::Declined => "Portage was not confirmed; nothing was changed.".to_string(),
        StepOutcome::Cancelled => format!("Cancelled after {elapsed}; {} package(s) had completed.", state.completed.len()),
        StepOutcome::Failed(c) => match &state.failure {
            Some(f) => format!(
                "✗ {} failed ({} phase), exit code {c}\n  build log: {}",
                f.package,
                f.phase,
                f.log.clone().unwrap_or_else(|| "(not reported by Portage)".into())
            ),
            None => {
                let tail: Vec<&String> = asm.lines().iter().rev().filter(|l| !l.trim().is_empty()).take(25).collect();
                let tail: Vec<String> = tail.into_iter().rev().map(|l| format!("  | {l}")).collect();
                format!("✗ emerge exited with code {c}. Last output:\n{}", tail.join("\n"))
            }
        },
    };
    if let Some(l) = log.as_deref() {
        summary.push_str(&format!("\n  session log: {}", l.path().display()));
    }
    let lines: Vec<String> = asm.lines().iter().cloned().collect();
    Ok(ProgressResult { outcome, summary, lines })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_real_events() {
        let mut s = InstallState::new();
        s.feed_line(">>> Emerging (1 of 3) dev-libs/foo-1.0::gentoo");
        assert_eq!(s.total, Some(3));
        assert_eq!(s.current.as_deref(), Some("dev-libs/foo-1.0::gentoo"));
        assert!(s.ratio() == Some(0.0));
        s.feed_line(">>> Completed (1 of 3) dev-libs/foo-1.0::gentoo");
        assert_eq!(s.completed.len(), 1);
        assert!((s.ratio().unwrap() - 1.0 / 3.0).abs() < 1e-9);
        assert!(s.current.is_none());
    }

    #[test]
    fn binary_events_recognised() {
        let mut s = InstallState::new();
        s.feed_line(">>> Emerging binary (1 of 2) app-editors/neovim-0.10.0::gentoo to /");
        assert_eq!(s.total, Some(2));
        assert_eq!(s.current_binary, Some(true));
        assert_eq!(s.stage, Stage::Binary);
        s.feed_line(">>> Completed (1 of 2) app-editors/neovim-0.10.0::gentoo to /");
        assert_eq!(s.binary.len(), 1);
        s.feed_line(">>> Emerging (2 of 2) dev-libs/foo-1.0::gentoo to /");
        assert_eq!(s.current_binary, Some(false));
        assert_eq!(s.binary.len(), 1);
    }

    #[test]
    fn no_total_no_percent() {
        let s = InstallState::new();
        assert!(s.ratio().is_none());
    }

    #[test]
    fn detects_failure_and_log() {
        let mut s = InstallState::new();
        s.feed_line(" * ERROR: dev-libs/foo-1.0::gentoo failed (compile phase):");
        s.feed_line(" * The complete build log is located at '/var/tmp/portage/dev-libs/foo-1.0/temp/build.log'");
        let f = s.failure.unwrap();
        assert_eq!(f.package, "dev-libs/foo-1.0::gentoo");
        assert_eq!(f.phase, "compile");
        assert_eq!(f.log.as_deref(), Some("/var/tmp/portage/dev-libs/foo-1.0/temp/build.log"));
    }

    #[test]
    fn stage_markers() {
        assert_eq!(stage_for_line(">>> Compiling source in /x ..."), Some(Stage::Compiling));
        assert_eq!(stage_for_line(">>> Unpacking source..."), Some(Stage::Unpacking));
        assert_eq!(stage_from_build_log(">>> Unpacking source...\n>>> Configuring source in x\nmake[1]: Entering\n"), Some(Stage::Configuring));
        assert_eq!(stage_from_build_log("gcc -O2 foo.c\n"), None);
    }

    #[test]
    fn prompt_detection() {
        assert!(looks_like_prompt("Would you like to merge these packages? [Yes/No] "));
        assert!(!looks_like_prompt("Progress 45%"));
        assert!(!looks_like_prompt(""));
    }

    #[test]
    fn log_path() {
        let p = build_log_path(std::path::Path::new("/var/tmp/portage"), "dev-libs/foo-1.0::gentoo").unwrap();
        assert_eq!(p, PathBuf::from("/var/tmp/portage/dev-libs/foo-1.0/temp/build.log"));
    }
}
