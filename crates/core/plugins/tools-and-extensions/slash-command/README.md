# Slash Command

Slash-command **abstraction layer** for CodeAgentCore. The plugin is a Cordis
L2 under `tools-and-extensions` and publishes `codeagent.slash-command.registry`.

It owns a registry and a dispatcher and **hardcodes no command**. Feature
plugins register their own commands during `apply`; the TUI and HTTP adapters
dispatch through the same service. This keeps the command surface open: a
plugin that is not mounted simply contributes nothing.

## Service

```rust
let registry = context.lookup_service::<SlashCommandRegistryService>()?;

// Contribute a command (returns a handle; dropping it unregisters).
let registration = registry.register(
    "skills",
    "List, inspect, enable or disable skills",
    &["sk"],                 // optional aliases
    Arc::new(MyHandler),
)?;

// Dispatch a raw line.
let result = registry.dispatch_line("/skills off demo", &ctx).await?;
```

`SlashCommandHandler::execute(&self, raw_args, context)` returns a boxed
future so handlers can be stored as `Arc<dyn SlashCommandHandler>`. The
context carries the session id and a cancellation token.

## Results

| Variant | Meaning | Client behaviour |
|---|---|---|
| `Text(content)` | shown directly to the user | print it; never sent to the model |
| `Submit(content)` | the content is admitted as a user turn | server submits through the normal admission path and returns the `turn_id`; the reply arrives through the event stream |

`Clear` from the design is a follow-up.

## Errors

| Variant | Meaning | HTTP |
|---|---|---|
| `Unknown` | no command or alias with that name | 404 |
| `Conflict` | name or alias already registered | 409 |
| `InvalidName` | name not lowercase `[a-z0-9_-]` | 400 |
| `InvalidArgument` | handler rejected the arguments | 400 |
| `Failed` | handler failed | 500 |

## Registering from a plugin

Declare the registry as an **optional** dependency so the feature plugin still
works when the registry is not mounted:

```rust
fn inject(&self, _: &Input) -> InjectSpec {
    InjectSpec::none().optional::<SlashCommandRegistryService>()
}

async fn apply(&self, ctx: PluginRunContext, input: &Input) -> Result<(), Error> {
    if let Ok(registry) = ctx.service_snapshot::<SlashCommandRegistryService>() {
        let registration = my_slash::register(&registry, catalog)?;
        ctx.defer_sync("slash:mine", move || { drop(registration); Ok::<_, Infallible>(()) })?;
    }
    Ok(())
}
```

The registration handle is owned by the plugin generation; disposing the
plugin unregisters its command automatically.

## HTTP (bootstrap)

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/v1/slash-commands` | list contributed commands |
| `POST` | `/api/v1/slash-commands/execute` | dispatch `{ line, session_id? }`; a `Submit` result is admitted as a turn and the response carries `turn_id` |

Skills and command assets have their own management endpoints under
`/api/v1/skills*` and `/api/v1/commands*` (see `core-sdk::Client`); they are
served by the owning plugins and are not part of the registry.

## Current contributors

- `skill-management` → one command per skill: `/<skillname>` (submits the body)
- `command-management` → one command per asset: `/<name>`, with subdirectories
  as a `:` namespace (`team/fix.md` → `/team:fix`)

Both plugins poll their catalogue every second and register/unregister commands
as files appear or disappear, so `/<name>` follows the files without a restart.

## Command names

Lowercase letters, digits, `-`, `_` and `:` (namespace separator), up to 128
characters. `:` is what lets file-backed commands map one-to-one onto slash
commands.

## Current scope

Registry, aliases, stale-safe RAII unregistration, text results, HTTP and TUI
dispatch. Telemetry, CapabilityGateway checks, `Clear`/`ForwardToModel`
results, async event cache and ACP `session.command` are follow-ups.