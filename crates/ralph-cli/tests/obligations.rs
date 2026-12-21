mod common;

use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const RECORD: &str = "ralph.obligations.json";

fn git(root: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false"
            ])
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}

fn run(root: &Path, args: &[&str]) -> Output {
    common::ralph_command()
        .current_dir(root)
        .args(["tools", "obligations"])
        .args(args)
        .output()
        .unwrap()
}

fn review(root: &Path, args: &[&str], ok: bool) -> Value {
    let out = run(root, args);
    assert_eq!(out.status.success(), ok, "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn repo() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("usage"), "old").unwrap();
    fs::create_dir(root.join("ui")).unwrap();
    fs::write(
        root.join(RECORD),
        json!([
            {"id":"order","behavior":"first seen","paths":["usage"],"check":"ordering regression"},
            {"id":"ui","behavior":"mobile fits","paths":["ui/"],"check":"touch marker"},
            {"id":"other","behavior":"stable","paths":["ui-old/"],"check":"unrelated"}
        ])
        .to_string(),
    )
    .unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "baseline"]);
    tmp
}

#[test]
fn obligations_reuse_unchanged_passes_and_stop_repeated_failures() {
    let tmp = repo();
    let root = tmp.path();
    assert_eq!(review(root, &[], true)["checks"], json!([]));
    fs::remove_file(root.join("usage")).unwrap();
    fs::write(root.join("ui/new"), "new").unwrap();
    let mut plan = review(root, &[], true);
    assert_eq!(plan["total"], 3);
    assert_eq!(plan["checks"].as_array().unwrap().len(), 2);
    assert_eq!(plan["checks"][0]["id"], "order");
    assert_eq!(plan["checks"][1]["id"], "ui");
    let results = ["--results", "review.json"];
    let save = |p: &Value| fs::write(root.join("review.json"), p.to_string()).unwrap();
    save(&plan);
    assert_eq!(review(root, &results, false)["action"], "verify");
    plan["checks"][0]["status"] = json!("fail");
    plan["checks"][0]["evidence"] = json!("missing export");
    plan["checks"][1]["status"] = json!("pass");
    plan["checks"][1]["evidence"] = json!("390px no overflow");
    save(&plan);
    assert_eq!(review(root, &results, false)["action"], "repair");
    assert_eq!(
        review(
            root,
            &["--results", "review.json", "--previous", "review.json"],
            false
        )["action"],
        "diagnose"
    );
    fs::write(root.join("usage"), "repaired").unwrap();
    let mut next = review(root, &results, false);
    assert_eq!(next["checks"][1]["status"], "pass");
    assert_eq!(next["checks"][0]["status"], "unverified");
    next["checks"][0]["status"] = json!("pass");
    save(&next);
    assert_eq!(review(root, &results, false)["action"], "verify");
    next["checks"][0]["evidence"] = json!("order check passed");
    save(&next);
    assert_eq!(review(root, &results, true)["action"], "ready");
    assert!(!root.join("marker").exists());
}

#[test]
fn obligations_require_explicit_replacement_and_reject_duplicate_ids() {
    let tmp = repo();
    let root = tmp.path();
    let file = root.join(RECORD);
    let mut data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let save = |d: &Value| fs::write(&file, d.to_string()).unwrap();
    fs::remove_file(&file).unwrap();
    assert!(!run(root, &[]).status.success());
    data[0]["behavior"] = json!("sort by name");
    save(&data);
    assert!(!run(root, &[]).status.success());
    data[0]["id"] = json!("sorted");
    data[0]["replaces"] = json!("order");
    save(&data);
    assert!(!run(root, &[]).status.success());
    data[0]["reason"] = json!("approved new ordering");
    save(&data);
    assert_eq!(review(root, &[], true)["checks"][0]["id"], "sorted");
    data[0]["id"] = json!("ui");
    save(&data);
    assert!(!run(root, &[]).status.success());
}
