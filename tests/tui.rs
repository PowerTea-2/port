//! Section 6e / 9: rendering via TestBackend, mouse hit-testing, keyboard-only traversal.
#![cfg(feature = "tui")]
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use port_cli::config::BinpkgMode;
use port_cli::ui::app::{draw, Dash, Step, Tick};
use port_cli::ui::menu::{MenuItem, ITEMS};
use port_cli::ui::mouse::{contains, Hit, Target};
use port_cli::ui::theme::Theme;
use ratatui::{backend::TestBackend, Terminal};

fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn click(x: u16, y: u16) -> MouseEvent {
    MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x, row: y, modifiers: KeyModifiers::NONE }
}

fn render(d: &Dash) -> (String, Hit) {
    let mut t = Terminal::new(TestBackend::new(90, 30)).unwrap();
    let mut hit = Hit::default();
    t.draw(|f| hit = draw(f, &Theme::by_name("mono"), d)).unwrap();
    let buf = t.backend().buffer().clone();
    let text: String = (0..buf.area.height).map(|y| (0..buf.area.width).map(|x| buf.get(x, y).symbol()).collect::<String>() + "\n").collect();
    (text, hit)
}

fn clear(d: &mut Dash) {
    for _ in 0..d.input().len() {
        d.on_key(key(KeyCode::Backspace));
    }
}

fn type_str(d: &mut Dash, s: &str) {
    for c in s.chars() {
        d.on_key(key(KeyCode::Char(c)));
    }
}

#[test]
fn menu_renders_every_item_and_one_hit_rect_per_row_on_the_text() {
    let d = Dash::new(BinpkgMode::default(), vec![]);
    let (text, hit) = render(&d);
    for (i, (_, label)) in ITEMS.iter().enumerate() {
        assert!(text.contains(label), "{label}");
        let r = hit.rects().iter().find(|(_, t)| *t == Target::MenuItem(i)).expect("rect").0;
        // the rectangle sits exactly on the row whose text is that item
        let row: String = text.lines().nth(r.y as usize).unwrap().to_string();
        assert!(row.contains(&format!("{}. ", i + 1)) && row.contains(label), "row {} was {row:?}", r.y);
        assert!(contains(r, r.x, r.y) && !contains(r, r.x, r.y + 1));
    }
}

#[test]
fn clicking_a_menu_row_equals_typing_its_number_and_enter() {
    let mut a = Dash::new(BinpkgMode::default(), vec![]);
    let (_, hit) = render(&a);
    let r = hit.rects().iter().find(|(_, t)| *t == Target::MenuItem(0)).unwrap().0;
    let by_click = a.on_mouse(click(r.x + 3, r.y), &hit);
    let mut b = Dash::new(BinpkgMode::default(), vec![]);
    type_str(&mut b, "1");
    let by_key = b.on_key(key(KeyCode::Enter));
    assert_eq!((by_click, a.on_plan_screen()), (by_key, b.on_plan_screen()));
    assert!(a.on_plan_screen());
}

#[test]
fn plan_screen_clicks_map_to_keyboard_actions() {
    let mut d = Dash::new(BinpkgMode::default(), vec![]);
    type_str(&mut d, "4,6");
    d.on_key(key(KeyCode::Enter));
    let (text, hit) = render(&d);
    assert!(text.contains("Execution plan") && text.contains("[ Run ]"));
    // row click moves the cursor like Down
    let second = hit.rects().iter().find(|(_, t)| *t == Target::PlanRow(1)).unwrap().0;
    d.on_mouse(click(second.x + 2, second.y), &hit);
    let (text, hit) = render(&d);
    assert!(text.lines().any(|l| l.contains('▸') && l.contains("2.")), "{text}");
    // wheel = Up/Down
    d.on_mouse(MouseEvent { kind: MouseEventKind::ScrollUp, column: 5, row: 5, modifiers: KeyModifiers::NONE }, &hit);
    let (text, hit) = render(&d);
    assert!(text.lines().any(|l| l.contains('▸') && l.contains("1.")));
    // Back = Esc, Run = Enter
    let back = hit.rects().iter().find(|(_, t)| *t == Target::Back).unwrap().0;
    assert_eq!(d.on_mouse(click(back.x, back.y), &hit), Step::Continue);
    assert!(!d.on_plan_screen());
    clear(&mut d);
    type_str(&mut d, "4");
    d.on_key(key(KeyCode::Enter));
    let (_, hit) = render(&d);
    let run = hit.rects().iter().find(|(_, t)| *t == Target::Run).unwrap().0;
    assert_eq!(d.on_mouse(click(run.x + 1, run.y), &hit), Step::Run(vec![MenuItem::Search]));
}

