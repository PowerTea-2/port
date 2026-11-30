use port_cli::workflow::journal::{self, Record};
use std::io::Write;

fn rec(id: &str, state: &str, end: u64) -> Record {
    Record {
        id: id.into(),
        state: state.into(),
        requested: "mesa".into(),
        atom: "=media-libs/mesa-24.1.0:0::gentoo".into(),
        start: 100,
        end,
        log: "/var/log/port/x.log".into(),
        ..Default::default()
    }
}

#[test]
fn truncated_final_line_is_skipped_not_fatal() {
    let d = tempfile::tempdir().unwrap();
    let p = journal::path_in(d.path());
    journal::append(&p, &rec("a", "success", 160)).unwrap();
    // a crash mid-write leaves a partial line without newline
    let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
    f.write_all(b"{\"id\":\"b\",\"state\":\"succ").unwrap();
    drop(f);
    let l = journal::load(&p);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].id, "a");
    // garbage in the middle is skipped too
    std::fs::write(&p, format!("{}\nnot json\n\n{}\n", serde_json::to_string(&rec("a", "success", 1)).unwrap(), serde_json::to_string(&rec("c", "failed", 2)).unwrap())).unwrap();
    assert_eq!(journal::load(&p).len(), 2);
}

#[test]
fn each_record_is_exactly_one_line() {
    let d = tempfile::tempdir().unwrap();
    let p = journal::path_in(d.path());
    let mut r = rec("a", "success", 1);
    r.requested = "line\nbreak \"quoted\"".into();
    journal::append(&p, &r).unwrap();
    let t = std::fs::read_to_string(&p).unwrap();
    assert_eq!(t.lines().count(), 1);
    assert_eq!(journal::load(&p)[0].requested, r.requested);
}

#[test]
fn rotation_keeps_every_record_and_its_log_link() {
    let d = tempfile::tempdir().unwrap();
    let p = journal::path_in(d.path());
    for i in 0..30 {
        journal::append_with_limit(&p, &rec(&format!("r{i}"), "success", 100 + i), 2000).unwrap();
    }
    assert!(d.path().join("history.jsonl.1").exists(), "rotated");
    let all = journal::load(&p);
    // one rotated generation is kept: the oldest records may age out, the newest never do
    assert!(all.len() > 10 && all.len() <= 30, "{}", all.len());
    let mut ids: Vec<_> = all.iter().map(|r| r.id.clone()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), all.len(), "no duplicates");
    assert!(all.iter().any(|r| r.id == "r29"));
    assert!(all.iter().all(|r| r.log == "/var/log/port/x.log"), "links survive rotation");
    assert!(std::fs::metadata(&p).unwrap().len() < 2000 + 500);
}

#[test]
fn concurrent_writers_and_readers_do_not_corrupt_or_double_count() {
    let d = tempfile::tempdir().unwrap();
    let p = journal::path_in(d.path());
    // limit large enough for exactly one rotation, so no generation is dropped
    let limit = 40_000;
    let mut hs = Vec::new();
    for t in 0..4 {
        let p = p.clone();
        hs.push(std::thread::spawn(move || {
            for i in 0..50 {
                journal::append_with_limit(&p, &rec(&format!("t{t}-{i}"), "success", 100), limit).unwrap();
            }
        }));
    }
    for _ in 0..2 {
        let p = p.clone();
        hs.push(std::thread::spawn(move || {
            for _ in 0..20 {
                let n = journal::load(&p).len();
                assert!(n <= 200);
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    let all = journal::load(&p);
    assert_eq!(all.len(), 200);
    let mut ids: Vec<_> = all.iter().map(|r| r.id.clone()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 200);
}

#[test]
fn legacy_toml_journal_is_still_read() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        journal::legacy_path_in(d.path()),
        "[[rebuild]]\nid = \"old\"\nstate = \"success\"\nrequested = \"x\"\ninstalled_version = \"1\"\nslot = \"0\"\natom = \"=a/b-1\"\nstart = 5\nend = 9\nexit = 0\nlog = \"\"\noverrides = []\n",
    )
    .unwrap();
    let p = journal::path_in(d.path());
    journal::append(&p, &rec("new", "success", 50)).unwrap();
    let ids: Vec<_> = journal::load(&p).into_iter().map(|r| r.id).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"old".to_string()));
}
