//! Run from the fixture workspace with its local configuration.
use std::path::Path;
use std::process::Output;

pub fn with_config(root: &Path, args: &[&str]) -> std::io::Result<Output> {
    crate::common::ralph_command()
        .arg("run")
        .args(args)
        .arg("--config")
        .arg(root.join("ralph.yml"))
        .current_dir(root)
        .output()
}
