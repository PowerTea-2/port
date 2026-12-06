//! Interactive flag chooser for `port rebuild` (ratatui). Pure choice logic lives in
//! workflow::rebuild; this only collects selections.
use super::theme::Theme;
use super::Tui;
use crate::backend::portageq::Toolchain;
use crate::workflow::rebuild::{cpu_options, lto_options, opt_options, Choices, EXTRA_EXAMPLES};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Direction, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};
use std::time::Duration;

const PAGES: usize = 5; // optimization, cpu, lto, extra, review

fn build(cur: [usize; 3], extra: &str, tc: &Toolchain) -> Choices {
    Choices {
        opt: opt_options()[cur[0]].0,
        cpu: cpu_options(tc)[cur[1]].0,
        lto: lto_options(tc)[cur[2]].0,
        extra: extra.to_string(),
    }
}

/// Returns the chosen options, or None when cancelled.
pub fn run_wizard(theme: &Theme, tc: &Toolchain, target_label: &str) -> Result<Option<Choices>> {
    let mut tui = Tui::enter()?;
    let mut page = 0usize;
    let mut cur = [0usize; 3];
    let mut extra = String::new();
    let mut example_i = 0usize;
    loop {
        let opts: Vec<(String, String)> = match page {
            0 => opt_options().into_iter().map(|(_, l, d)| (l.to_string(), d.to_string())).collect(),
            1 => cpu_options(tc).into_iter().map(|(_, l, d)| (l, d)).collect(),
            2 => lto_options(tc).into_iter().map(|(_, l, d)| (l, d)).collect(),
            _ => Vec::new(),
        };
        let titles = ["Optimization level", "CPU tuning", "Link-time optimization", "Extra flags (CFLAGS/CXXFLAGS)", "Review"];
        let choices = build(cur, &extra, tc);
        tui.terminal.draw(|f| {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme.accent))
                .title(Span::styled(
                    format!(" PORT · REBUILD · step {}/{} — {} ", page + 1, PAGES, titles[page]),
                    Style::default().fg(theme.highlight).add_modifier(Modifier::BOLD),
                ))
                .style(Style::default().bg(theme.base).fg(theme.text));
            let inner = block.inner(f.area());
            f.render_widget(block, f.area());
            let parts = Layout::default()
                .direction(Direction::Vertical)
                .margin(1)
                .constraints([Constraint::Length(2), Constraint::Min(5), Constraint::Length(3), Constraint::Length(1)])
                .split(inner);
            f.render_widget(
                Paragraph::new(vec![
                    Line::from(Span::styled(format!("Target: {target_label}"), Style::default().fg(theme.text))),
                    Line::from(Span::styled(format!("Compiler: {}", tc.name()), Style::default().fg(theme.subtle))),
                ]),
                parts[0],
            );
            match page {
                0..=2 => {
                    let mut lines = Vec::new();
                    for (i, (l, _)) in opts.iter().enumerate() {
                        let sel = i == cur[page];
                        lines.push(Line::from(Span::styled(
                            format!("{} {}. {}", if sel { "▸" } else { " " }, i + 1, l),
                            if sel { Style::default().fg(theme.highlight).add_modifier(Modifier::BOLD) } else { Style::default() },
                        )));
                    }
                    f.render_widget(Paragraph::new(lines), parts[1]);
                    let d = opts.get(cur[page]).map(|o| o.1.clone()).unwrap_or_default();
                    f.render_widget(Paragraph::new(Span::styled(d, Style::default().fg(theme.warn))).wrap(Wrap { trim: true }), parts[2]);
                }
                3 => {
                    let mut lines = vec![
                        Line::from("Optional. Whatever you type is APPENDED to CFLAGS and CXXFLAGS (later flags win)."),
                        Line::from("Press Tab to insert the next example, or type your own. Enter with nothing typed skips this step."),
                        Line::from(""),
                    ];
                    for (i, (flags, why)) in EXTRA_EXAMPLES.iter().enumerate() {
                        let next = i == example_i % EXTRA_EXAMPLES.len();
                        lines.push(Line::from(vec![
                            Span::styled(format!("{} {:<30}", if next { "▸" } else { " " }, flags), Style::default().fg(theme.accent)),
                            Span::styled(format!(" {why}"), Style::default().fg(theme.subtle)),
                        ]));
                    }
                    lines.push(Line::from(""));
                    lines.push(Line::from(Span::styled("Avoid -Ofast / -ffast-math (many ebuilds filter them). Rust packages ignore these: use --append-rustflags.", Style::default().fg(theme.warn))));
                    lines.push(Line::from(Span::styled("Linker flags are not asked here: use `port rebuild <pkg> --append-ldflags '...'`.", Style::default().fg(theme.subtle))));
                    lines.push(Line::from(""));
                    lines.push(Line::from(Span::styled(format!("> {extra}▌"), Style::default().fg(theme.text))));
                    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), parts[1]);
                }
                _ => {
                    let ov = choices.overrides(tc);
                    let mut lines = vec![Line::from("Your selections will be APPENDED to the current effective flags:"), Line::from("")];
                    if ov.is_empty() {
                        lines.push(Line::from("  (no changes — rebuild with the current configuration)"));
                    }
                    for o in &ov {
                        lines.push(Line::from(format!("  {:<9} += {}", o.var.name(), o.value)));
                    }
                    f.render_widget(Paragraph::new(lines), parts[1]);
                    f.render_widget(
                        Paragraph::new(Span::styled(
                            "Enter shows the full preview (actual values) and asks for confirmation. Nothing is changed yet.",
                            Style::default().fg(theme.subtle),
                        ))
                        .wrap(Wrap { trim: true }),
                        parts[2],
                    );
                }
            }
            let hint = match page {
                3 => "Type flags · Tab: insert example · Enter: next · ←/Esc: back/cancel",
                4 => "Enter: continue · ←: back · Esc: cancel",
                _ => "↑/↓ or number: choose · Enter: next · ←: back · Esc: cancel",
            };
            f.render_widget(Paragraph::new(Span::styled(hint, Style::default().fg(theme.subtle))), parts[3]);
        })?;
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        let Event::Key(k) = event::read()? else { continue };
        if k.kind != KeyEventKind::Press {
            continue;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return Ok(None);
        }
        let n = opts.len();
        match (page, k.code) {
            (3, KeyCode::Tab) => {
                let (flags, _) = EXTRA_EXAMPLES[example_i % EXTRA_EXAMPLES.len()];
                if !extra.is_empty() && !extra.ends_with(' ') {
                    extra.push(' ');
                }
                extra.push_str(flags);
                example_i += 1;
            }
            (3, KeyCode::Char(c)) => extra.push(c),
            (3, KeyCode::Backspace) => {
                extra.pop();
            }
            (3, KeyCode::Esc) => return Ok(None),
            (_, KeyCode::Esc) => return Ok(None),
            (0..=2, KeyCode::Up) => cur[page] = cur[page].saturating_sub(1),
            (0..=2, KeyCode::Down) => cur[page] = (cur[page] + 1).min(n.saturating_sub(1)),
            (0..=2, KeyCode::Char(c)) if c.is_ascii_digit() => {
                let i = c.to_digit(10).unwrap_or(0) as usize;
                if i >= 1 && i <= n {
                    cur[page] = i - 1;
                }
            }
            (_, KeyCode::Left) if page > 0 => page -= 1,
            (4, KeyCode::Enter) => return Ok(Some(choices)),
            (_, KeyCode::Enter) => page += 1,
            _ => {}
        }
    }
}