#[test]
fn clicks_outside_any_widget_do_nothing() {
    let mut d = Dash::new(BinpkgMode::default(), vec![]);
    let (_, hit) = render(&d);
    assert_eq!(d.on_mouse(click(0, 0), &hit), Step::Continue);
    assert!(!d.on_plan_screen());
}

#[test]
fn keyboard_only_traversal_of_every_screen_and_action() {
    let mut d = Dash::new(BinpkgMode::default(), vec![]);
    // menu -> error on bad input -> fix -> plan -> reorder -> remove -> back -> run -> exit paths
    type_str(&mut d, "99");
    d.on_key(key(KeyCode::Enter));
    assert!(render(&d).0.contains("out of range"));
    d.on_key(key(KeyCode::Backspace));
    d.on_key(key(KeyCode::Backspace));
    type_str(&mut d, "4+6,1");
    d.on_key(key(KeyCode::Enter));
    assert!(d.on_plan_screen());
    d.on_key(key(KeyCode::Down));
    d.on_key(key(KeyCode::Char('K')));
    d.on_key(key(KeyCode::Char('J')));
    d.on_key(key(KeyCode::Char('x')));
    d.on_key(key(KeyCode::Esc));
    assert!(!d.on_plan_screen());
    let b0 = d.bin;
    d.on_key(key(KeyCode::Char('b')));
    assert_ne!(d.bin, b0, "B cycles the binary policy without a mouse");
    clear(&mut d);
    type_str(&mut d, "1");
    d.on_key(key(KeyCode::Enter));
    assert!(matches!(d.on_key(key(KeyCode::Enter)), Step::Run(_)));
    // exits: Esc, q on empty input, Ctrl-C, and the Exit item
    assert_eq!(Dash::new(BinpkgMode::default(), vec![]).on_key(key(KeyCode::Esc)), Step::Exit);
    assert_eq!(Dash::new(BinpkgMode::default(), vec![]).on_key(key(KeyCode::Char('q'))), Step::Exit);
    assert_eq!(Dash::new(BinpkgMode::default(), vec![]).on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), Step::Exit);
    let mut e = Dash::new(BinpkgMode::default(), vec![]);
    type_str(&mut e, &ITEMS.len().to_string());
    assert_eq!(e.on_key(key(KeyCode::Enter)), Step::Exit);
}

#[test]
fn banner_is_shown_above_the_menu_and_rows_still_line_up() {
    let d = Dash::new(BinpkgMode::default(), vec!["  (oo)  < Moo >".into(), "  (__)".into()]);
    let (text, hit) = render(&d);
    assert!(text.contains("< Moo >"));
    let r = hit.rects().iter().find(|(_, t)| *t == Target::MenuItem(0)).unwrap().0;
    assert!(text.lines().nth(r.y as usize).unwrap().contains("1. "));
}


use port_cli::ui::app::{drive, Events, IDLE_WAKE};
use crossterm::event::Event;
use std::collections::VecDeque;
use std::time::Duration;

struct Fake {
    script: VecDeque<Option<Event>>,
    polls: Vec<Duration>,
}
impl Events for Fake {
    fn poll(&mut self, t: Duration) -> std::io::Result<bool> {
        self.polls.push(t);
        Ok(matches!(self.script.front(), Some(Some(_))))
    }
    fn read(&mut self) -> std::io::Result<Event> {
        Ok(self.script.pop_front().unwrap().unwrap())
    }
}

