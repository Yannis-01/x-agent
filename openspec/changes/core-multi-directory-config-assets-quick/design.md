## Context

Core already has native `.cac` catalogs, settings projection, permission matching, agent dispatch, and MCP connection management. The compatibility change must adapt OpenCode, Claude, and `.agents` assets at those existing seams without changing native source priority or allowing compatibility files to become writable. The user-provided detailed design is the behavioral authority; this document maps that behavior to Core files and tests.

### Cross-cutting conventions

- `opencodeCompat`, `claudeCompat`, and `agentsCompat` are process-level, user-only switches. Missing or invalid values mean false. They are not injected as effective defaults.
- Skill, command, subagent, and MCP plugins independently register the same three fields under owner `compatibility_assets`. Identical registration is idempotent, so mount order is irrelevant and any one plugin can operate alone.
- Compatibility source order is OpenCode, Claude, then agents; every compatibility source is lower priority than native scopes.
- Project discovery walks from the requested directory toward the effective Git boundary, stops before home, handles nested repositories, and de-duplicates canonical paths.
- Compatibility providers never mutate source files. Skill, command, and agent CRUD returns Unsupported. Removing an OpenCode MCP server is the documented exception: Core writes its name to the local disabled list and leaves `opencode.json/jsonc` unchanged.
- Tool names are explicitly mapped at conversion boundaries. Matching falls back to ASCII case-insensitive equality only when neither name contains `__`.
- All `{file:}` reads use the existing bounded text reader. Failure preserves the original placeholder or follows the existing asset-skip behavior; it never bypasses file-size limits.
- Native user asset roots come from the host configuration/data directory, not a second home-directory lookup. ACP instance storage keeps using the session configuration root for user assets.
- `CODEAGENT3_ADDITIONAL_ASSETS_DIR/agents` is a read-only native source ordered between project and user definitions.
- Each consuming plugin declares and reads `OPENCODE_CONFIG_DIR` through environment-management, then passes the resolved override to shared discovery; the common crate does not read that process variable directly.

## Goals / Non-Goals

### Goals

- Discover and adapt enabled compatibility skills, commands, agents, and OpenCode MCP records.
- Preserve native `.cac` behavior and precedence.
- Make conversion, discovery, read-only behavior, and runtime policy effects deterministic and testable.
- Keep configuration schema ownership local to the consuming plugins.

### Non-Goals

- No new `.agent` top-level source and no `.codeagent` directory.
- No Cordis implementation changes or new external Git dependencies.
- No writable compatibility providers or migration of compatibility files into `.cac`.
- No WebSocket or SSE connector implementation in this change. Their contract/state representations are retained, but connection attempts return an explicit Unsupported error.

## Decisions

1. **Shared compatibility foundation lives in `extension-assets`.** Discovery, JSONC stripping, name mappings, placeholder conversion, color/effort mapping, path equality, and bounded file helpers are shared instead of reimplemented per catalog.
2. **OpenCode conversion is explicit.** Supported fields are mapped individually; unknown fields are ignored. There is no global case or naming-style conversion.
3. **Existing provider contracts remain the catalog seam.** Filesystem and inline compatibility providers project existing summary/detail types and participate in existing first-wins priority logic.
4. **Compatibility switches are user-only and plugin-owned.** The configuration plugin keeps its built-in schema baseline unchanged. Four asset plugins contribute an identical `compatibility_assets` registration without defaults.
5. **Project `.mcp.json` belongs to the canonical Git root.** Reads and writes use `canonical_git_root_or_self(cwd)`, including requests from repository subdirectories. A linked worktree redirects to its main checkout only when Git registration and the backlink both identify this worktree; a copied `.git` marker cannot redirect a write.
6. **MCP normalization precedes native parsing.** A native entry with `command` and no `type` infers stdio. OpenCode local/remote records are converted, then parsed through the same validated representation. OpenCode `{env:}` normalization and bounded `{file:}` substitution are restricted to compatibility input. Resolution of native `${VAR}` placeholders is a separate, still-open authorization boundary; a config document must not grant itself arbitrary process environment reads.
7. **WS/SSE are explicit runtime boundaries.** Contracts and status projection can represent `ws` and `sse`; the current connection layer returns Unsupported instead of mis-parsing them as another transport.
8. **OpenCode MCP removal degrades to local disable.** The source stays untouched, the server is disconnected, and `disabledMcpServers` records the name.
   OpenCode origin is tracked separately and appears as `source: "opencode"` in HTTP status detail; entries keep their documented project/user scope. `McpScope::OpenCode` is only an explicit remove selector, not the stored scope.
