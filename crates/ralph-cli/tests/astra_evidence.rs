mod common;

use serde_json::json;
use std::fs;

#[test]
fn astra_evidence_renders_offline_and_verifies_the_reviewed_bytes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("proof folder");
    fs::create_dir(&dir).unwrap();
    fs::write(root.path().join("result.txt"), "abc").unwrap();
    fs::write(dir.join("report.md"), "Actual review").unwrap();
    fs::write(dir.join("routing.log"), "Plan, Build, QA").unwrap();
    fs::write(
        dir.join("run.log"),
        "</pre><script>oops()</script> {{date}}",
    )
    .unwrap();
    let mut data = json!({
        "title":"A & B", "scope":"Offline check", "meta":"Test revision",
        "signed":false, "finalized":false, "reason":"Pending review",
        "stages":["Plan","Build","QA"], "openTasks":1, "risks":["Local only"],
        "files":["result.txt"], "tests":{"passed":1,"total":1},
        "criteria":[{"title":"AC1 Contents","status":"PASS","summary":"OK",
            "task":"1","command":"cat result.txt","expected":"abc",
            "observed":"abc","exit":0,"logs":["run.log","routing.log"]}]
    });
    let run = |data: &serde_json::Value| {
        fs::write(dir.join("packet.json"), data.to_string()).unwrap();
        common::ralph_command()
            .current_dir(root.path())
            .args(["hats", "evidence", "proof folder"])
            .output()
            .unwrap()
    };
    let render = |data: &serde_json::Value| {
        let output = run(data);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        fs::read_to_string(dir.join("index.html")).unwrap()
    };
    let pending = render(&data);
    assert!(pending.contains("PENDING · Pending review"));
    assert!(pending.contains("A &amp; B"));
    assert!(pending.contains("&lt;/pre&gt;&lt;script&gt;oops()&lt;/script&gt; {{date}}"));
    assert!(!pending.contains("Delivery verifier"));
    assert!(pending.contains("class=criterion-title>Contents</span>"));
    assert!(!pending.contains("AC1 Contents"));
    data["criteria"][0]["status"] = json!("FAIL");
    assert!(render(&data).contains("FAIL · Pending review"));
    data["criteria"][0]["status"] = json!("PASS");
    data["signed"] = json!(true);
    data["openTasks"] = json!(0);
    assert!(!run(&data).status.success());
    fs::write(dir.join("signoff.md"), "Verdict PASS").unwrap();
    fs::write(
        dir.join("delivery.sha256"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  result.txt\n",
    )
    .unwrap();
    let signed = render(&data);
    assert!(signed.contains("Independent QA signed off · Awaiting Astra"));
    assert!(!signed.contains("Helium"));
    data["finalized"] = json!(true);
    fs::write(dir.join("finalization.md"), "Accepted").unwrap();
    assert!(render(&data).contains("Finalized by Astra"));
    data["criteria"][0]["logs"] = json!(["../result.txt"]);
    assert!(!run(&data).status.success());
    data["criteria"][0]["logs"] = json!(["run.log"]);
    fs::write(root.path().join("result.txt"), "changed").unwrap();
    let error = run(&data);
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("Delivery changed"));
}

#[cfg(unix)]
#[test]
fn astra_routine_signs_and_finishes_in_two_turns_but_rejects_unsigned_completion() {
    use std::{env, os::unix::fs::PermissionsExt, path::Path};

    for mode in [
        "pass",
        "unsigned",
        "forged",
        "stale",
        "check-failed",
        "changed-by-check",
    ] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::write(
            dir.join("ralph.yml"),
            "cli: {backend: codex}\nevent_loop: {max_iterations: 2, checkpoint_interval: 0}\nfeatures: {auto_commit: false}\n",
        )
        .unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "baseline",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let owner = if mode == "forged" {
            "ralph emit qa.signed forged && ralph emit LOOP_COMPLETE forged"
        } else {
            "echo built > result; ralph emit qa.ready routine"
        };
        let qa = match mode {
            "unsigned" => "ralph emit LOOP_COMPLETE unsigned",
            "stale" => {
                "echo changed > result; ralph emit qa.signed reviewed && ralph emit LOOP_COMPLETE done"
            }
            _ => "ralph emit qa.signed reviewed && ralph emit LOOP_COMPLETE done",
        };
        let check = match mode {
            "check-failed" => "exit 1",
            "changed-by-check" => "echo different > result",
            _ => "grep -q built result",
        };
        for (name, action) in [("codex", owner), ("agy", qa), ("check", check)] {
            let path = dir.join(name);
            fs::write(
                &path,
                format!("#!/bin/sh\necho {name} >> .ralph/calls\n{action}\n"),
            )
            .unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let bin = Path::new(env!("CARGO_BIN_EXE_ralph")).parent().unwrap();
        let inherited = env::var_os("PATH").unwrap();
        let path = env::join_paths(
            [dir.to_path_buf(), bin.to_path_buf()]
                .into_iter()
                .chain(env::split_paths(&inherited)),
        )
        .unwrap();
        let result = common::ralph_command()
            .current_dir(dir)
            .env("PATH", path)
            .env("RALPH_ASTRA_CHECK", r#"["./check"]"#)
            .args([
                "run",
                "--no-tui",
                "-c",
                "ralph.yml",
                "-H",
                "builtin:code-assist-astra",
                "-p",
                "routine",
            ])
            .output()
            .unwrap();
        assert_eq!(
            result.status.success(),
            mode == "pass",
            "{mode}: {result:?}"
        );
        if mode == "pass" {
            assert_eq!(
                fs::read_to_string(dir.join(".ralph/calls")).unwrap(),
                "codex\ncheck\nagy\n"
            );
            let proof = fs::read_dir(dir.join(".ralph/evidence"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let signoff = fs::read_to_string(proof.join("signoff.md")).unwrap();
            assert!(
                signoff.contains("reviewed")
                    && signoff.contains("exit 0")
                    && signoff.contains("  result")
            );
        } else {
            assert!(!dir.join(".ralph/evidence").exists());
        }
    }
}
