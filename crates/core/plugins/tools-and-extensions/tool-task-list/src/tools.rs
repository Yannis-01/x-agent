//! The model-facing task list tools.
//!
//! Five definitions share one registration path. `TodoWrite` replaces the
//! lightweight checklist held in memory; `TaskCreate`/`TaskGet`/`TaskList`/
//! `TaskUpdate` read and change the persisted task list through
//! [`task_list_contracts::TaskList`].
//!
//! Identity never comes from model arguments. The session and the calling
//! agent are read from the call context the tool runtime already verified, so
//! a model cannot read or change another session's list.

use std::{future::Future, pin::Pin, sync::Arc};

use serde::Deserialize;
use serde_json::{Value, json};
use task_list_contracts::{
    AddEdgeOutcome, OwnerChange, TaskDraft, TaskList, TaskRecord, TaskStatus, TaskUpdate,
};
use tool_execution_contracts::{
    ToolBodyOutput, ToolCallContext, ToolDefinition, ToolEffect, ToolExecution, ToolExecutor,
    ToolName, ToolRawOutput, ToolResult, ToolRuntimeError,
};

use crate::todo::{TodoItem, TodoStore, TodoWriteOutput};
use crate::{TodoEvents, TodoUpdatedItem, TodoUpdatedProperties};

pub const TASK_CREATE_TOOL_NAME: &str = "TaskCreate";
pub const TASK_GET_TOOL_NAME: &str = "TaskGet";
pub const TASK_LIST_TOOL_NAME: &str = "TaskList";
pub const TASK_UPDATE_TOOL_NAME: &str = "TaskUpdate";

const TODO_WRITE_DESCRIPTION: &str = "Maintain the task list for the current coding session.\n\n\
    ## When to Use\n\n\
    - Complex multi-step tasks (3+ distinct steps)\n\
    - Non-trivial tasks requiring careful planning\n\
    - The user explicitly requests a task list\n\
    - The user provides multiple tasks (numbered or comma-separated)\n\n\
    ## When NOT to Use\n\n\
    - A single straightforward task\n\
    - A trivial task with no organizational benefit\n\
    - Fewer than 3 trivial steps\n\
    - Purely conversational or informational requests\n\n\
    ## Status truthfulness\n\n\
    - Keep task status updated in real time. Do not batch completions.\n\
    - Exactly one task must be in_progress at any time: mark it in_progress before starting work, \
    and completed only when it is fully accomplished.\n\
    - Never mark a task completed if tests are failing, the implementation is partial, or unresolved errors remain. \
    When blocked, keep it in_progress and add a task for the blocker.\n\
    - Remove tasks that are no longer relevant.\n\n\
    The list is replaced as a whole: send the complete list on every call, not a delta. \
    Use Edit for actual file modifications; this tool only tracks the task list.";

const TASK_CREATE_DESCRIPTION: &str = "Add a task to the task list to track progress on complex work.\n\n\
    ## When to Use\n\n\
    - Complex multi-step tasks (3+ distinct steps)\n\
    - Non-trivial tasks requiring careful planning\n\
    - The user explicitly requests a task list\n\
    - The user provides multiple tasks (numbered or comma-separated)\n\
    - After receiving new instructions: capture requirements as tasks right away\n\n\
    ## When NOT to Use\n\n\
    - A single straightforward task\n\
    - A trivial task with no organizational benefit\n\
    - Fewer than 3 trivial steps\n\
    - Purely conversational or informational requests\n\n\
    ## Task Fields\n\n\
    - subject (required): a brief, actionable title in imperative form, e.g. \"Fix authentication bug in login flow\"\n\
    - description: what needs to be done\n\
    - activeForm (optional): present continuous form shown while the task is in_progress, e.g. \"Fixing authentication bug\". \
    When omitted, the subject is shown instead.\n\
    - metadata (optional): additional keys to merge into the task\n\n\
    New tasks are created with status pending and no owner; use TaskUpdate to assign one and to add dependencies.\n\n\
    ## Tips\n\n\
    - Create tasks with clear, specific subjects that describe the outcome.\n\
    - Before calling TaskCreate, call TaskList unless you already listed tasks in this turn.\n\
    - If an unresolved task already has the same subject, description, and creator, do not create a duplicate; \
    use the existing task or update it instead.";

