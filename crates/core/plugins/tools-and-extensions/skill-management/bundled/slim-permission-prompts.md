# Slim Permission Prompts

Reduce the number of permission prompts the user sees. Do this by adding allow rules for the tools and commands that the user needs often and that are safe to run without a prompt.

## Request

$ARGUMENTS

## Where the Rules Go

Allow rules are listed in the `permissions.allow` array of a settings file:

- `~/.cac/settings.json`: personal rules for all projects
- `<project>/.cac/settings.json`: rules shared with the team through version control
- `<project>/.cac/settings.local.json`: personal rules for this project. Put the rules that come out of this analysis here unless the user asks for another file.

## Rule Syntax

| Rule | What it allows |
|---|---|
| `Read` | every call of the `Read` tool |
| `Bash(git status)` | exactly the command `git status` |
| `Bash(git:*)` | every command that starts with `git` |
| `mcp__<server>__<tool>` | one tool of an MCP server |

## How to Help

1. Find out which prompts the user sees most. When the request does not say, ask the user which tools or commands they are asked about again and again.
2. For each candidate, decide whether it is read-only and safe to run without a prompt:

   - Safe: reading files, listing directories, searching, status queries such as `git status`, `git log` and `git diff`, and running the test suite.
   - Not safe by default: anything that writes, deletes, sends data or installs packages, and any command that uses variables or command chaining (`&&`, `;`, `|`).

3. Read the target settings file before you change it. Keep the existing settings and merge the new rules into `permissions.allow`.
4. Prefer the narrowest rule that covers the user's need: an exact command before a prefix, and a prefix before a whole tool.
5. Do not add rules for tools that are already allowed without a prompt.
6. Show the user the rules you added and what each one allows.

## Example

```json
{
  "permissions": {
    "allow": ["Read", "Bash(git status)", "Bash(git log:*)", "Bash(npm test)"]
  }
}
```
