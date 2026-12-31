//! Mode detection, polyglot stack discovery, and path helpers for `ralph factory`.

use regex::Regex;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(crate) const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "data",
    "target",
    ".ralph",
    ".ralph-invariants",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
];

pub(crate) const SRC_EXTS: &[&str] = &[
    "js", "mjs", "cjs", "ts", "tsx", "jsx", "py", "rs", "go", "sh", "blood",
];

pub(crate) const JS_EXTS: &[&str] = &["js", "mjs", "cjs"];
pub(crate) const JS_TS_EXTS: &[&str] = &["js", "mjs", "cjs", "ts", "tsx", "jsx"];

/// Execution mode for Software Factory checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FactoryMode {
    Container,
    Codebase,
}

/// Discovered polyglot verification commands for a codebase workspace.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub(crate) struct DiscoveredCommands {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) check: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) typecheck: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) test: Option<String>,
}

/// Summary of the detected repository stack and commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StackDetection {
    pub(crate) stack: &'static str,
    pub(crate) commands: DiscoveredCommands,
}

static MAINT_PRIMARY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(sanitize[\s_-]+(the[\s]+|this[\s]+|a[\s]+)?(git|repo|repository|history|commit)|git[\s]+(filter-repo|filter-branch|reflog|fsck|gc)|rewrite[\s]+(the[\s]+|this[\s]+)?(git[\s]+)?history|bfg[\s]+repo|scrub[\s]+(the[\s]+|this[\s]+)?(git|repo|repository|history|secret|key|token|credential)|purge[\s]+(from[\s]+)?(git[\s]+)?history|redact[\s]+(secret|key|token|credential|pii))",
    )
    .expect("valid maint primary regex")
});

static MAINT_ACTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(remove|strip|redact|scrub|purge|clean|delete|replace|sanitize)")
        .expect("valid maint action regex")
});

static MAINT_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(leaked|exposed|api[\s_-]*key|secret[\s_-]*key|access[\s_-]*key|aws_access_key|aws_secret|huggingface|hf_token|(api|auth|access|bearer|secret|private|hf)[\s_-]*token|private[\s]+key|credential|sensitive[\s]+(data|info|key|token|secret))",
    )
    .expect("valid maint secret regex")
});

static MAINT_REPO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(git[\s]+(repo|repository|history|commit|log|branch)|commit[\s]+history|working[\s]+tree|repository)")
        .expect("valid maint repo regex")
});

static CODEBASE_INTENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(cargo[\s]+(test|check|clippy|build)|npm[\s]+test|node[\s]+--test|pytest|unittest|go[\s]+(test|vet)|blood[\s]+(--frozen[\s]+)?(check|lint|test|build)|(unit|integration|regression)[\s]+test|(add|write|run|fix)[\s]+([a-zA-Z]+[\s]+)?tests|test[\s]+suite|(all|failing)[\s]+tests|tests[\s]+pass|AGENTS\.md|milestone|endpoint|rest[\s]+api|graphql|sql[\s]+injection|sqli|(^|[^a-zA-Z0-9_])xss([^a-zA-Z0-9_]|$)|middleware|database|schema|migration|implement[\s]+|build[\s]+(a|an|the)[\s]+(app|api|server|service|cli|web|tool|library|crate|package))",
    )
    .expect("valid codebase intent regex")
});

/// Detects container vs codebase mode, matching v2.4 root-only and maintenance-guard rules.
pub(crate) fn detect_mode(root: &Path, mode_override: Option<&str>) -> FactoryMode {
    match mode_override {
        Some("container") => return FactoryMode::Container,
        Some("codebase") => return FactoryMode::Codebase,
        _ => {}
    }

    let has_root_manifest = root.join(".git").exists()
        || root.join("package.json").is_file()
        || root.join("Cargo.toml").is_file()
        || root.join("pyproject.toml").is_file()
        || root.join("go.mod").is_file()
        || root.join("package.blood").is_file();

    if !has_root_manifest {
        return FactoryMode::Container;
    }

    let prompt_path = root.join("PROMPT.md");
    if prompt_path.is_file()
        && !root.join("AGENTS.md").is_file()
        && let Ok(prompt) = fs::read_to_string(&prompt_path)
    {
        let is_maint = MAINT_PRIMARY_RE.is_match(&prompt)
            || (MAINT_ACTION_RE.is_match(&prompt)
                && MAINT_SECRET_RE.is_match(&prompt)
                && MAINT_REPO_RE.is_match(&prompt));
        if is_maint && !CODEBASE_INTENT_RE.is_match(&prompt) {
            return FactoryMode::Container;
        }
    }

    FactoryMode::Codebase
}

/// Returns true when `COMPASS.md` is present as a regular file at workspace root.
pub(crate) fn compass_present(root: &Path) -> bool {
    root.join("COMPASS.md").is_file()
}

/// Returns file extension (without leading dot), if any.
pub(crate) fn file_ext(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("")
}

/// Checks if a file path is classified as a test file relative to `root`.
pub(crate) fn is_test_path(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    for comp in rel.components() {
        let part = comp.as_os_str().to_string_lossy();
        if matches!(part.as_ref(), "test" | "tests" | "__tests__") {
            return true;
        }
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let ext = file_ext(path);
    name.contains(".test.")
        || name.contains("_test.")
        || (name.starts_with("test_") && matches!(ext, "py" | "blood"))
        || name.ends_with("_tests.blood")
}

/// Returns true if any relative path component belongs to `SKIP_DIRS`.
pub(crate) fn has_skip_dir(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components().any(|comp| {
        let part = comp.as_os_str().to_string_lossy();
        SKIP_DIRS.contains(&part.as_ref())
    })
}

/// Walks workspace files in sorted deterministic order while pruning `SKIP_DIRS`.
pub(crate) fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk_recursive(root, &mut out);
    out
}

