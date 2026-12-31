//! Empirical replay of `ProgressWatchdog` against real `agy` NDJSON traces.
//!
//! Runs when `RALPH_STALL_REPLAY_DIR` points at a directory containing
//! `v24-ablation-*` wave subdirectories with `*agy.ndjson` traces. Read-only.

use ralph_adapters::{
    AgySessionState, AgyStreamParser, ProgressWatchdog, WatchdogOnlyHandler,
    dispatch_agy_stream_event,
};
use ralph_core::StallDetectionConfig;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_agy_ndjson(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "repo" || n == ".git" || n == "node_modules")
            {
                continue;
            }
            collect_agy_ndjson(&path, out);
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("agy.ndjson"))
        {
            out.push(path);
        }
    }
}

fn wave_status(ndjson_path: &Path) -> &'static str {
    let Some(parent) = ndjson_path.parent() else {
        return "unknown";
    };
    let grade_path = parent.join("grade.json");
    let Ok(raw) = fs::read_to_string(grade_path) else {
        return "unknown";
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return "unknown";
    };
    if let Some(passed) = json
        .get("pass")
        .or_else(|| json.get("passed"))
        .and_then(serde_json::Value::as_bool)
    {
        return if passed { "pass" } else { "fail" };
    }
    match json
        .get("status")
        .and_then(serde_json::Value::as_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("pass" | "passed") => "pass",
        Some("fail" | "failed") => "fail",
        _ => "unknown",
    }
}

#[test]
fn replay_real_v24_agy_traces_has_zero_false_positives() {
    let Ok(root_str) = std::env::var("RALPH_STALL_REPLAY_DIR") else {
        return;
    };
    let root = PathBuf::from(root_str);
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir(&root) else {
        panic!("RALPH_STALL_REPLAY_DIR not readable: {}", root.display());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("v24-ablation-"))
        {
            collect_agy_ndjson(&path, &mut files);
        }
    }
    files.sort();
    assert!(
        !files.is_empty(),
        "expected v24-ablation-* agy.ndjson files"
    );

    let cfg = StallDetectionConfig::default();
    let mut pass_waves = 0usize;
    let mut fail_waves = 0usize;
    let mut unknown_waves = 0usize;
    let mut pass_trips = Vec::new();
    let mut fail_trips = Vec::new();
    let mut unknown_trips = Vec::new();

    for path in &files {
        let raw = fs::read_to_string(path).expect("read ndjson");
        let mut watchdog = ProgressWatchdog::new(cfg.clone(), None);
        let mut state = AgySessionState::new();
        let mut extracted = String::new();
        let mut trip = None;

        for line in raw.lines() {
            let Some(event) = AgyStreamParser::parse_line(line) else {
                continue;
            };
            let mut handler = WatchdogOnlyHandler::new(&mut watchdog);
            dispatch_agy_stream_event(event, &mut handler, &mut extracted, &mut state, 0);
            if let Some(t) = watchdog.tripped() {
                trip = Some(t.summary());
                break;
            }
        }

        match wave_status(path) {
            "pass" => {
                pass_waves += 1;
                if let Some(t) = trip {
                    pass_trips.push((path.display().to_string(), t));
                }
            }
            "fail" => {
                fail_waves += 1;
                if let Some(t) = trip {
                    fail_trips.push((path.display().to_string(), t));
                }
            }
            _ => {
                unknown_waves += 1;
                if let Some(t) = trip {
                    unknown_trips.push((path.display().to_string(), t));
                }
            }
        }
    }

    println!(
        "v2.4 replay: total={} (pass={pass_waves}, fail={fail_waves}, unknown={unknown_waves}); trips: pass={}, fail={}, unknown={}",
        files.len(),
        pass_trips.len(),
        fail_trips.len(),
        unknown_trips.len()
    );
    for (p, t) in pass_trips
        .iter()
        .chain(fail_trips.iter())
        .chain(unknown_trips.iter())
    {
        println!("  TRIP: {p} -> {t}");
    }
    assert!(
        pass_waves > 0,
        "expected at least one passing v2.4 wave in replay"
    );
    assert!(
        pass_trips.is_empty(),
        "expected 0 false positives on passing v2.4 traces, got: {pass_trips:?}"
    );
}
