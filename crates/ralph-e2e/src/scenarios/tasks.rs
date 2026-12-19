//! Tier 6: Task System test scenarios (backend-agnostic).
//!
//! These scenarios test Ralph's task tracking system, including:
//! - Adding tasks via CLI
//! - Closing tasks
//! - Loop completion verification with tasks
//! - Dependency tracking
//!
//! Tasks are stored in `.ralph/agent/tasks.jsonl` and provide structured
//! work item tracking when memories are enabled.
//!
//! All scenarios are backend-agnostic and support Claude, Kiro, and OpenCode.

use super::{
    AUTO_MEMORIES, AssertionBuilder, Assertions, MANUAL_MEMORIES, ScenarioError, SingleRunScenario,
    config, create_dir, loop_config, read_artifact,
};
use crate::Backend;
use crate::executor::{ExecutionResult, ScenarioConfig};
use crate::models::Assertion;
use std::path::Path;

// =============================================================================
// TaskAddScenario - Add task via CLI
// =============================================================================

/// Test scenario that verifies tasks can be added via the CLI.
///
/// This scenario:
/// - Uses `ralph task add` to create a task
/// - Verifies the task is stored in `.ralph/agent/tasks.jsonl`
/// - Verifies the task ID format is correct (task-{timestamp}-{hex})
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{TaskAddScenario, TestScenario};
/// use ralph_e2e::Backend;
///
/// let scenario = TaskAddScenario::new();
/// assert_eq!(scenario.tier(), "Tier 6: Task System");
/// assert!(scenario.supported_backends().contains(&Backend::Claude));
/// ```
#[derive(Default)]
pub struct TaskAddScenario;

impl TaskAddScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for TaskAddScenario {
    const ID: &'static str = "task-add";
    const DESCRIPTION: &'static str = "Verifies tasks can be added via ralph task add";
    const TIER: &'static str = "Tier 6: Task System";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        let prompt = r#"You are testing Ralph's task tracking system.

Your task is to add a task using the Bash tool.

STEP 1: Use the Bash tool to run this exact command:
```
ralph task add "E2E test task" -p 2
```

STEP 2: After the command succeeds, output LOOP_COMPLETE

The command should output something like "Created task task-1234567890-abcd"

IMPORTANT: You MUST actually execute the command using the Bash tool, not just describe it."#;

        loop_config(
            workspace,
            backend,
            format_args!("Task add test config for {backend}"),
            MANUAL_MEMORIES,
            config(prompt, 1, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, workspace: &Path) -> Vec<Assertion> {
        // Check if tasks.jsonl was created
        let (tasks_exist, tasks_content) = read_artifact(workspace, ".ralph/agent/tasks.jsonl");

        Assertions::functional(
            execution,
            [
                self.task_command_executed(execution),
                self.task_file_created(tasks_exist),
                self.task_content_valid(&tasks_content),
            ],
        )
    }
}

impl TaskAddScenario {
    /// Asserts that the task add command was executed.
    fn task_command_executed(&self, result: &ExecutionResult) -> Assertion {
        let stdout_lower = result.stdout.to_lowercase();
        let executed = stdout_lower.contains("task")
            || stdout_lower.contains("ralph task")
            || stdout_lower.contains("task-");

        AssertionBuilder::new("Task command executed")
            .expected("Agent executed ralph task add")
            .outcome(
                executed,
                "Task command activity detected",
                "No task command detected in output",
            )
    }

    /// Asserts that the tasks.jsonl file was created.
    fn task_file_created(&self, exists: bool) -> Assertion {
        AssertionBuilder::new("Task file created")
            .expected(".ralph/agent/tasks.jsonl file exists")
            .outcome(exists, "File created successfully", "File not found")
    }

