use port_cli::ui::menu::{parse_queue, MenuItem, ITEMS};

#[test]
fn comma_queue_in_order() {
    assert_eq!(parse_queue("1,2,3").unwrap(), vec![MenuItem::Update, MenuItem::Install, MenuItem::Remove]);
    assert_eq!(parse_queue("7, 1").unwrap(), vec![MenuItem::Maintenance, MenuItem::Update]);
}

#[test]
fn rejects_garbage_and_mixed_exit() {
    let (past_end, with_exit) = ((ITEMS.len() + 1).to_string(), format!("1,{}", ITEMS.len()));
    for bad in ["", "0", past_end.as_str(), "a,b", "1,,x", with_exit.as_str()] {
        assert!(parse_queue(bad).is_err(), "{bad}");
    }
}

#[test]
fn duplicates_collapse() {
    assert_eq!(parse_queue("4,4").unwrap(), vec![MenuItem::Search]);
}
