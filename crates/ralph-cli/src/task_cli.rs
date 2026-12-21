//! CLI commands for the `ralph task` namespace.
//!
//! Provides subcommands for managing tasks:
//! - `add`: Create a new task
//! - `ensure`: Create or reuse a keyed task
//! - `list`: List all tasks
//! - `ready`: Show unblocked tasks
//! - `start`: Mark a task as in progress
//! - `close`: Mark a task as complete
//! - `reopen`: Reopen a closed/failed task
//! - `show`: Show a single task by ID

use crate::display::{Styled, colors, truncate};
use crate::{resolve_path_from_workspace, resolve_workspace_root};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand, ValueEnum};
use ralph_core::{Task, TaskStatus, TaskStore};
use std::path::PathBuf;

/// Output format for task commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable table format
    #[default]
    Table,
    /// JSON format for programmatic access
    Json,
    /// ID-only output for scripting
    Quiet,
}

/// Task management commands for tracking work items.
#[derive(Parser, Debug)]
pub struct TaskArgs {
    #[command(subcommand)]
    pub command: TaskCommands,

    /// Working directory (default: current directory)
    #[arg(long, global = true)]
    pub root: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum TaskCommands {
    /// Create a new task
    Add(AddArgs),

    /// Create or reuse a task by stable key
    Ensure(EnsureArgs),

    /// List all tasks
    List(ListArgs),

    /// Show unblocked tasks
    Ready(ReadyArgs),

    /// Mark a task as in progress
    Start(StartArgs),

    /// Mark a task as complete
    Close(CloseArgs),

    /// Mark a task as failed
    Fail(FailArgs),

    /// Reopen a closed or failed task
    Reopen(ReopenArgs),

    /// Show a single task by ID
    Show(ShowArgs),
}

/// Arguments for the `task add` command.
#[derive(Parser, Debug)]
pub struct AddArgs {
    /// Task title
    pub title: String,

    /// Priority (1-5, default 3)
    #[arg(short = 'p', long, default_value = "3")]
    pub priority: u8,

    /// Task description
    #[arg(short = 'd', long)]
    pub description: Option<String>,

    /// Task IDs that must complete first (comma-separated)
    #[arg(long)]
    pub blocked_by: Option<String>,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub format: OutputFormat,
}

/// Arguments for the `task ensure` command.
#[derive(Parser, Debug)]
pub struct EnsureArgs {
    /// Task title
    pub title: String,

    /// Stable key used to deduplicate orchestrator-managed tasks
    #[arg(long)]
    pub key: String,

    /// Priority (1-5, default 3)
    #[arg(short = 'p', long, default_value = "3")]
    pub priority: u8,

    /// Task description
    #[arg(short = 'd', long)]
    pub description: Option<String>,

    /// Task IDs that must complete first (comma-separated)
    #[arg(long)]
    pub blocked_by: Option<String>,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub format: OutputFormat,
}

/// Arguments for the `task list` command.
#[derive(Parser, Debug)]
pub struct ListArgs {
    /// Filter by status: open, in_progress, closed, failed
    #[arg(short = 's', long)]
    pub status: Option<String>,

    /// Show only tasks from the last N days
    #[arg(long, short = 'd')]
    pub days: Option<i64>,

    /// Limit the number of tasks displayed
    #[arg(long, short = 'l')]
    pub limit: Option<usize>,