9. **JSONC support is comment-only.** Comment removal inserts whitespace so tokens cannot merge. Trailing commas are not accepted unless the underlying JSON parser accepts them.
10. **Case-insensitive Markdown rules are applied before filtering.** `SKILL.md` and `.md` extensions use ASCII case-insensitive checks. An OpenCode directory containing a `SKILL.md` variant suppresses sibling Markdown skills according to deterministic scan order.
11. **Host-selected user roots are authoritative.** Skill, command, and agent configuration uses `<data_dir>/{skills,commands,agents}`. Runtime assembly uses the non-ephemeral ACP session root when an isolated instance directory exists.
12. **OpenCode environment ownership stays local.** The four asset plugins declare `OPENCODE_CONFIG_DIR`; shared discovery only accepts an optional resolved path and never reads that variable directly.

## File Structure

| File / area | Responsibility | Requirement basis |
| --- | --- | --- |
| `crates/common/extension-assets/src/compat.rs` | Flags, mappings, JSONC, discovery, Git-root helper, color/effort and placeholder conversion | Detailed design §§1–2, 5, 7–8 |
| `crates/common/extension-assets/src/frontmatter.rs` | Narrow retry for problematic top-level YAML scalars | Detailed design §5.1 |
| `crates/common/extension-assets/src/policy.rs` | Tool declaration parsing and legacy-name normalization | Detailed design §§3.2, 8 |
| `crates/core/contracts/skill-command-contracts/src/subtask.rs` | Carry command model/agent/fork dispatch metadata | Detailed design §6.2 |
| `crates/core/contracts/subagent-management-contracts/` | Compatible agent names, source identity, transport fields | Detailed design §§5.2–5.3 |
| `crates/core/contracts/mcp-contracts/src/config.rs` | WS transport representation and public config shape | Detailed design §7.1 |
| `skill-management/src/{catalog,settings,tool_policy}.rs` | Skill providers, compat field registration, required-MCP/tool policy matching | Detailed design §§3, 8.3 |
| `command-management/src/{catalog,plugin,slash}.rs` | Command discovery, inline OpenCode commands, settings registration, model/agent fork dispatch | Detailed design §§4, 6 |
| `subagent-management/src/{catalog,plugin,http}.rs` | Agent discovery/conversion, source projection, read-only behavior, settings registration | Detailed design §5 |
| `mcp/src/{config,store,registry,connection}.rs` | OpenCode discovery/conversion, Git-root project file, precedence, disable-on-remove, explicit unsupported transports | Detailed design §7 |
| `permission/src/permission_rules/` and `check_permission_path_safety.rs` | Case-insensitive non-MCP matching, legacy mapping, lowercase Bash safety | Detailed design §8.3 |
| `agent-runtime` and execution `subagent` | Apply tool policy, permission mode, model inherit, and required service matching case-insensitively | Detailed design §§5.3, 8.3 |
| Corresponding `tests/` trees | Unit and system-development verification without inline production tests | Repository test-layout rules |

## Behavioral Design

### Discovery and merge

The shared walker returns nearest-to-farthest roots through the effective Git boundary and never treats home itself as a project root. OpenCode plural aliases precede singular aliases. Canonical path equality removes worktree/symlink duplicates. Within one scanned skill root, later entries by modification-time order replace an earlier same-name entry; across provider roots and scopes the existing first-wins merge applies.

Skill bundles recognize `SKILL.md` case-insensitively. OpenCode commands and agents recursively accept `.md` case-insensitively. Native, Claude, and agents skill walks follow directory symlinks as required by the source glob contract; canonical directory identities prevent cycles and duplicate traversal, while bounded reads still cap loaded content. OpenCode directory scans do not follow links because that source has no follow-link requirement and may contain arbitrary recursive Markdown trees.

