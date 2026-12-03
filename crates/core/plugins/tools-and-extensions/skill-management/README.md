# Skill Management

File-backed skill catalogue for CodeAgentCore. The plugin is a Cordis L2 under
`tools-and-extensions` and publishes `codeagent.skill.catalog`.

## Service

```rust
let catalog = context.lookup_service::<core_services::SkillCatalogService>()?;
let skills = catalog.list()?;
let detail = catalog.get("safe-edit")?;
let body = catalog.load("safe-edit")?;
catalog.set_enabled("safe-edit", false)?;
```

| Method | Purpose |
|---|---|
| `list()` | Enabled/disabled summaries, sorted by name |
| `get(name)` | Metadata plus the full instruction body (detail is readable even when disabled) |
| `load(name)` | Body for actual use; disabled skills return `Disabled` |
| `set_enabled(name, enabled)` | Toggle and persist to `extensions/skills.json` |

`get` and `load` currently return the Markdown body as-is. Parameter
substitution, `when_to_use`, invocation policy and richer frontmatter are
deferred; only `name` and `description` are read from frontmatter.

## Sources

The bundled `FileSystemSkillProvider` scans:

- `~/.cac/skills`
- `<cwd>/.cac/skills`

Both directory bundles (`<name>/SKILL.md`) and flat `<name>.md` files are
accepted. `name` falls back to the directory/file stem when frontmatter omits
it; `description` falls back to the first body line. Invalid files are logged
and skipped.

Each scope is its own provider (`FileSystemSkillProvider::user` / `::project`).
Name collisions resolve by **scope** first (project beats user), then by the
provider's `priority()`, then by registration order — so an external provider
never depends on when it was registered. Only two scopes exist: `user` and
`project`.

## Extending

Other plugins can contribute sources without touching the filesystem
implementation:

```rust
let registration = catalog.register_provider(Arc::new(MySkillProvider));
// keep `registration` in the owning generation; dropping it unregisters.
```

`MySkillProvider` implements `core_contracts::SkillProvider` (`list`/`get`).
The registry merges providers in registration order (first wins) and owns
visibility.

## Slash command

When `slash-command` is mounted, every discovered skill is registered as
**`/<skillname>`**. Invoking it submits the skill body as a user turn, exactly
as if the user had pasted the Markdown.

- A disabled skill cannot be invoked (`load` returns `Disabled`).
- The plugin polls the catalogue every second and registers or unregisters
  commands as files appear or disappear, so new skills are usable without a
  restart.
- The dependency on the registry is optional: without it the catalogue works
  and no commands are registered.

Enable/disable is exposed through `SkillCatalogService::set_enabled` (SDK),
not through a slash command.

## Current scope

List/detail/enable/disable/load and provider registration only. Scope layering,
rank, change events, runtime registration, async providers and the model-facing
`skill` tool are follow-ups; the service names above stay stable when added.