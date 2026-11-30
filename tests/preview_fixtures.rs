//! Parser tests against fixtures in tests/fixtures/ (each records Portage version, command, origin).
use port_cli::workflow::preview::{bucket, parse, render};
use proptest::prelude::*;

fn fixtures() -> Vec<(String, String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("pretend-") {
            continue;
        }
        let t = std::fs::read_to_string(e.path()).unwrap();
        let meta: String = t.lines().filter(|l| l.starts_with("#@ ")).collect::<Vec<_>>().join("\n");
        let body: String = t.lines().filter(|l| !l.starts_with("#@ ")).map(|l| format!("{l}\n")).collect();
        v.push((name, meta, body));
    }
    assert!(v.len() >= 3);
    v
}

#[test]
fn every_fixture_records_version_command_and_origin() {
    for (n, meta, _) in fixtures() {
        for key in ["#@ portage: ", "#@ command: ", "#@ origin: "] {
            assert!(meta.contains(key), "{n} lacks {key}");
        }
    }
}

#[test]
fn fixtures_parse_and_bucket() {
    for (n, _, body) in fixtures() {
        let p = parse(&body).unwrap_or_else(|e| panic!("{n}: {e}"));
        assert!(p.complete, "{n}");
        let b = bucket(&p, "media-libs/mesa");
        assert_eq!(b.target.len(), 1, "{n}");
        let r = render(&p, &b);
        match n.as_str() {
            "pretend-with-news.txt" => {
                assert!(r.contains("news items need reading"), "leading warnings must be surfaced");
            }
            "pretend-unexpected.txt" => {
                assert_eq!(b.unexpected.len(), 2);
                assert!(r.contains("WARNING"));
            }
            _ => assert_eq!(b.expected.len(), 1),
        }
    }
}

fn is_real_line(body: &str, line: &str) -> bool {
    body.lines().any(|l| l == line)
}

proptest! {
    /// Any truncation: either a ParseError carrying the exact raw text, or entries that are
    /// complete lines of the original. A confirmed plan is never a strict subset.
    #[test]
    fn truncation_never_yields_a_partial_guess(idx in 0usize..2000, which in 0usize..3) {
        let fx = fixtures();
        let (_, _, body) = &fx[which % fx.len()];
        let cut = body.char_indices().map(|(i, _)| i).chain(std::iter::once(body.len())).nth(idx % (body.chars().count() + 1)).unwrap();
        let t = &body[..cut];
        match parse(t) {
            Err(e) => prop_assert_eq!(e.raw, t),
            Ok(p) => {
                prop_assert!(p.entries.iter().all(|e| is_real_line(body, &e.raw)));
                if p.complete {
                    let full = parse(body).unwrap();
                    prop_assert_eq!(p.entries.len(), full.entries.len());
                }
            }
        }
    }

    /// Reordering or dropping lines: same guarantee.
    #[test]
    fn reordering_never_yields_a_partial_guess(seed in any::<u64>(), which in 0usize..3, drop in 0usize..4) {
        let fx = fixtures();
        let (_, _, body) = &fx[which % fx.len()];
        let mut lines: Vec<&str> = body.lines().collect();
        let n = lines.len();
        let mut s = seed;
        for i in (1..n).rev() {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            lines.swap(i, (s >> 33) as usize % (i + 1));
        }
        lines.truncate(n.saturating_sub(drop));
        let t: String = lines.iter().map(|l| format!("{l}\n")).collect();
        match parse(&t) {
            Err(e) => prop_assert_eq!(e.raw, t),
            Ok(p) => {
                prop_assert!(p.entries.iter().all(|e| is_real_line(body, &e.raw)));
                if p.complete {
                    prop_assert_eq!(p.entries.len(), parse(body).unwrap().entries.len());
                }
            }
        }
    }
}