    /// Show all tasks including closed and failed (hidden by default)
    #[arg(long, short = 'a')]
    pub all: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub format: OutputFormat,
}

/// Arguments for the `task ready` command.
#[derive(Parser, Debug)]
pub struct ReadyArgs {
    /// Show tasks from all loops, not just the current one
    #[arg(long, short = 'a')]
    pub all: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub format: OutputFormat,
}

/// Arguments for the `task start` command.
#[derive(Parser, Debug)]
pub struct StartArgs {
    /// Task ID to mark as in progress
    pub id: String,
}

/// Arguments for the `task close` command.
#[derive(Parser, Debug)]
pub struct CloseArgs {
    /// Task ID to close
    pub id: String,
}

/// Arguments for the `task fail` command.
#[derive(Parser, Debug)]
pub struct FailArgs {
    /// Task ID to mark as failed
    pub id: String,
}

/// Arguments for the `task reopen` command.
#[derive(Parser, Debug)]
pub struct ReopenArgs {
    /// Task ID to reopen
    pub id: String,
}

/// Arguments for the `task show` command.
#[derive(Parser, Debug)]
pub struct ShowArgs {
    /// Task ID
    pub id: String,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub format: OutputFormat,
}

/// Gets the tasks file path.
fn get_tasks_path(root: Option<&PathBuf>) -> PathBuf {
    resolve_path_from_workspace(".ralph/agent/tasks.jsonl", root)
}

fn read_current_loop_id(root: Option<&PathBuf>) -> Option<String> {
    let loop_id_marker = resolve_workspace_root(root).join(".ralph/current-loop-id");

    let loop_id = std::fs::read_to_string(loop_id_marker).ok()?;
    let loop_id = loop_id.trim().to_string();
    (!loop_id.is_empty()).then_some(loop_id)
}

fn new_task(
    title: String,
    priority: u8,
    description: Option<String>,
    blocked_by: Option<String>,
    root: Option<&PathBuf>,
) -> Task {
    let mut task = Task::new(title, priority)
        .with_loop_id(read_current_loop_id(root))
        .with_description(description);
    if let Some(blockers) = blocked_by {
        for id in blockers.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            task = task.with_blocker(id.to_string());
        }
    }
    task
}

fn filter_tasks_for_list<'a>(store: &'a TaskStore, args: &ListArgs) -> Vec<&'a Task> {
    let filter = args
        .status
        .as_ref()
        .map(|s| s.to_lowercase().replace(['_', '-'], ""));
    let filter = match filter.as_deref() {
        Some("inprogress") => Some("in_progress"),
        other => other,
    };
    let mut tasks: Vec<_> = store
        .all()
        .iter()
        .filter(|task| match filter {
            Some(status) => status_label(task.status).0 == status,
            None => args.all || !task.status.is_terminal(),
        })
        .collect();

    if let Some(days) = args.days {
        let cutoff = Utc::now() - chrono::Duration::days(days);
        let recent =
            |date: &str| DateTime::parse_from_rfc3339(date).is_ok_and(|time| time > cutoff);
        tasks.retain(|t| recent(&t.created) || t.closed.as_deref().is_some_and(recent));
    }

    let status_rank = |status| match status {
        TaskStatus::InProgress => 0,
        TaskStatus::Open => 1,
        TaskStatus::Closed => 2,
        TaskStatus::Failed => 3,
    };
    tasks.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then_with(|| a.priority.cmp(&b.priority))
            .then_with(|| a.created.cmp(&b.created))
    });
    if let Some(limit) = args.limit {
        tasks.truncate(limit);
    }
    tasks
}

fn filter_tasks_for_ready<'a>(
    store: &'a TaskStore,
    args: &ReadyArgs,
    root: Option<&PathBuf>,
) -> Vec<&'a Task> {
    let mut ready = store.ready();
    if !args.all
        && let Some(id) = read_current_loop_id(root)
    {
        ready.retain(|t| t.loop_id.as_ref() == Some(&id));
    }
    ready
}

/// Executes task CLI commands.
pub fn execute(args: TaskArgs, use_colors: bool) -> Result<()> {
    let root = args.root.as_ref();
    let mut store = TaskStore::load(&get_tasks_path(root)).context("Failed to load tasks")?;
    match args.command {
        TaskCommands::Add(a) => {
            let task = new_task(a.title, a.priority, a.description, a.blocked_by, root);
            store.add(task.clone());
            store.save().context("Failed to save tasks")?;
            print_saved(&task, "Created", a.format, use_colors)
        }
        TaskCommands::Ensure(a) => {
            let task = new_task(a.title, a.priority, a.description, a.blocked_by, root)
                .with_key(Some(a.key.clone()));
            let existed = store.get_by_key(&a.key).is_some();
            let ensured = store
                .with_exclusive_lock(|s| s.ensure(task).clone())
                .context("Failed to ensure task")?;
            let verb = if existed { "Reused" } else { "Ensured" };
            print_saved(&ensured, verb, a.format, use_colors)
        }
        TaskCommands::List(a) => {
            let tasks = filter_tasks_for_list(&store, &a);
            print_tasks(&tasks, a.format, use_colors, true)
        }
        TaskCommands::Ready(a) => {
            let tasks = filter_tasks_for_ready(&store, &a, root);
            print_tasks(&tasks, a.format, use_colors, false)
        }
        TaskCommands::Show(a) => {
            let task = store
                .get(&a.id)
                .with_context(|| format!("Task {} not found", a.id))?;
            print_details(task, a.format, use_colors)
        }
        TaskCommands::Start(a) => {
            update_status(&mut store, &a.id, TaskStatus::InProgress, use_colors)
        }
        TaskCommands::Close(a) => update_status(&mut store, &a.id, TaskStatus::Closed, use_colors),
        TaskCommands::Fail(a) => update_status(&mut store, &a.id, TaskStatus::Failed, use_colors),
        TaskCommands::Reopen(a) => update_status(&mut store, &a.id, TaskStatus::Open, use_colors),
    }
}

