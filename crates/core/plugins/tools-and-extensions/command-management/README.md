# Command Management

File-backed prompt-command catalogue for CodeAgentCore. The plugin is a Cordis
L2 under `tools-and-extensions` and publishes `codeagent.command.catalog`.

A command is a Markdown file with YAML frontmatter; the file path defines its
name, and subdirectories form a `:` namespace (`team/fix.md` → `team:fix`).

This is intentionally **not** a UI slash-command registry: it does not parse
`/name`, register handlers, or execute commands against an agent. It only
discovers local prompt assets and returns their content to a consumer.

## Service

```rust
let catalog = context.lookup_service::<core_services::CommandCatalogService>()?;
let commands = catalog.list()?;
let detail = catalog.get("team:fix")?;
let body = catalog.load("team:fix")?;
```

| Method | Purpose |
|---|---|
| `list()` | Command summaries, sorted by name |
| `get(name)` | Metadata plus the full prompt body |
| `load(name)` | Prompt body for actual use |

`get` and `load` currently return the Markdown body as-is. Parameter
substitution, `when_to_use`, `argument-hint` and richer frontmatter are
deferred; only `description` (and the file-derived name) are used.

## Sources

The bundled `FileSystemCommandProvider` scans:

- `~/.cac/commands`
- `<cwd>/.cac/commands`

Each scope is its own provider (`FileSystemSkillProvider::user` /
`::project`). Name collisions resolve by **scope** first (project
beats user), then by the provider's `priority()`, then by
registration order — so an external provider never depends on when it
was registered. Only two scopes exist: `user` and `project`. Symlinks are skipped;
oversized or malformed files are logged and skipped. `description` falls back
to the first body line.

## Extending

Other plugins can register additional command sources:

```rust
let registration = catalog.register_provider(Arc::new(MyCommandProvider));
// keep `registration` in the owning generation; dropping it unregisters.
```

`MyCommandProvider` implements `core_contracts::CommandProvider` (`list`/`get`).
The registry merges providers in registration order.

## Relationship to skills

Both catalogues share the same file parsing crate, but they are separate
services and crates. If a name exists in both, the consuming module decides
precedence; the two plugins never call each other.

## Slash command

When `slash-command` is mounted, every discovered asset is registered as
**`/<name>`**, with subdirectories as a `:` namespace:

| File | Command |
|---|---|
| `review.md` | `/review` |
| `team/fix.md` | `/team:fix` |

Invoking it submits the prompt body as a user turn. The plugin polls the
catalogue every second and registers or unregisters commands as files change,
so new commands are usable without a restart. The dependency on the registry
is optional.

## Current scope

List/detail/load and provider registration only. Enable/disable, scope
layering, rank, change events, runtime registration, async providers and a
UI command handler registry are follow-ups.