//! Interactive dashboard: pick actions by number, review the plan, then run.
use crate::config::BinpkgMode;
use super::menu::{parse_queue_groups, MenuItem, ITEMS};
use super::queue::ActionQueue;
use super::theme::Theme;
use super::Tui;
use anyhow::Result;
use super::mouse::{Hit, Target};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};
use std::time::Duration;

enum Screen {
    Menu,
    Plan(ActionQueue),
}

/// What the event loop should do after an input.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Continue,
    Exit,
    Run(Vec<MenuItem>),
}

/// All dashboard state; input handling is pure so every screen is testable without a terminal.
pub struct Dash {
    screen: Screen,
    input: String,
    error: Option<String>,
    pub bin: BinpkgMode,
    /// Lines shown above the menu (Larry); empty when disabled.
    pub banner: Vec<String>,
    /// One status line (background checks), shown above the prompt.
    pub status: String,
    /// Not root: system-changing plan rows are marked `[sudo]` (they run through sudo/doas).
    pub elevating: bool,
    help: bool,
}

pub const KEYS: [&str; 9] = [
    "Digits, ',' and '+'  type a queue: 1,2,3 runs in order; 1+2 groups",
    "Enter                 continue / run",
    "Esc, q, Ctrl-C        back / exit",
    "B                     cycle the binary-package policy",
    "Up/Down               move in the plan",
    "K / J                 move the item up / down",
    "x                     remove the item from the plan",
    "?                     show or hide this help",
    "Mouse (optional)      click rows and buttons; wheel scrolls the plan",
];

impl Dash {
    pub fn new(bin: BinpkgMode, banner: Vec<String>) -> Self {
        Self { screen: Screen::Menu, input: String::new(), error: None, bin, banner, status: String::new(), elevating: false, help: false }
    }

    pub fn on_plan_screen(&self) -> bool {
        matches!(self.screen, Screen::Plan(_))
    }

    pub fn input(&self) -> &str {
        &self.input
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Step {
        if k.kind != KeyEventKind::Press {
            return Step::Continue;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return Step::Exit;
        }
        if k.code == KeyCode::Char('?') {
            self.help = !self.help;
            return Step::Continue;
        }
        if self.help {
            // any other key closes the overlay without acting
            self.help = false;
            return Step::Continue;
        }
        match &mut self.screen {
            Screen::Menu => match k.code {
                KeyCode::Esc => return Step::Exit,
                KeyCode::Char(c) if c.is_ascii_digit() || c == ',' || c == ' ' || c == '+' => {
                    self.input.push(c);
                    self.error = None;
                }
                KeyCode::Char('b') | KeyCode::Char('B') => self.bin = self.bin.next(),
                KeyCode::Char('q') if self.input.is_empty() => return Step::Exit,
                KeyCode::Backspace => {
                    self.input.pop();
                }
                KeyCode::Enter => match parse_queue_groups(&self.input) {
                    Ok(items) if items == [MenuItem::Exit] => return Step::Exit,
                    Ok(items) => self.screen = Screen::Plan(ActionQueue::new(items)),
                    Err(e) => self.error = Some(e.to_string()),
                },
                _ => {}
            },
            Screen::Plan(q) => match k.code {
                KeyCode::Esc => self.screen = Screen::Menu,
                KeyCode::Up => q.up(),
                KeyCode::Down => q.down(),
                KeyCode::Char('K') => q.move_up(),
                KeyCode::Char('J') => q.move_down(),
                KeyCode::Char('x') => {
                    q.remove_current();
                    if q.is_empty() {
                        self.screen = Screen::Menu;
                    }
                }
                KeyCode::Enter => return Step::Run(q.items.clone()),
                _ => {}
            },
        }
        Step::Continue
    }

    /// A left click is exactly the keyboard sequence it stands for; the wheel is Up/Down.
    pub fn on_mouse(&mut self, m: MouseEvent, hit: &Hit) -> Step {
        let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => match hit.at(m.column, m.row) {
                Some(Target::MenuItem(i)) if !self.on_plan_screen() => {
                    self.input = (i + 1).to_string();
                    self.on_key(key(KeyCode::Enter))
                }
                Some(Target::PlanRow(i)) => {
                    if let Screen::Plan(q) = &mut self.screen {
                        while q.cursor > i {
                            q.up();
                        }
                        while q.cursor < i && q.cursor + 1 < q.items.len() {
                            q.down();
                        }
                    }
                    Step::Continue
                }
                Some(Target::Run) => self.on_key(key(KeyCode::Enter)),
                Some(Target::Back) => self.on_key(key(KeyCode::Esc)),
                _ => Step::Continue,
            },
            MouseEventKind::ScrollUp if self.on_plan_screen() => self.on_key(key(KeyCode::Up)),
            MouseEventKind::ScrollDown if self.on_plan_screen() => self.on_key(key(KeyCode::Down)),
            _ => Step::Continue,
        }
    }
}

