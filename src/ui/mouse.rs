//! Mouse hit-testing. Clicks map to exactly the keyboard action they stand for; the keyboard
//! remains complete without a mouse (see `[interface] mouse`). Shift+click bypasses capture in most
//! terminal emulators, so text selection still works.
use ratatui::layout::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Menu row (0-based): same as typing its number and pressing Enter.
    MenuItem(usize),
    /// Plan row (0-based): same as moving the cursor there with Up/Down.
    PlanRow(usize),
    /// "Run" button on the plan screen: same as Enter.
    Run,
    /// "Back" button on the plan screen: same as Esc.
    Back,
}

#[derive(Debug, Clone, Default)]
pub struct Hit {
    rects: Vec<(Rect, Target)>,
}

pub fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
}

impl Hit {
    pub fn push(&mut self, r: Rect, t: Target) {
        self.rects.push((r, t));
    }
    pub fn at(&self, x: u16, y: u16) -> Option<Target> {
        self.rects.iter().rev().find(|(r, _)| contains(*r, x, y)).map(|(_, t)| *t)
    }
    pub fn rects(&self) -> &[(Rect, Target)] {
        &self.rects
    }
}

/// Enables mouse capture; a failure (bare console, odd multiplexer) silently means keyboard-only.
pub fn try_enable() -> bool {
    match crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture) {
        Ok(()) => true,
        Err(e) => {
            tracing::debug!("mouse capture unavailable, keyboard-only: {e}");
            false
        }
    }
}

pub fn disable() {
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_contains_is_half_open() {
        let r = Rect { x: 2, y: 3, width: 4, height: 1 };
        assert!(contains(r, 2, 3) && contains(r, 5, 3));
        assert!(!contains(r, 6, 3) && !contains(r, 1, 3) && !contains(r, 2, 4) && !contains(r, 2, 2));
    }

    #[test]
    fn topmost_wins() {
        let mut h = Hit::default();
        h.push(Rect { x: 0, y: 0, width: 10, height: 10 }, Target::Back);
        h.push(Rect { x: 1, y: 1, width: 2, height: 1 }, Target::Run);
        assert_eq!(h.at(1, 1), Some(Target::Run));
        assert_eq!(h.at(5, 5), Some(Target::Back));
        assert_eq!(h.at(20, 20), None);
    }
}