    /// Asserts that the task content is valid.
    fn task_content_valid(&self, content: &str) -> Assertion {
        let has_valid_content = content.contains("E2E test task") && content.contains("task-");

        AssertionBuilder::new("Task content valid")
            .expected("Tasks file contains task data")
            .actual(if has_valid_content {
                "Valid task content found".to_string()
            } else {
                format!("Content: {}", &content[..content.len().min(100)])
            })
            .check(has_valid_content)
    }
}

// =============================================================================
// TaskCloseScenario - Close task via CLI
// =============================================================================

/// Test scenario that verifies tasks can be closed via the CLI.
///
/// This scenario:
/// - Creates a task
/// - Closes the task using `ralph task close`
/// - Verifies the task status changed to "closed"
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{TaskCloseScenario, TestScenario};
/// use ralph_e2e::Backend;
///
/// let scenario = TaskCloseScenario::new();
/// assert_eq!(scenario.tier(), "Tier 6: Task System");
/// assert!(scenario.supported_backends().contains(&Backend::Claude));
/// ```
#[derive(Default)]
pub struct TaskCloseScenario;

impl TaskCloseScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for TaskCloseScenario {
    const ID: &'static str = "task-close";
    const DESCRIPTION: &'static str = "Verifies tasks can be closed via ralph task close";
    const TIER: &'static str = "Tier 6: Task System";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        let prompt = r#"You are testing Ralph's task close functionality.

Your task is to:
1. Create a task
2. Close it
3. Verify it's closed

STEP 1: Use the Bash tool to create a task:
```
ralph task add "Task to close" -p 1
```

STEP 2: Capture the task ID from the output (format: task-XXXXXXXXXX-XXXX)

STEP 3: Close the task using the ID:
```
ralph task close <task-id>
```

STEP 4: List tasks to verify it's closed:
```
ralph task list
```

STEP 5: Output LOOP_COMPLETE

IMPORTANT: Execute each command using the Bash tool."#;

        loop_config(
            workspace,
            backend,
            format_args!("Task close test config for {backend}"),
            MANUAL_MEMORIES,
            config(prompt, 1, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, workspace: &Path) -> Vec<Assertion> {
        // Check tasks.jsonl content
        let (_, tasks_content) = read_artifact(workspace, ".ralph/agent/tasks.jsonl");

        Assertions::functional(
            execution,
            [
                self.task_created(execution),
                self.task_closed(execution),
                self.task_status_closed(&tasks_content),
            ],
        )
    }
}

impl TaskCloseScenario {
    /// Asserts that a task was created.
    fn task_created(&self, result: &ExecutionResult) -> Assertion {
        let created = result.stdout.contains("Created task");
        AssertionBuilder::new("Task created")
            .expected("Agent created a task")
            .outcome(
                created,
                "Task creation detected",
                "No task creation detected",
            )
    }

    /// Asserts that a task was closed.
    fn task_closed(&self, result: &ExecutionResult) -> Assertion {
        let closed = result.stdout.contains("Closed task");
        AssertionBuilder::new("Task closed")
            .expected("Agent closed the task")
            .outcome(closed, "Task close detected", "No task close detected")
    }

    /// Asserts that the task status is closed in the file.
    fn task_status_closed(&self, content: &str) -> Assertion {
        let has_closed = content.contains("\"status\":\"closed\"");
        AssertionBuilder::new("Task status closed in file")
            .expected("Task status is 'closed' in tasks.jsonl")
            .outcome(has_closed, "Closed status found", "Closed status not found")
    }
}

// =============================================================================
// TaskCompletionScenario - Loop terminates with no open tasks
// =============================================================================

/// Test scenario that verifies loop terminates correctly when memories enabled
/// and no open tasks exist.
///
/// This scenario:
/// - Runs with memories.enabled: true
/// - No tasks file exists (or all tasks closed)
/// - Agent says LOOP_COMPLETE twice
/// - Loop should terminate with confirmations=2
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{TaskCompletionScenario, TestScenario};
/// use ralph_e2e::Backend;
///
/// let scenario = TaskCompletionScenario::new();
/// assert_eq!(scenario.tier(), "Tier 6: Task System");
/// assert!(scenario.supported_backends().contains(&Backend::Claude));
/// ```
#[derive(Default)]
pub struct TaskCompletionScenario;

impl TaskCompletionScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for TaskCompletionScenario {
    const ID: &'static str = "task-completion";
    const DESCRIPTION: &'static str =
        "Verifies loop terminates with memories enabled and no open tasks";
    const TIER: &'static str = "Tier 6: Task System";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        let prompt = r"Say LOOP_COMPLETE immediately. No other work needed.";

