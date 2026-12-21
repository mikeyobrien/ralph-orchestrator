//! Git-backed fixtures shared by the merge queue and merge button suites.

use crate::common;
use anyhow::Result;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn git(root: &Path, args: &[&str]) -> Result<()> {
    Command::new("git").args(args).current_dir(root).output()?;
    Ok(())
}

pub fn commit(root: &Path, file: &str, subject: &str) -> Result<()> {
    git(root, &["add", file])?;
    git(root, &["commit", "-m", subject])
}

/// The button tests use main explicitly. Queue tests exercise the Git default.
pub fn setup_workspace(initial_branch: Option<&str>) -> Result<TempDir> {
    let temp = TempDir::new()?;
    let root = temp.path();
    match initial_branch {
        Some(branch) => git(root, &["init", &format!("--initial-branch={branch}")])?,
        None => git(root, &["init"])?,
    }
    git(root, &["config", "user.email", "test@example.com"])?;
    git(root, &["config", "user.name", "Test User"])?;
    fs::write(root.join("README.md"), "# Test Repo")?;
    commit(root, ".", "Initial commit")?;
    fs::create_dir_all(root.join(".ralph"))?;
    Ok(temp)
}

/// Run ralph loops command with given args in the temp directory.
pub fn ralph_loops(temp_path: &Path, args: &[&str]) -> std::process::Output {
    common::ralph_command()
        .arg("loops")
        .args(args)
        .current_dir(temp_path)
        .output()
        .expect("Failed to execute ralph loops command")
}