fn update_status(
    store: &mut TaskStore,
    id: &str,
    status: TaskStatus,
    use_colors: bool,
) -> Result<()> {
    let update = |s: &mut TaskStore| {
        let (verb, color, task) = match status {
            TaskStatus::InProgress => ("Started", colors::BLUE, s.start(id)),
            TaskStatus::Closed => ("Closed", colors::GREEN, s.close(id)),
            TaskStatus::Failed => ("Failed", colors::RED, s.fail(id)),
            TaskStatus::Open => ("Reopened", colors::YELLOW, s.reopen(id)),
        };
        task.map(|task| (verb, color, task.title.clone()))
    };
    let missing = || format!("Task {id} not found");
    // Start and reopen reload while holding the exclusive lock. Terminal
    // updates keep the existing save path and never write a missing task.
    let (verb, color, title) = if status.is_terminal() {
        let result = update(store).with_context(missing)?;
        store.save().context("Failed to save tasks")?;
        result
    } else {
        store
            .with_exclusive_lock(update)
            .context("Failed to save tasks")?
            .with_context(missing)?
    };
    println!(
        "{}",
        Styled(
            use_colors,
            color,
            format_args!("{verb} task: {id} - {title}")
        )
    );
    Ok(())
}

fn status_label(status: TaskStatus) -> (&'static str, &'static str) {
    match status {
        TaskStatus::Open => ("open", colors::GREEN),
        TaskStatus::InProgress => ("in_progress", colors::BLUE),
        TaskStatus::Closed => ("closed", colors::DIM),
        TaskStatus::Failed => ("failed", colors::RED),
    }
}

fn priority_color(priority: u8) -> &'static str {
    match priority {
        1 => colors::RED,
        2 => colors::YELLOW,
        _ => colors::RESET,
    }
}

fn print_saved(task: &Task, verb: &str, format: OutputFormat, use_colors: bool) -> Result<()> {
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string(task)?),
        OutputFormat::Quiet => println!("{}", task.id),
        OutputFormat::Table => {
            println!(
                "{}",
                Styled(
                    use_colors,
                    colors::GREEN,
                    format_args!("{verb} task {}", task.id)
                )
            );
            println!("  Title: {}", task.title);
            if let Some(key) = &task.key {
                println!("  Key: {key}");
            }
            println!("  Priority: {}", task.priority);
            if !task.blocked_by.is_empty() {
                println!("  Blocked by: {}", task.blocked_by.join(", "));
            }
        }
    }
    Ok(())
}

fn print_tasks(
    tasks: &[&Task],
    format: OutputFormat,
    use_colors: bool,
    show_status: bool,
) -> Result<()> {
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(tasks)?),
        OutputFormat::Quiet => {
            for task in tasks {
                println!("{}", task.id);
            }
        }
        OutputFormat::Table if tasks.is_empty() => {
            println!(
                "{}",
                if show_status {
                    "No tasks found"
                } else {
                    "No ready tasks"
                }
            );
        }
        OutputFormat::Table => {
            let (status_header, width) = if show_status {
                (format!("{:<15} ", "Status"), 131)
            } else {
                (String::new(), 115)
            };
            let header = format!(
                "{:<20} {status_header}{:<8} {:<60} {:<24}",
                "ID", "Priority", "Title", "Key"
            );
            println!("{}", Styled(use_colors, colors::DIM, header));
            println!("{}", Styled(use_colors, colors::DIM, "-".repeat(width)));
            for task in tasks {
                let status = if show_status {
                    let (label, color) = status_label(task.status);
                    format!("{:<15} ", Styled(use_colors, color, label))
                } else {
                    String::new()
                };
                println!(
                    "{:<20} {status}{:<8} {:<60} {:<24}",
                    Styled(use_colors, colors::DIM, &task.id),
                    Styled(use_colors, priority_color(task.priority), task.priority),
                    truncate(&task.title, 60),
                    task.key.as_deref().unwrap_or("-")
                );
            }
        }
    }
    Ok(())
}

