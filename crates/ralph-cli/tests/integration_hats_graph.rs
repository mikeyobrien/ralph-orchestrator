//! Local graph formats must never start a backend.

#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
fn hats_graph_renders_locally_unless_ai_is_requested() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("ralph.yml"), "{}\n").unwrap();
    fs::write(
        root.join("hats.yml"),
        "hats:\n  builder:\n    name: Builder\n    triggers: [build.task]\n    publishes: [build.done]\n",
    )
    .unwrap();
    let backend = root.join("claude");
    // Drain the prompt before exiting so the parent can finish writing to stdin.
    fs::write(
        &backend,
        "#!/bin/sh\n: > called\nwhile IFS= read -r line; do :; done\necho 'fake diagram'\n",
    )
    .unwrap();
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).unwrap();
    let render = |options: &[&str]| {
        let output = common::ralph_command()
            .current_dir(root)
            .env("HOME", root)
            .env("PATH", root)
            .args(["hats", "graph", "-H", "hats.yml"])
            .args(options)
            .output()
            .unwrap();
        assert!(output.status.success(), "{options:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    let default = render(&[]);
    assert!(!root.join("called").exists());
    for format in ["unicode", "ascii", "compact", "mermaid"] {
        let args = ["--format", format, "--backend", "claude"];
        let graph = render(&args);
        assert_eq!(graph, render(&args));
        assert!(!root.join("called").exists(), "{format} called the backend");
        assert!(graph.contains("Builder"));
        if format == "unicode" {
            assert_eq!(default, graph);
        }
    }

    let ai = render(&["--format", "ai", "--backend", "claude"]);
    assert!(root.join("called").exists());
    assert!(ai.contains("fake diagram"));
}

#[test]
fn hats_graph_help_describes_local_and_model_formats() {
    let output = common::ralph_command()
        .args(["hats", "graph", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(help.contains("unicode, ascii, compact or mermaid locally"));
    assert!(help.contains("Only ai calls a model and uses tokens"));
}