const TASK_GET_DESCRIPTION: &str = "Fetch a task from the task list by its ID.\n\n\
    ## When to Use\n\n\
    - When the full description and context are needed before work on a task is started\n\
    - To understand a task's dependencies: what it blocks and what blocks it\n\n\
    ## Output\n\n\
    - id: the task identifier\n\
    - subject: the task title\n\
    - description: detailed requirements and context\n\
    - status: pending, in_progress or completed\n\
    - owner: the agent the task is assigned to, when set\n\
    - blocks: tasks waiting on this one to complete\n\
    - blockedBy: tasks that must complete before this one can start\n\n\
    A missing task returns null instead of an error.\n\n\
    ## Tips\n\n\
    - Before starting work on a task, verify that its blockedBy list is empty.\n\
    - Use TaskList to see every task in summary form.";

const TASK_LIST_DESCRIPTION: &str = "Retrieve every task currently in the task list.\n\n\
    ## When to Use\n\n\
    - To see which tasks are available to work on: pending, without an owner, and not blocked\n\
    - To check overall progress on the project\n\
    - To find tasks that are blocked and need their dependencies resolved\n\
    - After a task is completed, to check for newly unblocked work or pick up the next task\n\
    - Prefer working on tasks in ID order (lowest ID first) when several are available, \
    as earlier tasks often set up context for later ones\n\n\
    ## Output\n\n\
    A summary of each task:\n\
    - id: the task identifier (use with TaskGet and TaskUpdate)\n\
    - subject: a brief description of the task\n\
    - status: pending, in_progress or completed\n\
    - owner: the agent ID when assigned, empty when available\n\
    - blockedBy: open task IDs that must be resolved first; a task with blockedBy entries cannot be claimed \
    until its dependencies are resolved\n\n\
    Use TaskGet with a specific task ID to view full details including the description.";

const TASK_UPDATE_DESCRIPTION: &str = "Update a task in the task list.\n\n\
    ## Mark tasks as resolved\n\n\
    - When the work described in a task is finished\n\
    - When a task is no longer needed or has been superseded\n\
    - Mark a task completed only when it has been FULLY accomplished. \
    - If errors or blockers are encountered, keep the task in_progress and create a new task describing what must be resolved.\n\
    - Never mark a task completed when tests are failing, the implementation is partial, unresolved errors were encountered, \
    or necessary files or dependencies could not be found.\n\
    - After resolving a task, call TaskList to find the next one.\n\n\
    ## Delete tasks\n\n\
    - When a task is no longer relevant or was created in error\n\
    - The task is permanently removed when status is set to deleted\n\n\
    ## Update task details\n\n\
    - When requirements change or become clearer\n\
    - When dependencies between tasks are being established\n\n\
    ## Fields That Can Be Updated\n\n\
    - status: the task status (see Status Workflow)\n\
    - subject: the task title (imperative form, e.g. \"Run tests\")\n\
    - description: the task description\n\
    - activeForm: present continuous form shown while the task is in_progress\n\
    - owner: the agent to assign the task to\n\
    - clearOwner: clear the current owner\n\
    - metadata: keys to merge into the task; set a key to null to delete it\n\
    - addBlocks: tasks that cannot start until this one completes\n\
    - addBlockedBy: tasks that must complete before this one can start\n\n\
    ## Status Workflow\n\n\
    pending -> in_progress -> completed\n\n\
    deleted permanently removes the task.\n\n\
    ## Staleness\n\n\
    Read a task's latest state with TaskGet before updating it.\n\n\
    ## Examples\n\n\
    Mark a task in progress when work starts:\n\
    {\"taskId\": \"1\", \"status\": \"in_progress\"}\n\n\
    Mark a task completed after the work is finished:\n\
    {\"taskId\": \"1\", \"status\": \"completed\"}\n\n\
    Delete a task:\n\
    {\"taskId\": \"1\", \"status\": \"deleted\"}\n\n\
    Claim a task by setting owner:\n\
    {\"taskId\": \"1\", \"owner\": \"my-name\"}\n\n\
    Clear the current owner:\n\
    {\"taskId\": \"1\", \"clearOwner\": true}\n\n\
    Set up task dependencies:\n\
    {\"taskId\": \"2\", \"addBlockedBy\": [\"1\"]}";

pub use task_list_contracts::{HookFuture, HookOutcome, TaskHooks};

/// The no-hook pipeline used when the host does not publish a hook service.
pub struct NoTaskHooks;