/// Draws the current screen and returns where each clickable row was placed this frame.
pub fn draw(f: &mut Frame, theme: &Theme, d: &Dash) -> Hit {
    let mut hit = Hit::default();
    let area = f.area();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(" PORT ", Style::default().fg(theme.highlight).add_modifier(Modifier::BOLD)))
        .style(Style::default().bg(theme.base).fg(theme.text));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([Constraint::Min(5), Constraint::Length(3), Constraint::Length(1)])
        .split(inner);
    if d.help {
        let mut lines = vec![Line::from(Span::styled("Keyboard help", Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))), Line::from("")];
        lines.extend(KEYS.iter().map(|k| Line::from(Span::styled(format!("  {k}"), Style::default().fg(theme.text)))));
        f.render_widget(Paragraph::new(lines), parts[0]);
        f.render_widget(Paragraph::new(Span::styled("Press any key to close", Style::default().fg(theme.subtle))), parts[2]);
        return hit;
    }
    let row = |top: u16, i: usize| Rect { x: parts[0].x, y: parts[0].y + top + i as u16, width: parts[0].width, height: 1 };
    match &d.screen {
        Screen::Menu => {
            let mut lines: Vec<Line> = d.banner.iter().map(|b| Line::from(Span::styled(b.clone(), Style::default().fg(theme.subtle)))).collect();
            let top = lines.len() as u16 + 1;
            lines.push(Line::from(""));
            for (i, (_, label)) in ITEMS.iter().enumerate() {
                lines.push(Line::from(vec![Span::styled(format!("  {}. ", i + 1), Style::default().fg(theme.accent)), Span::raw(*label)]));
                if row(top, i).y < parts[0].y + parts[0].height {
                    hit.push(row(top, i), Target::MenuItem(i));
                }
            }
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("  Binary packages: ", Style::default().fg(theme.subtle)),
                Span::styled(d.bin.describe(), Style::default().fg(theme.warn)),
                Span::styled("   [B] change", Style::default().fg(theme.subtle)),
            ]));
            f.render_widget(Paragraph::new(lines), parts[0]);
            let mut prompt = vec![Line::from(Span::styled(d.status.clone(), Style::default().fg(theme.subtle))), Line::from(vec![
                Span::styled("Select: ", Style::default().fg(theme.subtle)),
                Span::styled(format!("> {}▌", d.input), Style::default().fg(theme.text)),
            ])];
            if let Some(e) = &d.error {
                prompt.push(Line::from(Span::styled(e.clone(), Style::default().fg(theme.err))));
            }
            f.render_widget(Paragraph::new(prompt), parts[1]);
            f.render_widget(
                Paragraph::new(Span::styled(
                    "1,2,3 queue · 1+2 group · B: binary policy · Enter: continue · ?: keys · Esc: exit",
                    Style::default().fg(theme.subtle),
                )),
                parts[2],
            );
        }
        Screen::Plan(q) => {
            let mut lines = vec![Line::from(Span::styled("Execution plan", Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))), Line::from("")];
            for (i, it) in q.items.iter().enumerate() {
                let sel = i == q.cursor;
                lines.push(Line::from(Span::styled(
                    format!("{} {}. {}{}", if sel { "▸" } else { " " }, i + 1, it.label(), if d.elevating && it.needs_root() { "   [sudo]" } else { "" }),
                    if sel { Style::default().fg(theme.highlight).add_modifier(Modifier::BOLD) } else { Style::default().fg(theme.text) },
                )));
                hit.push(row(2, i), Target::PlanRow(i));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(format!("Binary packages: {}", d.bin.describe()), Style::default().fg(theme.warn))));
            let n = q.items.len() as u16;
            lines.push(Line::from(vec![
                Span::styled("  [ Run ]", Style::default().fg(theme.ok).add_modifier(Modifier::BOLD)),
                Span::raw("  "),
                Span::styled("[ Back ]", Style::default().fg(theme.subtle)),
            ]));
            let btn_y = parts[0].y + 2 + n + 2;
            hit.push(Rect { x: parts[0].x + 2, y: btn_y, width: 9, height: 1 }, Target::Run);
            hit.push(Rect { x: parts[0].x + 13, y: btn_y, width: 8, height: 1 }, Target::Back);
            f.render_widget(Paragraph::new(lines), parts[0]);
            f.render_widget(
                Paragraph::new(Span::styled("Enter: run · x: remove · K/J: move up/down · ↑/↓: select · Esc: back", Style::default().fg(theme.subtle))),
                parts[2],
            );
        }
    }
    hit
}

/// Input source, so the loop is testable without a terminal.
pub trait Events {
    fn poll(&mut self, timeout: Duration) -> std::io::Result<bool>;
    fn read(&mut self) -> std::io::Result<Event>;
}

pub struct CrosstermEvents;

impl Events for CrosstermEvents {
    fn poll(&mut self, t: Duration) -> std::io::Result<bool> {
        event::poll(t)
    }
    fn read(&mut self) -> std::io::Result<Event> {
        event::read()
    }
}

/// How long an idle dashboard waits per wakeup (it only checks the signal flag then).
pub const IDLE_WAKE: Duration = Duration::from_secs(1);
/// Wakeup interval while background checks are still arriving (a few seconds at most).
pub const PENDING_WAKE: Duration = Duration::from_millis(100);

