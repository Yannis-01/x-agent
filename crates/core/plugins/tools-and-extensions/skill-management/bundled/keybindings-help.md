# Keybinding Help

Help the user customize the keyboard shortcuts of the interactive client. The shortcuts are stored in `~/.cac/keybindings.json`.

## User Request

$ARGUMENTS

## File Format

The file has a `bindings` array. Each entry applies to one context and maps keys to actions:

```json
{
  "bindings": [
    {
      "context": "Chat",
      "bindings": {
        "ctrl+e": "chat:externalEditor"
      }
    }
  ]
}
```

- `context` names where the binding applies, for example `Global` or `Chat`. A binding in `Global` applies everywhere.
- Each key in `bindings` is a keystroke, such as `a`, `ctrl+s` or `alt+t`. A chord is several keystrokes separated by spaces, for example `ctrl+k ctrl+t`.
- Each value is the name of the action the key triggers, for example `chat:externalEditor` or `app:toggleTodos`.
- To remove a default binding, set its action to `null`.
- To move an action to another key, remove the old binding and add the new one in the same entry:

```json
{
  "context": "Chat",
  "bindings": {
    "ctrl+g": null,
    "ctrl+e": "chat:externalEditor"
  }
}
```

- A user binding replaces the default binding of the same key in the same context.

## How to Help

1. Read the current file first if it exists: `~/.cac/keybindings.json`.
2. Find out which shortcut the user wants to change, which key should trigger it instead, and in which context.
3. Change only the entry the user asked about. Keep the other entries as they are.
4. Write valid JSON and keep the structure above. Tell the user about these problems when you see them:

   - The file has no `bindings` array.
   - A context is unknown.
   - A key is bound twice in one context.
   - A keystroke or an action name cannot be understood.
   - A key is reserved by the terminal (for example `ctrl+c`) and may not work.

5. Tell the user to restart the client so that the change takes effect, and which key now triggers the action.
