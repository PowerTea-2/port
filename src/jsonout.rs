//! `--json`: machine-readable output for read-only commands. Stable keys, no colors, no Larry.
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};

pub static JSON: AtomicBool = AtomicBool::new(false);

pub fn on() -> bool {
    JSON.load(Ordering::SeqCst)
}

pub fn emit(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".into()));
}

pub fn level(l: &crate::workflow::check::Level) -> &'static str {
    use crate::workflow::check::Level;
    match l {
        Level::Ok => "ok",
        Level::Warn => "warn",
        Level::Fail => "fail",
        Level::Info => "info",
    }
}

pub fn findings(f: &[crate::workflow::check::Finding], exit: i32) -> Value {
    json!({
        "exit": exit,
        "findings": f.iter().map(|x| json!({"level": level(&x.level), "name": x.name, "detail": x.detail})).collect::<Vec<_>>(),
    })
}

pub fn clean_report(cats: &[crate::workflow::clean_report::Category]) -> Value {
    use crate::workflow::clean_report::Tier;
    json!({"categories": cats.iter().map(|c| json!({
        "tier": match c.tier { Tier::T1 => 1, Tier::T2 => 2, Tier::T3 => 3 },
        "name": c.name,
        "items": c.items.len(),
        "allocated_bytes": c.bytes(),
        "action": c.action,
        "note": c.note,
    })).collect::<Vec<_>>()})
}

pub fn stats(s: &crate::extras::Stats) -> Value {
    json!({
        "packages": s.packages,
        "total_secs": s.total_secs,
        "longest": s.longest.as_ref().map(|(p, d)| json!({"package": p, "secs": d})),
        "busiest_month": s.busiest_month.as_ref().map(|(m, n)| json!({"month": m, "packages": n})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::check::{Finding, Level};

    #[test]
    fn shapes_are_stable() {
        let f = vec![Finding { level: Level::Warn, name: "x".into(), detail: "d".into() }];
        let v = findings(&f, 1);
        assert_eq!(v["exit"], 1);
        assert_eq!(v["findings"][0]["level"], "warn");
        assert_eq!(stats(&crate::extras::Stats::default())["packages"], 0);
        assert!(stats(&crate::extras::Stats::default())["longest"].is_null());
    }
}