### Conversion and runtime policy

OpenCode command `$N` placeholders are converted from one-based to zero-based only for OpenCode content. Inline command and agent `{file:}` references are relative to the declaring configuration file and bounded by the provider maximum. Command `agent` or `subtask: true` requests fork dispatch; `model` is carried into that dispatch.

OpenCode agent tools map all values other than literal false to allowed tools; false values become disallowed tools. Empty tool objects retain the documented wildcard semantics. Empty permission objects satisfy the “all allow” predicate and map to bypass permissions. `environment: null` falls back to `env`; `model: inherit` and required MCP server names compare case-insensitively where specified.

### MCP

Native source priority remains unchanged. OpenCode records are a final fill-only source. Remote URLs use strict SSE segment detection and WS scheme detection. `{env:V}` becomes `${V}`; `{file:path}` reads relative to the configuration file with the shared size limit and preserves the original placeholder on failure. `enabled: false` entries are skipped.

Project `.mcp.json` reads and writes are rooted at the canonical Git root. Removing an OpenCode record writes a local disable and does not edit the source. WS and SSE remain representable in contracts/status, while the connector returns an explicit Unsupported result.

## Test Design

| Requirement / scenario | Type | Test evidence | Expected result / oracle |
| --- | --- | --- | --- |
| Flags absent default false | ut | `extension-assets::compat::ut_compatibility_flags_default_to_false` | all three flags false |
| Flags are user-only, no injected defaults | ut | per-plugin `ut_compatibility_fields_are_user_only_without_defaults` | owner is `compatibility_assets`; writable is User; default is None |
| Git/home/nested discovery and aliases | ut/sdv | `ut_discovers_nearest_open_code_alias`, `ut_bounds_upward_discovery_by_the_effective_session_root`, command/skill directory tests | nearest-first through effective boundary; home excluded; singular alias found |
| Canonical Git-root MCP project file | sdv | `store::sdv_project_mcp_configuration_uses_the_git_root`, registry project-directory test | nested request reads/writes root `.mcp.json` |
| JSONC comments do not merge tokens | ut | `ut_strips_json_comments_but_not_string_content` | comments removed, strings preserved, invalid `1/*x*/2` remains invalid |
| Tool mappings and MCP exactness | ut/sdv | mapping unit tests; permission `sdv_tool_name_matching_is_case_insensitive_except_for_mcp_compounds` | documented mappings; ordinary names fold case; `__` names remain exact |
| Lowercase Bash path safety | sdv | permission decision regression | lowercase `bash` cannot bypass built-in path rejection |
| OpenCode skill bundle/uppercase Markdown | ut/sdv | skill catalog uppercase/bundle tests and visibility tests | one deterministic bundle; uppercase variants discovered |
| Source-specific skill directory links | sdv | `sdv_skill_scans_apply_source_specific_directory_link_rules` | native/Claude links load with canonical cycle protection; OpenCode recursive links are skipped |
| Skills/commands/agents gated and read-only | sdv | skill visibility, command fields/directories, subagent catalog | disabled flags expose nothing; compat CRUD is Unsupported |
| Command inline/file/model/fork behavior | sdv | command fields/directories and subtask tests | relative bounded file content; `$N` conversion; requested fork/model propagated |
| Agent conversion, empty permission, source projection | sdv | subagent catalog and HTTP tests | tools/deny/effort/color/prompt mapped; `{}` permission bypasses; project/user source retained |
| Frontmatter retry is narrow | ut | `ut_retries_problematic_unquoted_frontmatter_scalars`, `ut_frontmatter_retry_only_quotes_problematic_top_level_values` | only problematic top-level scalar is quoted |
| MCP type/transport/value conversion | ut | MCP config tests including inference, SSE boundary, WS, null environment, oversized file | exact documented transport; bounded read; invalid values rejected |
| Native MCP beats OpenCode | ut/sdv | `merge_with_compat_preserves_native_priority_and_skips_invalid_shadowing`, store discovery test | OpenCode only fills absent names |
| OpenCode MCP remove disables locally | sdv | `removing_an_opencode_server_downgrades_to_disable` | source unchanged; local disabled list contains name; state Disabled |
| OpenCode MCP scope/origin projection | ut/sdv | `ut_opencode_sources_keep_project_and_user_scope`, store discovery, remove tests | effective scope is project/user; compat origin stays read-only and selectable as OpenCode |
| Malformed OpenCode file isolation | sdv | `sdv_malformed_opencode_file_does_not_break_other_mcp_sources` | malformed file skipped; native and later valid compatibility sources remain available |
| WS/SSE connector boundary | ut/sdv | connection/config tests | contract parses transport; connection reports Unsupported |
| Reload still classifies truly invalid entries | sdv | `reload_honours_the_scope_and_reports_invalid_configuration` | command-without-type is valid; entry without type/command is invalid |