fn walk_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if !SKIP_DIRS.contains(&name_str.as_ref()) {
                dirs.push(path);
            }
        } else if file_type.is_file() {
            files.push(path);
        }
    }
    dirs.sort();
    files.sort();
    out.extend(files);
    for sub in dirs {
        walk_recursive(&sub, out);
    }
}

/// Locates an executable on `PATH`.
pub(crate) fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Locates a local `node_modules/.bin/<name>` binary or falls back to `PATH`.
pub(crate) fn find_node_bin(root: &Path, name: &str) -> Option<PathBuf> {
    let local = root.join("node_modules").join(".bin").join(name);
    if is_executable_file(&local) {
        return Some(local);
    }
    find_in_path(name)
}

/// Returns true if `path` exists as a file and has an executable permission bit on Unix.
pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Detects available baseline shell/dev tools for container-mode probe reporting.
pub(crate) fn detect_container_tools() -> String {
    const CANDIDATES: &[&str] = &[
        "sh", "bash", "python3", "node", "npm", "gcc", "g++", "clang", "rustc", "cargo", "go",
        "blood", "git", "make", "pytest", "sqlite3", "perl", "awk",
    ];
    CANDIDATES
        .iter()
        .filter(|name| find_in_path(name).is_some())
        .copied()
        .collect::<Vec<_>>()
        .join(", ")
}

/// Returns a sorted comma-separated preview (up to 40 entries) of the workspace root.
pub(crate) fn workspace_entries_preview(root: &Path) -> String {
    let Ok(entries) = fs::read_dir(root) else {
        return String::new();
    };
    let mut names = BTreeSet::new();
    for entry in entries.flatten() {
        names.insert(entry.file_name().to_string_lossy().into_owned());
    }
    names.into_iter().take(40).collect::<Vec<_>>().join(",")
}

/// Parses `package.json` safely into a JSON object when present.
pub(crate) fn read_package_json(root: &Path) -> Option<Result<serde_json::Value, String>> {
    let path = root.join("package.json");
    if !path.is_file() {
        return None;
    }
    match fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str(&raw) {
            Ok(val) => Some(Ok(val)),
            Err(err) => Some(Err(err.to_string())),
        },
        Err(err) => Some(Err(err.to_string())),
    }
}

/// Discovers stack and verification commands using polyglot manifest priority.
pub(crate) fn discover_stack(
    root: &Path,
    has_node_tests: bool,
    has_py_tests: bool,
) -> StackDetection {
    let has_cargo = root.join("Cargo.toml").is_file() && find_in_path("cargo").is_some();
    let has_go = root.join("go.mod").is_file() && find_in_path("go").is_some();
    let has_blood = root.join("package.blood").is_file() && find_in_path("blood").is_some();
    let has_pkg = root.join("package.json").is_file();

    if has_cargo {
        return StackDetection {
            stack: "rust",
            commands: DiscoveredCommands {
                check: Some("cargo check --offline".to_string()),
                lint: None,
                typecheck: None,
                build: None,
                test: Some("cargo test --offline".to_string()),
            },
        };
    }

    if has_go {
        return StackDetection {
            stack: "go",
            commands: DiscoveredCommands {
                check: Some("go vet ./...".to_string()),
                lint: None,
                typecheck: None,
                build: None,
                test: Some("go test -v ./...".to_string()),
            },
        };
    }

    if has_blood {
        return StackDetection {
            stack: "blood",
            commands: DiscoveredCommands {
                check: Some("blood --frozen check".to_string()),
                lint: Some("blood --frozen lint".to_string()),
                typecheck: None,
                build: Some("blood --frozen build".to_string()),
                test: Some("blood --frozen test".to_string()),
            },
        };
    }

    if has_pkg && find_in_path("node").is_some() && (has_node_tests || !has_py_tests) {
        let pkg = read_package_json(root).and_then(Result::ok);
        let scripts = pkg.as_ref().and_then(|v| v.get("scripts"));
        let test_script = scripts
            .and_then(|s| s.get("test"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let build_script = scripts
            .and_then(|s| s.get("build"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let typecheck = (root.join("tsconfig.json").is_file()
            && find_node_bin(root, "tsc").is_some())
        .then(|| "tsc --noEmit -p .".to_string());
        let build = (!build_script.is_empty()
            && build_script.contains("esbuild")
            && find_node_bin(root, "esbuild").is_some()
            && find_in_path("npm").is_some())
        .then(|| "npm run build --silent".to_string());
        let test = if test_script == "node --test" {
            Some("node --test --test-reporter=tap".to_string())
        } else if !test_script.is_empty()
            && !test_script
                .to_ascii_lowercase()
                .contains("no test specified")
        {
            Some("npm test --silent".to_string())
        } else {
            None
        };
        return StackDetection {
            stack: "node",
            commands: DiscoveredCommands {
                check: None,
                lint: None,
                typecheck,
                build,
                test,
            },
        };
    }

    if has_py_tests {
        let test = if find_in_path("pytest").is_some() {
            Some("pytest -q".to_string())
        } else {
            Some("python3 -m unittest discover -q".to_string())
        };
        return StackDetection {
            stack: "python",
            commands: DiscoveredCommands {
                check: None,
                lint: None,
                typecheck: None,
                build: None,
                test,
            },
        };
    }

    if is_executable_file(&root.join("scripts").join("verify.sh")) {
        return StackDetection {
            stack: "script",
            commands: DiscoveredCommands {
                check: None,
                lint: None,
                typecheck: None,
                build: None,
                test: Some("scripts/verify.sh".to_string()),
            },
        };
    }

    StackDetection {
        stack: "unknown",
        commands: DiscoveredCommands::default(),
    }
}
