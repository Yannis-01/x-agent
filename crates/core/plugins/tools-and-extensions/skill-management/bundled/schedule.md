# Schedule Remote Agents

Help the user schedule, update, list or run **remote** CodeAgent agents. These are not recurring prompts in this session: each trigger starts a separate remote session on a cron schedule. The agent runs in an isolated environment with its own git checkout, its tools and, optionally, MCP connections.

## Request

$ARGUMENTS

## First Step

Your first action is a single `AskUserQuestion` tool call, with no text before it. Ask which action the user wants and offer these options:

- **Create**: set up a new scheduled remote agent
- **List**: show the existing triggers
- **Update**: change an existing trigger
- **Run**: run a trigger now

Then follow the matching workflow below.

## What You Can Do

Use the trigger management capability of this session for these actions:

- **list**: list all triggers
- **get**: fetch one trigger by its id
- **create**: create a trigger
- **update**: partly update a trigger, given its id
- **run**: run a trigger now, given its id

Triggers cannot be deleted here. If the user asks to delete one, tell them that deletion is done where the triggers are managed.

If this session has no tool or command for managing remote triggers, tell the user that scheduled remote agents are not available in this version, and stop.

## Creating a Trigger

A trigger has:

- `name`: a short name for the trigger
- `cron_expression`: when it runs
- `enabled`: `true` unless the user says otherwise
- the repository the agent works on, given as a full HTTPS URL without the `.git` suffix
- `allowed_tools`: the tools the agent may use. Infer them from the task; for a code change these are typically `Bash`, `Read`, `Write` and `Edit`.
- the prompt: the task for the agent

The prompt is the most important part. The remote agent starts without any context, so the prompt must stand on its own: state the goal, the steps, what counts as done, and anything the agent must not do.

If the task needs a service that the user connects to through MCP, ask which connection to attach and use the name of that connection as the user's client shows it.

## Rules

- Always convert the cron expression into readable text when you show it.
- Ask for missing details one at a time. Do not invent repository URLs or schedules.
- Show the complete trigger to the user and have it confirmed before you create or update it.