## Review Focus

- Compat flags must never appear in the configuration plugin built-in schema or receive default values.
- No compat scanner may run while its flag is false, and runtime flag changes must update subsequent scans.
- Every direct file read introduced for compatibility must be bounded and relative to the declaring file where required.
- Native/Claude/agents skill links must be followed without cycles or duplicate canonical files; OpenCode and non-skill recursive scanners must not gain unintended link traversal.
- Tool-name fallback must not affect MCP compound names, while lowercase ordinary names must reach permission and path-safety checks.
- Native source precedence and native CRUD behavior must remain unchanged.
- OpenCode MCP remove must disable locally without mutating its source.
- Test fixtures must reflect stdio inference: `command` without `type` is valid.

## Risks / Trade-offs

- Repeated field declarations can drift across plugins. Exact regression tests pin owner, fields, scope, and defaults; registry idempotence rejects divergence.
- Opt-in scans add filesystem work. Walks are depth-bounded, symlink cycles are stopped by canonical visited identities, files are size-limited, and scans occur through existing catalog query/reload paths.
- WS/SSE configuration may be visible but not connectable. Explicit Unsupported errors preserve the contract without claiming runtime support.
- OpenCode evolves independently. Explicit mapping and ignored unknown fields avoid accidental semantic expansion.

## Migration Plan

Ship with all switches absent/false. Users enable only the required compatibility sources in user settings. Native entries continue to win, and no source files are migrated or rewritten. Disabling a switch removes the source on the next catalog rescan/reload.

## Resolved Questions

- **Schema owner and mount order:** resolved by identical, idempotent per-plugin registration under `compatibility_assets`.
- **WebSocket:** represented in contracts and status, explicitly Unsupported by the current connector.
- **Command agent/model:** carried through slash rendering into subtask/fork dispatch and covered by command subtask tests.

### Startup sources and native paths

- The resolved primary data directory is NFC-normalized and supports a leading `~`. Additional discovery uses the same path normalization and is suppressed when it aliases the primary directory. An ACP instance's private database directory is not the user asset root.
- Native project asset discovery has read and mutation boundaries: nearest Git-bounded directories are read first, and a linked worktree can inherit a missing asset directory from its main checkout. Local assets are relative to the request directory, never its ancestors. Inherited definitions do not expand the delete target. Agent Local is currently read-only through the existing Core API (the wire delete receipt has no Local scope).
- MCP uses a single canonical project file for reads and writes. The read/modify/rename transaction holds an OS lock on a stable sibling `.mcp.json.lock`; replacing the JSON file does not replace the lock. Atomic temporary files use exclusive creation. Lock files are intentionally not removed after each edit, because doing so would permit distinct locks for the same target.
- An explicitly supplied, host-owned managed MCP file is exclusive when present, even if empty. `CODEAGENT3_STRICT_MCP_CONFIG=true` is the next exclusive layer and exposes dynamic servers only. Settings policy and launch locks apply independently of the selected server sources.
- `CODEAGENT3_DYNAMIC_MCP_CONFIG` is native JSON with a `mcpServers` map. An isolated server or ACP process can receive repeated `--mcp-config` arguments (inline JSON or a file) and `--strict-mcp-config`. Explicit documents are merged in argument order and replace the inherited dynamic document. On file import, OpenCode `{file:}` resolves from the input's directory, subject to a document-level byte budget. Compatibility origin does not change project/user policy scope.
