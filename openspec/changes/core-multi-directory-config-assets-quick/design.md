## Context

The shared `extension-assets` crate already parses frontmatter and the skill/command/agent catalogs already accept providers with `ExtensionScope::Compat`. The missing pieces are shared path discovery and conversion semantics, plus provider registration and MCP normalization. The implementation must preserve native `.cac` behavior, avoid reading compatibility directories unless explicitly enabled, and never permit catalog CRUD APIs to mutate compatibility files.

### Cross-cutting conventions

- Compatibility source order is OpenCode, then Claude, then agents; all compatibility sources are below native scopes.
- Project discovery walks from the requested directory toward its effective Git boundary, stops before the home directory, and compares normalized paths case-insensitively on Windows.
- Compatibility providers are read-only. Their `create`, `update`, and `remove` operations return the existing unsupported/read-only error path.
- Tool names are mapped at the conversion boundary and matched case-insensitively only for names without `__`, so MCP compound names remain exact.
- Tests live beside each crate in `tests/` and temporary evidence stays under `target/`.

## Goals / Non-Goals

**Goals:**

- Implement the documented compatibility behavior for all four asset classes.
- Keep native provider precedence and existing settings semantics stable.
- Make JSONC and frontmatter conversion deterministic and testable without network access.

**Non-Goals:**

- Do not copy Cordis implementations or change external Git dependencies.
- Do not make compatibility assets writable, or introduce a `.agent` top-level source.
- Do not change client crates or the native `.cac` file format.

## Decisions

1. **Put reusable parsing and discovery in `extension-assets`.** This avoids three subtly different directory walkers and makes hidden/unit tests independent from Cordis plugin mounting.
2. **Use explicit OpenCode conversion functions.** Field names are not globally camel/snake/kebab converted; each supported field is mapped by the compatibility contract and unknown fields are ignored.
3. **Reuse existing provider contracts.** Each catalog gets read-only filesystem providers using `CompatSource`; this preserves catalog merge, state, and HTTP projection behavior.
4. **Normalize MCP values before `parse_server`.** OpenCode and Claude inputs are converted to the existing `McpServerEntry` transport shape, so connection code remains unchanged.

## Risks / Trade-offs

- [Risk] Upward discovery can duplicate files through symlinks or worktrees -> [Mitigation] compare canonical paths for de-duplication and keep a deterministic nearest-first order.
- [Risk] OpenCode fields evolve independently -> [Mitigation] ignore unsupported fields, keep conversion tables explicit, and cover every documented mapping with unit tests.
- [Risk] Compatibility scans add filesystem work -> [Mitigation] scans are opt-in, bounded by the existing file-size limit, and performed only when catalogs are queried.

## Migration Plan

Ship with all three settings false. Users enable only the compatibility source they need. Native `.cac` entries continue to win; disabling a setting immediately removes that source on the next catalog rescan. No persisted data migration is required.

## Open Questions

- The existing configuration plugin owns schema registration; the final provider wiring must follow the exact host mount order used by the current server assembly.