fn print_details(task: &Task, format: OutputFormat, use_colors: bool) -> Result<()> {
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(task)?),
        OutputFormat::Quiet => println!("{}", task.id),
        OutputFormat::Table => {
            let (status, color) = status_label(task.status);
            println!(
                "{}",
                Styled(
                    use_colors,
                    colors::DIM,
                    format_args!("ID:          {}", task.id)
                )
            );
            println!("Title:       {}", task.title);
            if let Some(desc) = &task.description {
                println!("Description: {desc}");
            }
            println!("Status:      {}", Styled(use_colors, color, status));
            println!(
                "Priority:    {}",
                Styled(use_colors, priority_color(task.priority), task.priority)
            );
            if let Some(key) = &task.key {
                println!("Key:         {key}");
            }
            if !task.blocked_by.is_empty() {
                println!("Blocked by:  {}", task.blocked_by.join(", "));
            }
            println!("Created:     {}", task.created);
            if let Some(started) = &task.started {
                println!("Started:     {started}");
            }
            if let Some(closed) = &task.closed {
                println!("Closed:      {closed}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tempfile::TempDir;

    fn write_tasks(root: &Path, tasks: Vec<Task>) -> TaskStore {
        let root_buf = root.to_path_buf();
        let path = get_tasks_path(Some(&root_buf));
        let mut store = TaskStore::load(&path).expect("load task store");
        for task in tasks {
            store.add(task);
        }
        store.save().expect("save task store");
        TaskStore::load(&path).expect("reload task store")
    }

    #[test]
    fn test_list_status_filter_accepts_in_progress() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut open_task = Task::new("Open".to_string(), 2);
        open_task.status = TaskStatus::Open;
        let mut in_progress = Task::new("In progress".to_string(), 2);
        in_progress.status = TaskStatus::InProgress;

        let store = write_tasks(temp_dir.path(), vec![open_task, in_progress]);

        let args = ListArgs {
            status: Some("in_progress".to_string()),
            days: None,
            limit: None,
            all: true,
            format: OutputFormat::Quiet,
        };

        let filtered = filter_tasks_for_list(&store, &args);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].status, TaskStatus::InProgress);
    }

    #[test]
    fn test_ready_filters_by_loop_id_marker() {
        let temp_dir = TempDir::new().expect("temp dir");
        let root = temp_dir.path().to_path_buf();

        let mut task_loop_a = Task::new("Loop A task".to_string(), 1);
        task_loop_a.loop_id = Some("loop-a".to_string());
        let mut task_loop_b = Task::new("Loop B task".to_string(), 1);
        task_loop_b.loop_id = Some("loop-b".to_string());

        let store = write_tasks(temp_dir.path(), vec![task_loop_a, task_loop_b]);

        let marker_dir = root.join(".ralph");
        std::fs::create_dir_all(&marker_dir).expect("marker dir");
        std::fs::write(marker_dir.join("current-loop-id"), "loop-a").expect("write marker");

        let args = ReadyArgs {
            all: false,
            format: OutputFormat::Quiet,
        };

        let ready = filter_tasks_for_ready(&store, &args, Some(&root));
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].loop_id.as_deref(), Some("loop-a"));
    }

    #[test]
    fn test_read_current_loop_id_ignores_empty_marker() {
        let temp_dir = TempDir::new().expect("temp dir");
        let root = temp_dir.path().to_path_buf();
        let marker_dir = root.join(".ralph");
        std::fs::create_dir_all(&marker_dir).expect("marker dir");
        std::fs::write(marker_dir.join("current-loop-id"), "  ").expect("write marker");

        assert_eq!(read_current_loop_id(Some(&root)), None);
    }

    #[test]
    fn test_get_tasks_path_discovers_workspace_root_from_nested_dir() {
        let temp_dir = TempDir::new().expect("temp dir");
        let root = temp_dir.path().to_path_buf();
        std::fs::create_dir_all(root.join(".ralph/agent")).expect("agent dir");

        assert_eq!(
            get_tasks_path(Some(&root)),
            root.join(".ralph/agent/tasks.jsonl")
        );
    }
}