#[test]
fn idle_dashboard_never_redraws_and_wakes_once_per_second() {
    let mut script: VecDeque<Option<Event>> = VecDeque::new();
    for _ in 0..30 {
        script.push_back(None); // 30 idle seconds
    }
    let mut f = Fake { script: VecDeque::new(), polls: vec![] };
    // idle polls return false without consuming the script; feed an Esc after N idle polls
    let mut idle_left = 30;
    struct Wrap<'a> { f: &'a mut Fake, idle_left: &'a mut i32 }
    impl Events for Wrap<'_> {
        fn poll(&mut self, t: Duration) -> std::io::Result<bool> {
            self.f.polls.push(t);
            if *self.idle_left > 0 {
                *self.idle_left -= 1;
                return Ok(false);
            }
            Ok(true)
        }
        fn read(&mut self) -> std::io::Result<Event> {
            Ok(Event::Key(key(KeyCode::Esc)))
        }
    }
    let _ = script;
    let mut draws = 0;
    let mut dash = Dash::new(BinpkgMode::default(), vec![]);
    let mut w = Wrap { f: &mut f, idle_left: &mut idle_left };
    let r = drive(&mut dash, &mut w, &mut |_| { draws += 1; Ok(Hit::default()) }, true, &|| false, &mut |_| Tick::default()).unwrap();
    assert!(r.is_none());
    assert_eq!(draws, 1, "only the initial draw happened during 30 idle wakeups");
    assert_eq!(f.polls.len(), 31);
    assert!(f.polls.iter().all(|t| *t == IDLE_WAKE), "one wakeup per second, never a busy loop");
}

#[test]
fn input_and_resize_trigger_exactly_one_redraw_each_and_term_exits_cleanly() {
    struct Seq(VecDeque<Event>);
    impl Events for Seq {
        fn poll(&mut self, _: Duration) -> std::io::Result<bool> { Ok(!self.0.is_empty()) }
        fn read(&mut self) -> std::io::Result<Event> { Ok(self.0.pop_front().unwrap()) }
    }
    let mut draws = 0;
    let mut dash = Dash::new(BinpkgMode::default(), vec![]);
    let mut ev = Seq([Event::Key(key(KeyCode::Char('4'))), Event::Resize(100, 40), Event::Key(key(KeyCode::Esc))].into());
    drive(&mut dash, &mut ev, &mut |_| { draws += 1; Ok(Hit::default()) }, false, &|| false, &mut |_| Tick::default()).unwrap();
    assert_eq!(draws, 3, "initial + after '4' + after resize (Esc exits before drawing)");
    // SIGTERM flag: returns None without any event
    let mut dash = Dash::new(BinpkgMode::default(), vec![]);
    let mut ev = Seq(VecDeque::new());
    assert!(drive(&mut dash, &mut ev, &mut |_| Ok(Hit::default()), false, &|| true, &mut |_| Tick::default()).unwrap().is_none());
}


#[test]
fn background_results_redraw_and_polling_slows_down_when_done() {
    struct Idle(Vec<Duration>);
    impl Events for Idle {
        fn poll(&mut self, t: Duration) -> std::io::Result<bool> {
            self.0.push(t);
            Ok(self.0.len() > 8) // after 8 idle polls, deliver the Esc below
        }
        fn read(&mut self) -> std::io::Result<Event> {
            Ok(Event::Key(key(KeyCode::Esc)))
        }
    }
    let mut ev = Idle(vec![]);
    let mut draws = 0;
    let mut n = 0;
    let mut dash = Dash::new(BinpkgMode::default(), vec![]);
    drive(&mut dash, &mut ev, &mut |_| { draws += 1; Ok(Hit::default()) }, false, &|| false, &mut |d| {
        n += 1;
        match n {
            3 => { d.status = "half".into(); Tick { changed: true, pending: true } }
            4 => { d.status = "done".into(); Tick { changed: true, pending: false } }
            1..=2 => Tick { changed: false, pending: true },
            _ => Tick::default(),
        }
    }).unwrap();
    assert_eq!(draws, 3, "initial frame + one redraw per arriving result");
    use port_cli::ui::app::PENDING_WAKE;
    assert_eq!(&ev.0[..3], &[PENDING_WAKE, PENDING_WAKE, PENDING_WAKE], "fast polling while results are pending");
    assert!(ev.0[3..].iter().all(|t| *t == IDLE_WAKE), "back to one wakeup per second afterwards");
}

#[test]
fn plan_marks_actions_that_will_ask_for_sudo() {
    let mut d = Dash::new(BinpkgMode::default(), vec![]);
    d.elevating = true;
    type_str(&mut d, "1,4");
    d.on_key(key(KeyCode::Enter));
    let (text, _) = render(&d);
    let update = text.lines().find(|l| l.contains("Update system")).unwrap();
    let search = text.lines().find(|l| l.contains("Search packages")).unwrap();
    assert!(update.contains("[sudo]") && !search.contains("[sudo]"), "{text}");
    let mut root = Dash::new(BinpkgMode::default(), vec![]);
    type_str(&mut root, "1");
    root.on_key(key(KeyCode::Enter));
    assert!(!render(&root).0.contains("[sudo]"), "no marker when already root");
}