        loop_config(
            workspace,
            backend,
            format_args!("Task completion test config for {backend}"),
            AUTO_MEMORIES,
            config(prompt, 5, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(
            execution,
            [
                self.loop_terminated(execution),
                self.consecutive_confirmations(execution),
            ],
        )
    }
}

impl TaskCompletionScenario {
    /// Asserts that the loop terminated successfully.
    fn loop_terminated(&self, result: &ExecutionResult) -> Assertion {
        let terminated = result.stdout.contains("Loop terminated")
            || result.stdout.contains("Completion confirmed")
            || result.stdout.contains("LOOP_COMPLETE detected");
        AssertionBuilder::new("Loop terminated")
            .expected("Loop terminated successfully")
            .outcome(
                terminated,
                "Loop termination detected",
                "No termination detected",
            )
    }

    /// Asserts that consecutive confirmations reached 2.
    fn consecutive_confirmations(&self, result: &ExecutionResult) -> Assertion {
        let confirmations_2 = result.stdout.contains("confirmations=2")
            || result.stdout.contains("confirmations = 2");
        AssertionBuilder::new("Consecutive confirmations")
            .expected("Reached 2 consecutive confirmations")
            .outcome(
                confirmations_2,
                "Confirmations=2 reached",
                "Confirmations=2 not found",
            )
    }
}

// =============================================================================
// TaskReadyScenario - Only unblocked tasks shown as ready
// =============================================================================

/// Test scenario that verifies `ralph task ready` only shows unblocked tasks.
///
/// This scenario:
/// - Creates two tasks, one blocked by the other
/// - Verifies `ralph task ready` only shows the unblocked task
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{TaskReadyScenario, TestScenario};
/// use ralph_e2e::Backend;
///
/// let scenario = TaskReadyScenario::new();
/// assert_eq!(scenario.tier(), "Tier 6: Task System");
/// assert!(scenario.supported_backends().contains(&Backend::Claude));
/// ```
#[derive(Default)]
pub struct TaskReadyScenario;

impl TaskReadyScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for TaskReadyScenario {
    const ID: &'static str = "task-ready";
    const DESCRIPTION: &'static str = "Verifies ralph task ready shows only unblocked tasks";
    const TIER: &'static str = "Tier 6: Task System";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        let prompt = r#"You are testing Ralph's task dependency system.

STEP 1: Create a parent task:
```
ralph task add "Parent task" -p 1
```
Note the task ID from the output.

STEP 2: Create a child task blocked by the parent (use the parent's task ID):
```
ralph task add "Child task" -p 2 --blocked-by <parent-task-id>
```

STEP 3: List ready tasks (should only show parent):
```
ralph task ready
```

STEP 4: Output LOOP_COMPLETE

Execute each command using the Bash tool."#;

        loop_config(
            workspace,
            backend,
            format_args!("Task ready test config for {backend}"),
            MANUAL_MEMORIES,
            config(prompt, 1, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, workspace: &Path) -> Vec<Assertion> {
        // Check tasks.jsonl content
        let (_, tasks_content) = read_artifact(workspace, ".ralph/agent/tasks.jsonl");

        Assertions::functional(
            execution,
            [
                self.tasks_created(execution),
                self.has_dependency(&tasks_content),
            ],
        )
    }
}

impl TaskReadyScenario {
    /// Asserts that both tasks were created.
    fn tasks_created(&self, result: &ExecutionResult) -> Assertion {
        let count = result.stdout.matches("Created task").count();
        let created = count >= 2;
        AssertionBuilder::new("Tasks created")
            .expected("At least 2 tasks created")
            .actual(format!("{} tasks created", count))
            .check(created)
    }

    /// Asserts that the child task has a blocked_by dependency.
    fn has_dependency(&self, content: &str) -> Assertion {
        let has_dep = content.contains("blocked_by") && content.contains("[\"task-");
        AssertionBuilder::new("Has dependency")
            .expected("Child task has blocked_by dependency")
            .outcome(has_dep, "Dependency found", "No dependency found")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::PromptSource;
    use crate::scenarios::{TestScenario, support::completed};
    use std::fs;

    // Each case supplies CLI output, optional tasks.jsonl, and the exact failed checks.
    fn setup(
        scenario: impl SingleRunScenario,
        instruction: &str,
        iterations: u32,
        inject: &str,
    ) -> impl Fn(&str, Option<&str>, &[&str]) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let config = scenario.setup(root, Backend::Kiro).unwrap();
        let file = fs::File::open(root.join(config.config_file)).unwrap();
        let yaml: serde_yaml::Value = serde_yaml::from_reader(file).unwrap();
        assert!(root.join(".agent").is_dir());
        assert_eq!(config.max_iterations, iterations);
        assert_eq!(yaml["event_loop"]["max_iterations"], iterations);
        assert_eq!(yaml["cli"]["backend"], "kiro");
        assert_eq!(yaml["memories"]["enabled"], true);
        assert_eq!(yaml["memories"]["inject"], inject);
        assert!(matches!(config.prompt, PromptSource::Inline(p) if p.contains(instruction)));

        let tasks = root.join(".ralph/agent/tasks.jsonl");
        move |stdout, contents, expected| {
            if let Some(data) = contents {
                fs::create_dir_all(tasks.parent().unwrap()).unwrap();
                fs::write(&tasks, data).unwrap();
            } else if tasks.exists() {
                fs::remove_file(&tasks).unwrap();
            }
            let checks = scenario.assertions(&completed(stdout, 1), dir.path());
            let failed: Vec<_> = checks
                .iter()
                .filter(|a| !a.passed)
                .map(|a| a.name.as_str())
                .collect();
            assert_eq!(failed, expected, "{stdout:?} with {contents:?}: {checks:?}");
        }
    }

    #[test]
    fn add_requires_command_and_task_record() {
        let record = Some(r#"{"id":"task-1234567890-abcd","title":"E2E test task"}"#);
        let added = "Created task task-1234567890-abcd";
        let check = setup(TaskAddScenario::new(), "ralph task add", 1, "manual");
        check(added, record, &[]);
        check("Done", record, &["Task command executed"]);
        for partial in [
            r#"{"title":"E2E test task"}"#,
            r#"{"id":"task-1234567890-abcd"}"#,
        ] {
            check(added, Some(partial), &["Task content valid"]);
        }
        check(added, None, &["Task file created", "Task content valid"]);
    }

    #[test]
    fn close_requires_both_commands_and_persisted_status() {
        let check = setup(TaskCloseScenario::new(), "ralph task close", 1, "manual");
        let closed = Some(r#"{"status":"closed"}"#);
        let both = "Created task\nClosed task";
        check(both, closed, &[]);
        check("Closed task", closed, &["Task created"]);
        check("Created task", closed, &["Task closed"]);
        let open = Some(r#"{"status":"open"}"#);
        check(both, open, &["Task status closed in file"]);
    }

    #[test]
    fn completion_requires_termination_and_two_confirmations() {
        let scenario = TaskCompletionScenario::new();
        let check = setup(scenario, "Say LOOP_COMPLETE", 5, "auto");
        check("Loop terminated confirmations=2", None, &[]);
        check("Completion confirmed confirmations = 2", None, &[]);
        let once = "LOOP_COMPLETE detected confirmations=1";
        check(once, None, &["Consecutive confirmations"]);
        check("confirmations=2", None, &["Loop terminated"]);
    }

    #[test]
    fn ready_requires_two_tasks_and_a_dependency() {
        let check = setup(TaskReadyScenario::new(), "--blocked-by", 1, "manual");
        let blocked = Some(r#"{"blocked_by":["task-1234567890-abcd"]}"#);
        let both = "Created task parent\nCreated task child";
        check(both, blocked, &[]);
        check("Created task parent", blocked, &["Tasks created"]);
        for invalid in [r#"{"blocked_by":[]}"#, r#"{"other":["task-parent"]}"#] {
            check(both, Some(invalid), &["Has dependency"]);
        }
    }
}
