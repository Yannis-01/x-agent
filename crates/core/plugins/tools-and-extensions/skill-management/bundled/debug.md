# Debug Skill

Help the user debug an issue they are encountering in this CodeAgent session.

## Issue Description

$ARGUMENTS

## Settings

Remember that settings are in:

- user: `~/.cac/settings.json`
- project: `<project>/.cac/settings.json`
- local: `<project>/.cac/settings.local.json`

## Instructions

1. Review the user's issue description. If it is empty, ask the user what went wrong before you investigate.
2. Look for evidence of the problem: error messages in this conversation, the settings files above, and the log files of the service if the user can point you to them. Search logs for `[ERROR]` and `[WARN]` lines, stack traces, and failure patterns.
3. If the problem concerns a CodeAgent feature, consult the `codeagent-guide` subagent to understand how the feature is meant to work.
4. Explain what you found in plain language.
5. Suggest concrete fixes or next steps.