impl TaskHooks for NoTaskHooks {
    fn created<'a>(
        &'a self,
        _session: &'a str,
        _task: &'a TaskRecord,
        _agent: Option<&'a str>,
    ) -> HookFuture<'a> {
        Box::pin(async { HookOutcome::default() })
    }
    fn completed<'a>(
        &'a self,
        _session: &'a str,
        _task: &'a TaskRecord,
        _agent: Option<&'a str>,
    ) -> HookFuture<'a> {
        Box::pin(async { HookOutcome::default() })
    }
}

/// The five task tools over one task list and one todo store.
pub struct TaskTools {
    tasks: Arc<dyn TaskList>,
    todos: Arc<TodoStore>,
    hooks: Arc<dyn TaskHooks>,
    events: Arc<dyn TodoEvents>,
}

impl TaskTools {
    pub fn new(
        tasks: Arc<dyn TaskList>,
        todos: Arc<TodoStore>,
        hooks: Arc<dyn TaskHooks>,
        events: Arc<dyn TodoEvents>,
    ) -> Self {
        Self {
            tasks,
            todos,
            hooks,
            events,
        }
    }

    /// Every definition of this plugin, in registration order.
    pub fn definitions(self: &Arc<Self>) -> Result<Vec<ToolDefinition>, ToolRuntimeError> {
        Ok(vec![
            self.todo_write_definition()?,
            self.task_create_definition()?,
            self.task_get_definition()?,
            self.task_list_definition()?,
            self.task_update_definition()?,
        ])
    }

    fn todo_write_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(crate::TODO_WRITE_TOOL_NAME)?;
        let tool = self.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            Box::pin(async move { tool.todo_write(execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            TODO_WRITE_DESCRIPTION,
            todo_write_schema(),
            Vec::new(),
            Some(parallel_mode()),
            executor,
            Arc::new(|raw: &ToolRawOutput| {
                let output: TodoWriteOutput =
                    serde_json::from_value(raw.value().clone()).map_err(|error| {
                        ToolRuntimeError::Execution {
                            detail: error.to_string(),
                        }
                    })?;
                Ok(ToolResult {
                    content: render_todos(&output.new_todos),
                    structured: Some(raw.value().clone()),
                    is_error: false,
                    truncated: false,
                })
            }),
        )?)
    }

    fn task_create_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(TASK_CREATE_TOOL_NAME)?;
        let tool = self.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            Box::pin(async move { tool.task_create(execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            TASK_CREATE_DESCRIPTION,
            task_create_schema(),
            Vec::new(),
            // Creation is serialized: concurrent creations would otherwise race
            // on id allocation.
            None,
            executor,
            task_output_descriptor(TASK_CREATE_TOOL_NAME),
        )?)
    }

    fn task_get_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(TASK_GET_TOOL_NAME)?;
        let tool = self.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            Box::pin(async move { tool.task_get(execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            TASK_GET_DESCRIPTION,
            task_id_schema(&["taskId", "id"]),
            Vec::new(),
            Some(parallel_mode()),
            executor,
            task_output_descriptor(TASK_GET_TOOL_NAME),
        )?
        .with_effect(ToolEffect::ReadOnly))
    }

