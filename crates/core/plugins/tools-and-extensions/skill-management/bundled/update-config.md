# Update Config Skill

Help the user manage their CodeAgent configuration through the settings files.

## CRITICAL: Read Before Write

Always read the target settings file before you edit it. The file holds the user's existing settings, and they must be kept.

## CRITICAL: Use AskUserQuestion for Ambiguity

When the request does not make clear which file to edit or which setting to change, ask the user with the `AskUserQuestion` tool.

## When Hooks Are Required

Automated behaviors ("from now on when X", "each time X", "whenever X", "before or after X") require a hook. The harness runs hooks; they cannot be replaced by memory or preferences.

## Workflow

1. Decide which settings file to change:

   | File | Scope | Version control | Use for |
   |------|-------|-----------------|---------|
   | `~/.cac/settings.json` | Global | Not in a repository | Personal preferences for all projects |
   | `.cac/settings.json` | Project | Committed | Team-wide hooks, permissions and plugins |
   | `.cac/settings.local.json` | Project | Not committed | Personal overrides for this project |

   Settings load in the order user, project, local. A later file overrides an earlier one.

2. Read the file to see the current configuration.
3. Decide whether the change adds an entry to an array, updates a value, or adds a new key.
4. Make the change and keep the file valid JSON.
5. Explain what you changed and why.

## Merging Arrays

When you add to an array such as `permissions.allow` or a hook list:

- Read the file first and keep every existing entry.
- Append the new entries to the existing array.
- Never replace the array with only the new entries.

Example: `permissions.allow` is `["Bash(npm run lint)", "Edit"]` and the user wants to add `Bash(npm test)`. The result is `["Bash(npm run lint)", "Edit", "Bash(npm test)"]`.

## Settings Reference

### Permissions

```json
{
  "permissions": {
    "allow": ["Bash(npm:*)", "Read"],
    "deny": ["Bash(rm -rf:*)"]
  }
}
```

The rules are written like this:

- An exact match, for example `"Bash(npm run test)"`.
- A prefix with a wildcard, for example `"Bash(git:*)"`, which matches `git status`, `git commit` and so on.
- A tool name only, for example `"Read"`, which allows every call of that tool.

### Environment Variables

```json
{
  "env": {
    "DEBUG": "true"
  }
}
```

### Skills

- `skillSearchEnabled`: `false` lists every skill to the model and turns off skill search. The default is `true`.
- `alwaysResidentSkills`: names of skills that are always listed to the model.
- `allowInlineShellInSkills`: `true` lets a skill run inline shell commands before its body is submitted. The default is `false`.

### Hooks

A hook runs a command at a point in the life of a session. `PreToolUse` runs before a tool is used and `PostToolUse` runs after it; other events are described in the documentation of the hook module.

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          {
            "type": "command",
            "command": "your-command-here"
          }
        ]
      }
    ]
  }
}
```

- The key under `hooks` is the event name.
- `matcher` selects the tools the hook applies to. Several tools are separated with `|`.
- A hook has the type `command` and the command to run. The hook receives information about the call as JSON on standard input.

### Plugins

```json
{
  "enabledPlugins": {
    "plugin-name@source": true
  }
}
```

## Common Mistakes to Avoid

1. Replacing instead of merging. Always keep the existing settings.
2. Editing the wrong file. Ask the user when the scope is not clear.
3. Writing invalid JSON. Check the syntax after the change.
4. Forgetting to read the file first.

## Troubleshooting Hooks

When a hook does not run:

1. Check the settings file: read `~/.cac/settings.json` and `.cac/settings.json`.
2. Check that the JSON is valid. A file with invalid JSON is not applied.
3. Check that the event name is spelled correctly.
4. Check that `matcher` matches the tool name, for example `Bash`, `Write` or `Edit`.
5. Run the hook command by hand to see whether it works.
