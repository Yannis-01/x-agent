## 1. Shared compatibility foundation

- [x] 1.1 Add shared flags, tool-name mappings, bracket-aware tool-list parsing, JSONC comment handling, path discovery, canonical Git-root lookup, color/effort mapping, and placeholder conversion in `crates/common/extension-assets/src/compat.rs`.
- [x] 1.2 Add unit coverage for defaults, mappings, MCP-name exactness, JSONC token boundaries, Windows-safe path equality, Git/home/nested-repository discovery, aliases, and configuration-file precedence.
- [x] 1.3 Extend `frontmatter.rs` with the documented problematic top-level scalar retry while preserving comments, blocks, nested YAML, and valid native semantics.
- [x] 1.4 Enforce bounded reads for all compatibility `{file:}` consumers and follow required skill-directory symlinks with canonical cycle prevention.

## 2. Skills and commands

- [x] 2.1 Add read-only Claude and agents filesystem providers with recursive command scanning and case-insensitive `SKILL.md` skill scanning.
- [x] 2.2 Add OpenCode plural/singular directory and inline JSON discovery with explicit command/skill conversion and one-based placeholder conversion.
- [x] 2.3 Register compatibility providers behind the three flags and cover precedence, same-directory bundle suppression, duplicate behavior, uppercase Markdown, and read-only CRUD.
- [x] 2.4 Carry OpenCode command `agent`, `subtask`, and `model` metadata through slash rendering into fork dispatch.
- [x] 2.5 Register the three user-only compatibility fields idempotently from Skill and Command without changing the configuration plugin built-in schema.

## 3. Agents and runtime policy

- [x] 3.1 Support compatible agent names and add recursive Claude/agents providers with project/user source projection.
- [x] 3.2 Convert OpenCode agent frontmatter and inline JSON agents, including bounded prompt files, tools, empty permission objects, effort, color, model, and skip rules.
- [x] 3.3 Register agent compatibility providers and enforce read-only CRUD behavior.
- [ ] 3.4 OUT OF SCOPE (user ruling): runtime case-insensitive matching in permission/skill-policy/agent-runtime/subagent-selection is not part of directory ingestion; reverted. Only parse-time normalization in the conversion layer is kept.
- [ ] 3.5 OUT OF SCOPE (user ruling): follows 3.4; reverted with it.
- [x] 3.6 Register the three user-only compatibility fields idempotently from Subagent Management.
- [x] 3.7 Use the host-selected data directory for native user assets, add the read-only additional agent source, and route `OPENCODE_CONFIG_DIR` through each plugin's environment registration.

## 4. MCP and integration

- [x] 4.1 Add command-without-type stdio inference and OpenCode JSON/JSONC MCP transport/value conversion, including strict SSE/WS detection and `environment: null` fallback.
- [x] 4.2 Preserve native precedence, skip disabled entries, retain explicit WS/SSE Unsupported behavior, and make OpenCode remove write a local disable without editing its source.
- [x] 4.3 Root project `.mcp.json` reads/writes at the canonical Git root and cover nested-directory behavior.
- [x] 4.4 Register the three user-only compatibility fields idempotently from MCP without injecting defaults.
- [x] 4.5 Add unit and integration coverage for discovery, conversions, bounded file expansion, source precedence, removal, reload classification, and runtime connection boundaries.

- [x] 4.6 Verify Additional `.mcp.json`, managed/strict exclusivity with policy enforcement, explicit process launch configuration, and cross-writer locking.
- [ ] 4.7 OUT OF SCOPE (user ruling): `${VAR}` process-environment expansion is an MCP plugin implementation concern, not directory ingestion. This change only normalizes `{env:VAR}` to `${VAR}`; the MCP plugin owner handles actual environment reads under its own registration rules.

## 5. Review and gates

- [x] 5.1 Record hidden rules and iterative review findings in `review.md`; fix every blocking/major finding before approval.
- [x] 5.2 Run `openspec validate --strict`, test-layout and plugin-boundary checks, `git diff --check`, affected package tests, and workspace all-target check. Done: all green on the narrowed scope; `rust_sdk_permission_events` baseline timeout recorded separately in review.md.
- [x] 5.3 Review persistent artifacts and remove obsolete tests, fixtures, reports, caches, backups, or superseded documents; record retained candidates and reasons. See Round 12 cleanup note in review.md.
- [x] 5.4 Complete the final review round and award at least 95 only if no blocking/major finding or behavior-verification gap remains. Final: 95/100, no blocking items in scope.