    fn task_list_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(TASK_LIST_TOOL_NAME)?;
        let tool = self.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            Box::pin(async move { tool.task_list(execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            TASK_LIST_DESCRIPTION,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }),
            Vec::new(),
            Some(parallel_mode()),
            executor,
            task_output_descriptor(TASK_LIST_TOOL_NAME),
        )?
        .with_effect(ToolEffect::ReadOnly))
    }

    fn task_update_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(TASK_UPDATE_TOOL_NAME)?;
        let tool = self.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            Box::pin(async move { tool.task_update(execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            TASK_UPDATE_DESCRIPTION,
            task_update_schema(),
            Vec::new(),
            Some(parallel_mode()),
            executor,
            task_output_descriptor(TASK_UPDATE_TOOL_NAME),
        )?)
    }

    /// The session that owns every task this call touches.
    fn session(context: &ToolCallContext) -> Result<String, ToolRuntimeError> {
        context
            .request()
            .session_id
            .as_ref()
            .map(|id| id.as_str().to_owned())
            .ok_or(ToolRuntimeError::Unavailable)
    }

    /// The calling agent, when the runtime distinguishes it from the session.
    fn agent(context: &ToolCallContext) -> Option<String> {
        let caller = context.access().caller().agent_id().as_str();
        let session = context.request().session_id.as_ref().map(|id| id.as_str());
        (!caller.is_empty() && Some(caller) != session).then(|| caller.to_owned())
    }

    fn parse<T: serde::de::DeserializeOwned>(
        name: &str,
        arguments: &Value,
    ) -> Result<T, ToolRuntimeError> {
        let name = ToolName::new(name)?;
        serde_json::from_value(arguments.clone()).map_err(|error| ToolRuntimeError::InvalidInput {
            name,
            detail: error.to_string(),
        })
    }

    fn produced(value: Value) -> ToolBodyOutput {
        ToolBodyOutput::Produced(ToolRawOutput::new(value))
    }

    async fn todo_write(
        &self,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let context = execution.prepared().context();
        let key = match Self::agent(context) {
            Some(agent) => agent,
            None => Self::session(context)?,
        };
        let input: TodoWriteInput = Self::parse(
            crate::TODO_WRITE_TOOL_NAME,
            execution.prepared().effective_arguments(),
        )?;
        validate_todos(&input.todos)?;
        let output = self
            .todos
            .replace(&key, input.todos)
            .map_err(|detail| ToolRuntimeError::Execution { detail })?;
        // The checklist is keyed by the caller identity, but the event is
        // routed by the session the call belongs to.
        if let Some(session) = context.request().session_id.as_ref() {
            self.events.updated(TodoUpdatedProperties {
                session_id: session.as_str().to_owned(),
                todos: todo_views(&output.new_todos),
            });
        }
        Ok(Self::produced(serde_json::to_value(&output).map_err(
            |error| ToolRuntimeError::Execution {
                detail: error.to_string(),
            },
        )?))
    }

    async fn task_create(
        &self,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let context = execution.prepared().context();
        let session = Self::session(context)?;
        let input: TaskCreateInput = Self::parse(
            TASK_CREATE_TOOL_NAME,
            execution.prepared().effective_arguments(),
        )?;
        validate_subject(TASK_CREATE_TOOL_NAME, &input.subject)?;
        let id = self
            .tasks
            .create(
                &session,
                TaskDraft {
                    subject: input.subject.clone(),
                    description: input.description.unwrap_or_default(),
                    active_form: input.active_form,
                    owner: None,
                    created_by: Some(context.access().caller().agent_id().as_str().to_owned()),
                    metadata: input.metadata.unwrap_or_default(),
                },
            )
            .map_err(execution_error)?;
        let task = self
            .tasks
            .get(&session, &id)
            .map_err(execution_error)?
            .ok_or_else(|| ToolRuntimeError::Execution {
                detail: "created task is not readable".into(),
            })?;
        // The hook pipeline runs before the creation is reported. A blocking
        // error deletes the task again, so a rejected task never stays behind.
        let outcome = self
            .hooks
            .created(&session, &task, Self::agent(context).as_deref())
            .await;
        if !outcome.blocking_errors.is_empty() {
            let _ = self.tasks.delete(&session, &id);
            return Err(ToolRuntimeError::Execution {
                detail: outcome.blocking_errors.join("\n"),
            });
        }
        self.publish_tasks(&session);
        Ok(Self::produced(json!({
            "task": { "id": id, "subject": input.subject },
        })))
    }

    async fn task_get(&self, execution: ToolExecution) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let context = execution.prepared().context();
        let session = Self::session(context)?;
        let input: TaskIdInput = Self::parse(
            TASK_GET_TOOL_NAME,
            execution.prepared().effective_arguments(),
        )?;
        let task = self
            .tasks
            .get(&session, &input.task_id)
            .map_err(execution_error)?;
        Ok(Self::produced(
            json!({ "task": task.as_ref().map(task_view) }),
        ))
    }

    async fn task_list(
        &self,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let session = Self::session(execution.prepared().context())?;
        let tasks = self.tasks.list(&session).map_err(execution_error)?;
        // Completed tasks no longer block anything, so they are left out of
        // the blockers reported for the remaining tasks.
        let completed: Vec<&str> = tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Completed)
            .map(|task| task.id.as_str())
            .collect();
        let tasks: Vec<Value> = tasks
            .iter()
            .filter(|task| !task.is_internal())
            .map(|task| {
                json!({
                    "id": task.id,
                    "subject": task.subject,
                    "status": task.status,
                    "owner": task.owner,
                    "blockedBy": task.blocked_by.iter()
                        .filter(|id| !completed.contains(&id.as_str()))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(Self::produced(json!({ "tasks": tasks })))
    }

    async fn task_update(
        &self,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let context = execution.prepared().context();
        let session = Self::session(context)?;
        let input: TaskUpdateInput = Self::parse(
            TASK_UPDATE_TOOL_NAME,
            execution.prepared().effective_arguments(),
        )?;
        input.validate()?;
        let Some(existing) = self
            .tasks
            .get(&session, &input.task_id)
            .map_err(execution_error)?
        else {
            return Ok(Self::produced(json!({
                "success": false,
                "taskId": input.task_id,
                "updatedFields": [],
                "error": "Task not found",
            })));
        };
        if input.status == Some(UpdateStatus::Deleted) {
            return self.delete_task(&session, &input.task_id, &existing).await;
        }
        if input.status == Some(UpdateStatus::Completed) && existing.status != TaskStatus::Completed
        {
            // Completion is the one transition a hook can refuse. The verdict
            // is taken before anything is written, so a refused completion
            // leaves the task exactly as it was.
            let mut candidate = existing.clone();
            candidate.status = TaskStatus::Completed;
            let outcome = self
                .hooks
                .completed(&session, &candidate, Self::agent(context).as_deref())
                .await;
            if !outcome.blocking_errors.is_empty() {
                return Ok(Self::produced(json!({
                    "success": false,
                    "taskId": input.task_id,
                    "updatedFields": [],
                    "error": outcome.blocking_errors.join("\n"),
                })));
            }
        }
        let (update, mut updated_fields) = input.changes(&existing);
        let fields_changed = !is_empty_update(&update);
        if fields_changed {
            self.tasks
                .update(&session, &input.task_id, update)
                .map_err(execution_error)?;
        }
        // Dependency edges are validated and written after the field update.
        // They are a separate step: an edge that fails leaves the field update
        // in place and reports failure, matching the design's contract that
        // fields and edges are not one transaction.
        for (blocker, blocked, label) in input.edges(&input.task_id) {
            let outcome = self
                .tasks
                .add_edge(&session, &blocker, &blocked)
                .map_err(execution_error)?;
            if let Some(error) = edge_error(&outcome, &blocker, &blocked) {
                // The field update before this edge, and the edges before it,
                // are already written; the refusal does not roll them back.
                if fields_changed || !updated_fields.is_empty() {
                    self.publish_tasks(&session);
                }
                return Ok(Self::produced(json!({
                    "success": false,
                    "taskId": input.task_id,
                    "updatedFields": updated_fields,
                    "error": error,
                })));
            }
            updated_fields.push(label);
        }
        // A no-op update leaves the list unchanged and publishes nothing.
        if fields_changed || !updated_fields.is_empty() {
            self.publish_tasks(&session);
        }
        Ok(Self::produced(json!({
            "success": true,
            "taskId": input.task_id,
            "updatedFields": updated_fields,
            "statusChange": status_change(&existing.status, input.status)
                .map(|(from, to)| json!({"from": from, "to": to})),
        })))
    }

    async fn delete_task(
        &self,
        session: &str,
        id: &str,
        existing: &TaskRecord,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let deleted = self.tasks.delete(session, id).map_err(execution_error)?;
        if deleted {
            self.publish_tasks(session);
        }
        Ok(Self::produced(json!({
            "success": deleted,
            "taskId": id,
            "updatedFields": if deleted { vec!["deleted"] } else { vec![] },
            "error": if deleted { Value::Null } else { json!("Failed to delete task") },
            "statusChange": if deleted {
                json!({"from": existing.status, "to": "deleted"})
            } else {
                Value::Null
            },
        })))
    }

    /// Publishes the complete task list of `session` after a successful write.
    ///
    /// A failing read or outlet never fails the tool call: the write has
    /// already been committed.
    fn publish_tasks(&self, session: &str) {
        let Ok(tasks) = self.tasks.list(session) else {
            return;
        };
        self.events.updated(TodoUpdatedProperties {
            session_id: session.to_owned(),
            todos: tasks
                .iter()
                .filter(|task| !task.is_internal())
                .map(todo_view)
                .collect(),
        });
    }
}

/// Priority reported for every todo. The task model has no priority, and the
/// event schema requires the field.
const TODO_PRIORITY: &str = "medium";

/// Projects a task into the public todo shape.
fn todo_view(task: &TaskRecord) -> TodoUpdatedItem {
    TodoUpdatedItem {
        id: Some(task.id.clone()),
        content: task.subject.clone(),
        status: task.status.as_str().to_owned(),
        priority: TODO_PRIORITY.to_owned(),
        created_by: task.created_by.clone(),
        owner: task.owner.clone(),
    }
}

/// Projects the `TodoWrite` checklist into the public todo shape. A
/// checklist item has no creator or owner of its own.
fn todo_views(todos: &[TodoItem]) -> Vec<TodoUpdatedItem> {
    todos
        .iter()
        .map(|todo| TodoUpdatedItem {
            id: None,
            content: todo.content.clone(),
            status: todo.status.as_str().to_owned(),
            priority: TODO_PRIORITY.to_owned(),
            created_by: None,
            owner: None,
        })
        .collect()
}

fn parallel_mode() -> tool_execution_contracts::ToolExecutionModeResolver {
    Arc::new(|_arguments: &Value| Ok(tool_execution_contracts::ToolExecutionMode::Parallel))
}

fn execution_error(error: task_list_contracts::TaskListError) -> ToolRuntimeError {
    ToolRuntimeError::Execution {
        detail: error.to_string(),
    }
}

fn is_empty_update(update: &TaskUpdate) -> bool {
    update.subject.is_none()
        && update.description.is_none()
        && update.active_form.is_none()
        && update.owner.is_none()
        && update.status.is_none()
        && update.metadata.is_none()
}

fn task_output_descriptor(tool: &'static str) -> tool_execution_contracts::ToolOutputDescriptor {
    Arc::new(move |raw: &ToolRawOutput| {
        let value = raw.value();
        let is_error = value.get("success").and_then(Value::as_bool) == Some(false);
        let content = if is_error {
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Task operation failed")
                .to_owned()
        } else {
            render_task_result(tool, value)
        };
        Ok(ToolResult {
            content,
            structured: Some(value.clone()),
            is_error,
            truncated: false,
        })
    })
}

fn render_task_result(tool: &str, value: &Value) -> String {
    match tool {
        TASK_CREATE_TOOL_NAME => value
            .get("task")
            .and_then(|task| {
                Some(format!(
                    "Task #{} created successfully: {}",
                    task.get("id")?.as_str()?,
                    task.get("subject")?.as_str()?
                ))
            })
            .unwrap_or_else(|| "Task created".to_owned()),
        TASK_GET_TOOL_NAME => match value.get("task") {
            Some(Value::Null) | None => "Task not found".to_owned(),
            Some(task) => render_task(task),
        },
        TASK_LIST_TOOL_NAME => {
            let tasks = value
                .get("tasks")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if tasks.is_empty() {
                return "No tasks found".to_owned();
            }
            tasks
                .iter()
                .map(|task| {
                    let owner = task
                        .get("owner")
                        .and_then(Value::as_str)
                        .map(|owner| format!(" ({owner})"))
                        .unwrap_or_default();
                    let blocked = task
                        .get("blockedBy")
                        .and_then(Value::as_array)
                        .filter(|ids| !ids.is_empty())
                        .map(|ids| {
                            format!(
                                " [blocked by {}]",
                                ids.iter()
                                    .filter_map(Value::as_str)
                                    .map(|id| format!("#{id}"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        })
                        .unwrap_or_default();
                    format!(
                        "#{} [{}] {}{}{}",
                        task.get("id").and_then(Value::as_str).unwrap_or(""),
                        task.get("status").and_then(Value::as_str).unwrap_or(""),
                        task.get("subject").and_then(Value::as_str).unwrap_or(""),
                        owner,
                        blocked
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        TASK_UPDATE_TOOL_NAME => {
            let updated = value
                .get("updatedFields")
                .and_then(Value::as_array)
                .map(|fields| {
                    fields
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!(
                "Updated task #{} {updated}",
                value.get("taskId").and_then(Value::as_str).unwrap_or("")
            )
        }
        _ => value.to_string(),
    }
}

fn render_task(task: &Value) -> String {
    let mut lines = vec![
        format!(
            "Task #{}: {}",
            task.get("id").and_then(Value::as_str).unwrap_or(""),
            task.get("subject").and_then(Value::as_str).unwrap_or("")
        ),
        format!(
            "Status: {}",
            task.get("status").and_then(Value::as_str).unwrap_or("")
        ),
        format!(
            "Description: {}",
            task.get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
        ),
    ];
    if let Some(blocked) = task.get("blockedBy").and_then(Value::as_array)
        && !blocked.is_empty()
    {
        lines.push(format!(
            "Blocked by: {}",
            blocked
                .iter()
                .filter_map(Value::as_str)
                .map(|id| format!("#{id}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(blocks) = task.get("blocks").and_then(Value::as_array)
        && !blocks.is_empty()
    {
        lines.push(format!(
            "Blocks: {}",
            blocks
                .iter()
                .filter_map(Value::as_str)
                .map(|id| format!("#{id}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    lines.join("\n")
}

fn render_todos(todos: &[TodoItem]) -> String {
    let base = "Todos have been modified successfully. Ensure that you continue to use the todo \
                list to track your progress. Please proceed with the current tasks if applicable";
    if todos.is_empty() {
        return base.to_owned();
    }
    format!(
        "{base}\n{}",
        todos
            .iter()
            .map(|todo| format!("- {:?}: {}", todo.status, todo.content))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

fn task_view(task: &TaskRecord) -> Value {
    json!({
        "id": task.id,
        "subject": task.subject,
        "description": task.description,
        "status": task.status,
        "blocks": task.blocks,
        "blockedBy": task.blocked_by,
    })
}

fn status_change(
    from: &TaskStatus,
    to: Option<UpdateStatus>,
) -> Option<(&'static str, &'static str)> {
    let to = match to? {
        UpdateStatus::Deleted => return Some((from.as_str(), "deleted")),
        UpdateStatus::Pending => TaskStatus::Pending,
        UpdateStatus::InProgress => TaskStatus::InProgress,
        UpdateStatus::Completed => TaskStatus::Completed,
    };
    (from != &to).then(|| (from.as_str(), to.as_str()))
}

fn edge_error(outcome: &AddEdgeOutcome, blocker: &str, blocked: &str) -> Option<String> {
    match outcome {
        AddEdgeOutcome::Added | AddEdgeOutcome::AlreadyPresent => None,
        AddEdgeOutcome::TaskNotFound => Some(format!(
            "Cannot add dependency #{blocker} -> #{blocked}: one or both tasks do not exist."
        )),
        AddEdgeOutcome::SelfDependency => Some(format!(
            "Cannot add dependency #{blocker} -> #{blocked}: task cannot depend on itself."
        )),
        AddEdgeOutcome::CycleDetected => Some(format!(
            "Cannot add dependency #{blocker} -> #{blocked}: would create a dependency cycle."
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TodoWriteInput {
    todos: Vec<TodoItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TaskCreateInput {
    subject: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    active_form: Option<String>,
    #[serde(default)]
    metadata: Option<std::collections::BTreeMap<String, Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TaskIdInput {
    #[serde(alias = "id")]
    task_id: String,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum UpdateStatus {
    Pending,
    InProgress,
    Completed,
    Deleted,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TaskUpdateInput {
    #[serde(alias = "id")]
    task_id: String,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    active_form: Option<String>,
    #[serde(default)]
    status: Option<UpdateStatus>,
    #[serde(default)]
    add_blocks: Vec<String>,
    #[serde(default)]
    add_blocked_by: Vec<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    clear_owner: bool,
    #[serde(default)]
    metadata: Option<std::collections::BTreeMap<String, Value>>,
}

impl TaskUpdateInput {
    /// Validates cross-field constraints the schema cannot express.
    fn validate(&self) -> Result<(), ToolRuntimeError> {
        if self.clear_owner && self.owner.is_some() {
            return Err(ToolRuntimeError::InvalidInput {
                name: ToolName::new(TASK_UPDATE_TOOL_NAME)?,
                detail: "`clearOwner` cannot be combined with `owner`".into(),
            });
        }
        if let Some(subject) = &self.subject {
            validate_subject(TASK_UPDATE_TOOL_NAME, subject)?;
        }
        Ok(())
    }

    /// The field update and the names of the fields that actually change.
    fn changes(&self, existing: &TaskRecord) -> (TaskUpdate, Vec<&'static str>) {
        let mut update = TaskUpdate::default();
        let mut fields = Vec::new();
        if let Some(subject) = self
            .subject
            .as_ref()
            .filter(|value| *value != &existing.subject)
        {
            update.subject = Some(subject.clone());
            fields.push("subject");
        }
        if let Some(description) = self
            .description
            .as_ref()
            .filter(|value| *value != &existing.description)
        {
            update.description = Some(description.clone());
            fields.push("description");
        }
        if let Some(active_form) = self
            .active_form
            .as_ref()
            .filter(|value| Some(value.as_str()) != existing.active_form.as_deref())
        {
            update.active_form = Some(active_form.clone());
            fields.push("activeForm");
        }
        if self.clear_owner && existing.owner.is_some() {
            update.owner = Some(OwnerChange::Clear);
            fields.push("owner");
        } else if let Some(owner) = self
            .owner
            .as_ref()
            .filter(|value| Some(value.as_str()) != existing.owner.as_deref())
        {
            update.owner = Some(OwnerChange::Set(owner.clone()));
            fields.push("owner");
        }
        if let Some(metadata) = &self.metadata {
            update.metadata = Some(metadata.clone());
            fields.push("metadata");
        }
        if let Some(status) = self.status {
            let status = match status {
                UpdateStatus::Pending => TaskStatus::Pending,
                UpdateStatus::InProgress => TaskStatus::InProgress,
                UpdateStatus::Completed | UpdateStatus::Deleted => TaskStatus::Completed,
            };
            if status != existing.status {
                update.status = Some(status);
                fields.push("status");
            }
        }
        (update, fields)
    }

    /// Dependency edges to add, paired with the field they change.
    fn edges(&self, task_id: &str) -> Vec<(String, String, &'static str)> {
        let mut edges = Vec::new();
        for blocked in &self.add_blocks {
            edges.push((task_id.to_owned(), blocked.clone(), "blocks"));
        }
        for blocker in &self.add_blocked_by {
            edges.push((blocker.clone(), task_id.to_owned(), "blockedBy"));
        }
        edges
    }
}

fn validate_todos(todos: &[TodoItem]) -> Result<(), ToolRuntimeError> {
    let invalid = |detail: &str| ToolRuntimeError::InvalidInput {
        name: ToolName::new(crate::TODO_WRITE_TOOL_NAME).expect("valid tool name"),
        detail: detail.to_owned(),
    };
    if todos.iter().any(|todo| todo.content.trim().is_empty()) {
        return Err(invalid("`content` cannot be empty"));
    }
    if todos.iter().any(|todo| todo.active_form.trim().is_empty()) {
        return Err(invalid("`activeForm` cannot be empty"));
    }
    Ok(())
}

fn validate_subject(tool: &str, subject: &str) -> Result<(), ToolRuntimeError> {
    if subject.trim().is_empty() {
        return Err(ToolRuntimeError::InvalidInput {
            name: ToolName::new(tool)?,
            detail: "`subject` cannot be empty".into(),
        });
    }
    Ok(())
}

fn todo_write_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["todos"],
        "properties": {
            "todos": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["content", "status", "activeForm"],
                    "properties": {
                        "content": {"type": "string", "minLength": 1},
                        "status": {"type": "string", "enum": ["pending", "in_progress", "completed"]},
                        "activeForm": {"type": "string", "minLength": 1}
                    }
                }
            }
        }
    })
}

fn task_create_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["subject"],
        "properties": {
            "subject": {"type": "string", "minLength": 1},
            "description": {"type": "string"},
            "activeForm": {"type": "string"},
            "metadata": {"type": "object"}
        }
    })
}

fn task_id_schema(keys: &[&str]) -> Value {
    let mut properties = serde_json::Map::new();
    for key in keys {
        properties.insert((*key).to_owned(), json!({"type": "string"}));
    }
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["taskId"],
        "properties": properties
    })
}

fn task_update_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["taskId"],
        "properties": {
            "taskId": {"type": "string"},
            "id": {"type": "string"},
            "subject": {"type": "string"},
            "description": {"type": "string"},
            "activeForm": {"type": "string"},
            "status": {
                "type": "string",
                "enum": ["pending", "in_progress", "completed", "deleted"]
            },
            "addBlocks": {"type": "array", "items": {"type": "string"}},
            "addBlockedBy": {"type": "array", "items": {"type": "string"}},
            "owner": {"type": "string"},
            "clearOwner": {"type": "boolean"},
            "metadata": {"type": "object"}
        }
    })
}

#[cfg(test)]
#[path = "../tests/unit/tools.rs"]
mod tests;
