//! Live CLI smoke tests for `ralph swarm post` and `ralph swarm read`.

use std::fs;
use std::process::Command;
use tempfile::TempDir;

#[test]
fn swarm_post_and_read_dedup_wave_filter_and_concurrent_flock_safety() {
    let ralph_bin = env!("CARGO_BIN_EXE_ralph");
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Empty board reports cleanly.
    let empty = Command::new(ralph_bin)
        .args(["swarm", "read"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(empty.status.success());
    assert_eq!(String::from_utf8_lossy(&empty.stdout), "(empty board)\n");

    // Two workers posting the same normalized finding collapse with seen_by=2[0,1].
    for (worker, scope, summary) in [
        ("0", "src/store.mjs:42", "PRAGMA busy_timeout before WAL"),
        ("1", "SRC/store.mjs:42", "pragma  busy_timeout before wal"),
    ] {
        let out = Command::new(ralph_bin)
            .args([
                "swarm",
                "post",
                "--kind",
                "finding",
                "--scope",
                scope,
                "--summary",
                summary,
                "--ttl",
                "600",
                "--wave",
                "w-hc",
                "--worker",
                worker,
            ])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Expired entry written directly to .ralph/swarm-trails.jsonl evaporates on read.
    let expired = serde_json::json!({
        "ts": "2020-01-01T00:00:00Z",
        "wave": "w-hc",
        "worker": 0,
        "kind": "dead_end",
        "scope": "stale.mjs",
        "ttl_secs": 10,
        "fingerprint": "0123456789abcdef",
        "summary": "should expire"
    });
    fs::create_dir_all(root.join(".ralph")).unwrap();
    let mut existing = fs::read_to_string(root.join(".ralph/swarm-trails.jsonl")).unwrap();
    existing.push_str(&expired.to_string());
    existing.push('\n');
    fs::write(root.join(".ralph/swarm-trails.jsonl"), existing).unwrap();

    let read = Command::new(ralph_bin)
        .args(["swarm", "read", "--wave", "w-hc", "--limit", "10"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(read.status.success());
    let board = String::from_utf8_lossy(&read.stdout);
    assert!(board.contains("[finding] src/store.mjs:42"), "{board}");
    assert!(board.contains("seen_by=2[0,1]"), "{board}");
    assert!(
        !board.contains("stale.mjs"),
        "expired entry must not appear: {board}"
    );

    // Concurrent multi-process flock() safety: 8 parallel writers -> 8 valid JSONL lines.
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let root_buf = root.to_path_buf();
            let bin = ralph_bin.to_string();
            std::thread::spawn(move || {
                Command::new(bin)
                    .args([
                        "swarm",
                        "post",
                        "--kind",
                        "claim",
                        "--scope",
                        &format!("file-{i}.mjs"),
                        "--summary",
                        &format!("auditing file {i}"),
                        "--wave",
                        "w-conc",
                        "--worker",
                        &i.to_string(),
                    ])
                    .current_dir(&root_buf)
                    .output()
                    .unwrap()
            })
        })
        .collect();
    for h in handles {
        let out = h.join().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let raw = fs::read_to_string(root.join(".ralph/swarm-trails.jsonl")).unwrap();
    for line in raw.lines() {
        let parsed: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("corrupted JSONL line under concurrent flock: {e}: {line}"));
        assert!(parsed.get("fingerprint").is_some());
    }
    let conc_read = Command::new(ralph_bin)
        .args(["swarm", "read", "--wave", "w-conc", "--limit", "20"])
        .current_dir(root)
        .output()
        .unwrap();
    let conc_board = String::from_utf8_lossy(&conc_read.stdout);
    assert_eq!(conc_board.lines().count(), 8, "{conc_board}");
}