/// What the per-iteration hook reports: something changed (redraw) and/or more is still pending.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tick {
    pub changed: bool,
    pub pending: bool,
}

/// Turns the facts gathered so far into Larry's banner lines.
pub type BannerFn = Box<dyn Fn(&[crate::preflight::Fact]) -> Vec<String>>;

/// Background preflight results arriving on a channel, plus how to turn them into the banner.
pub struct Feed {
    pub rx: std::sync::mpsc::Receiver<crate::preflight::Fact>,
    pub expected: usize,
    pub banner: BannerFn,
}

/// The dashboard loop. Redraws only after an input or resize; idle = one wakeup per `IDLE_WAKE`
/// and zero draws. Returns the approved queue, or None when the user exits or `term()` is true.
pub fn drive(
    dash: &mut Dash,
    events: &mut dyn Events,
    draw_fn: &mut dyn FnMut(&Dash) -> std::io::Result<Hit>,
    mouse: bool,
    term: &dyn Fn() -> bool,
    tick: &mut dyn FnMut(&mut Dash) -> Tick,
) -> Result<Option<Vec<MenuItem>>> {
    let mut hit = Hit::default();
    let mut dirty = true;
    loop {
        if term() {
            return Ok(None);
        }
        let t = tick(dash);
        dirty |= t.changed;
        if dirty {
            hit = draw_fn(dash)?;
            dirty = false;
        }
        // while background work is pending, wake often enough to show its results; otherwise once a second
        if !events.poll(if t.pending { PENDING_WAKE } else { IDLE_WAKE })? {
            continue;
        }
        let step = match events.read()? {
            Event::Key(k) => {
                dirty = true;
                dash.on_key(k)
            }
            Event::Mouse(m) if mouse => {
                dirty = true;
                dash.on_mouse(m, &hit)
            }
            Event::Resize(..) => {
                dirty = true;
                Step::Continue
            }
            _ => Step::Continue,
        };
        match step {
            Step::Continue => {}
            Step::Exit => return Ok(None),
            Step::Run(items) => return Ok(Some(items)),
        }
    }
}

/// Returns the approved queue, or None when the user exits. `feed`: background checks to show.
/// `notice`: shown in the status line (e.g. config changes made by the run that just finished).
pub fn pick_actions(theme: &Theme, bin: &mut BinpkgMode, banner: Vec<String>, mouse: bool, feed: Option<Feed>, elevating: bool, notice: Option<String>) -> Result<Option<Vec<MenuItem>>> {
    let mut tui = Tui::enter_with(mouse)?;
    crate::timing::mark("terminal ready");
    #[cfg(feature = "test-shims")]
    if std::env::var_os("PORT_TEST_PANIC").is_some() {
        panic!("test panic inside the dashboard");
    }
    let mut dash = Dash::new(*bin, banner);
    dash.elevating = elevating;
    if let Some(n) = notice {
        dash.status = n;
    }
    let mouse_on = tui.mouse;
    let mut feed = feed;
    let mut got: Vec<crate::preflight::Fact> = Vec::new();
    if feed.is_some() {
        dash.status = "Checking system in the background…".into();
    }
    let mut first_draw = true;
    let res = {
        let mut draw_fn = |d: &Dash| -> std::io::Result<Hit> {
            let mut hit = Hit::default();
            tui.terminal.draw(|f| hit = draw(f, theme, d))?;
            if first_draw {
                first_draw = false;
                crate::timing::mark("first frame drawn");
            }
            Ok(hit)
        };
        let mut tick = |d: &mut Dash| -> Tick {
            let Some(fd) = feed.as_mut() else { return Tick::default() };
            let mut changed = false;
            while let Ok(f) = fd.rx.try_recv() {
                crate::timing::mark(&format!("check {}: {} ({} ms)", if f.provisional { "cached" } else { "done" }, f.task.name(), f.elapsed_ms));
                // a refreshed fact replaces the provisional (cached) one for the same check
                got.retain(|g| g.task != f.task);
                got.push(f);
                changed = true;
            }
            if changed {
                d.banner = (fd.banner)(&got);
                if got.iter().filter(|g| !g.provisional).count() >= fd.expected {
                    d.status = crate::preflight::summary_line(&got);
                    d.banner = (fd.banner)(&got);
                    crate::timing::mark("all checks done");
                    feed = None;
                    return Tick { changed: true, pending: false };
                }
                let done = got.iter().filter(|g| !g.provisional).count();
                let cached: Vec<String> = got.iter().filter(|g| g.provisional).map(|g| format!("{}: {}", g.task.name(), g.detail)).collect();
                d.status = if cached.is_empty() {
                    format!("Checking system in the background… {done}/{}", fd.expected)
                } else {
                    format!("Checking system in the background… {done}/{}  ·  {}", fd.expected, cached.join(" · "))
                };
            }
            Tick { changed, pending: true }
        };
        drive(&mut dash, &mut CrosstermEvents, &mut draw_fn, mouse_on, &crate::runner::signals::take_term, &mut tick)
    };
    *bin = dash.bin;
    res
}
