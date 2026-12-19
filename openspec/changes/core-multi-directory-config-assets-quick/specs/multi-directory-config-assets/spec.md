## ADDED Requirements

### Requirement: Compatibility sources are opt-in user settings

The system SHALL expose `opencodeCompat`, `claudeCompat`, and `agentsCompat` as user-only settings. Missing, invalid, project, or local values SHALL NOT enable a source. The settings SHALL default to false without injecting false values into the effective configuration.

#### Scenario: Disabled source is not scanned
- **WHEN** `claudeCompat` is absent or false
- **THEN** `.claude/skills`, `.claude/commands`, and `.claude/agents` are not exposed

#### Scenario: Project value cannot enable a process switch
- **WHEN** a project or local settings file sets `opencodeCompat: true` and the user setting is absent
- **THEN** OpenCode assets remain disabled

#### Scenario: Any asset plugin can register the switches
- **WHEN** Skill, Command, Agent, or MCP is mounted with the schema registry in any order
- **THEN** the same `compatibility_assets` declaration is accepted idempotently

#### Scenario: Host configuration directory owns user assets
- **WHEN** the host selects a non-default configuration/data directory
- **THEN** native user skills, commands, and agents are loaded from its `skills`, `commands`, and `agents` children rather than from a second `~/.cac` lookup

#### Scenario: OpenCode user override is plugin-scoped
- **WHEN** `OPENCODE_CONFIG_DIR` is registered and visible to an asset plugin
- **THEN** that directory replaces the default OpenCode user candidates and shared discovery performs no direct process-environment read

### Requirement: Compatibility assets preserve source ownership

Skill, command, and agent compatibility providers SHALL be read-only. OpenCode MCP definitions SHALL also remain source-read-only, but removing one through the MCP API SHALL degrade to a local disable operation.

#### Scenario: Compatibility catalog asset cannot be edited
- **WHEN** a caller requests create, update, or removal through a skill, command, or agent compatibility provider
- **THEN** the catalog returns its existing Unsupported/read-only error and leaves the source unchanged

#### Scenario: Additional agents are read-only
- **WHEN** `CODEAGENT3_ADDITIONAL_ASSETS_DIR/agents` contains a definition
- **THEN** it is ordered below project and above user definitions and cannot be created, edited, or removed through the catalog

#### Scenario: OpenCode MCP removal disables locally
- **WHEN** a caller removes an active OpenCode MCP server
- **THEN** Core leaves the OpenCode configuration unchanged, records the name in the local disabled list, disconnects it, and reports Disabled

### Requirement: Project compatibility directories are discovered deterministically

The system SHALL walk from the requested working directory toward its effective Git boundary, stop before the home directory, support OpenCode plural and singular child-directory aliases in plural-first order, follow native/Claude/agents skill-directory symlinks without revisiting the same canonical directory, and de-duplicate the same canonical path.

#### Scenario: Nearest project source wins
- **WHEN** two ancestor compatibility directories define the same asset name
- **THEN** the directory nearest the working directory is considered first

#### Scenario: OpenCode singular alias is supported
- **WHEN** an OpenCode project contains `.opencode/skill/example.md` but no `skills` directory
- **THEN** the file is discovered as an OpenCode skill

#### Scenario: Home is not a project source
- **WHEN** upward discovery reaches the user's home directory
- **THEN** it stops before reading a project compatibility directory from home

#### Scenario: Markdown matching is case-insensitive
- **WHEN** a compatibility directory contains `SKILL.MD` or a command ending in `.MD`
- **THEN** the asset is discovered according to the source-specific bundle rules

### Requirement: Tools and formats are converted explicitly

The system SHALL map documented OpenCode and legacy tool names to Core names, compare non-MCP names case-insensitively as a fallback, preserve exact matching for names containing `__`, parse JSONC comments without merging adjacent tokens, and convert OpenCode command and agent fields according to the compatibility mapping.

#### Scenario: OpenCode tool object is converted
- **WHEN** an OpenCode agent declares `tools: {bash: true, write: false}`
- **THEN** Core receives `Bash` in allowed tools and `Write` in disallowed tools

#### Scenario: Empty permission object bypasses prompts
- **WHEN** an OpenCode agent declares `permission: {}`
- **THEN** Core maps the all-allow result to bypass permissions

#### Scenario: MCP compound names remain exact
- **WHEN** a policy compares `mcp__Docs__search` with `mcp__docs__search`
- **THEN** the case-insensitive fallback is not applied

#### Scenario: Lowercase Bash still receives path checks
- **WHEN** a rule or compatibility asset invokes tool name `bash`
- **THEN** the same built-in path-safety checks as canonical `Bash` are applied

#### Scenario: JSONC configuration is accepted safely
- **WHEN** `opencode.jsonc` contains comments around a valid JSON object
- **THEN** the `agent`, `command`, and `mcp` records are parsed without comments and comment removal does not concatenate neighboring tokens

#### Scenario: OpenCode command placeholders and dispatch are adapted
- **WHEN** an OpenCode command uses `$1`, a model, and an agent or subtask request
- **THEN** the body uses Core index `$0` and dispatch carries the requested model into a forked subagent run

#### Scenario: Compatibility file references are bounded
- **WHEN** an inline command, inline agent, or OpenCode MCP value references `{file:path}`
- **THEN** the path is relative to its declaring configuration and the existing maximum file-size limit is enforced

### Requirement: Agent compatibility preserves documented semantics

The system SHALL retain project/user source identity, support compatible names, map effort and color, skip primary or disabled OpenCode agents, preserve tool allow/deny semantics, and treat `model: inherit` case-insensitively.

#### Scenario: Agent source remains observable
- **WHEN** equivalent compatibility agents are loaded from project and user locations
- **THEN** the winning definition reports the corresponding project or user source

#### Scenario: Required MCP names are case-insensitive
- **WHEN** an agent or skill requires MCP server `Docs` and the connected server is named `docs`
- **THEN** the requirement is considered satisfied

### Requirement: MCP compatibility preserves native precedence and project rooting

The system SHALL infer stdio for entries with a command and no type, map OpenCode local and remote transports, expand compatibility environment/file values, skip `enabled: false`, and only use OpenCode entries to fill names not supplied by native sources. Project `.mcp.json` SHALL be read from and written to the canonical Git root, or the requested directory when no Git root exists.

#### Scenario: Stdio type is inferred
- **WHEN** an MCP server entry contains `command` but no `type`
- **THEN** it is parsed as a stdio server

#### Scenario: Truly untyped MCP entry is invalid
- **WHEN** an MCP server entry contains neither a valid `type` nor a `command`
- **THEN** it is reported as invalid configuration

#### Scenario: Native MCP entry wins
- **WHEN** native and OpenCode configurations define the same server name
- **THEN** the native entry remains active and the OpenCode entry is ignored

#### Scenario: Malformed OpenCode file is isolated
- **WHEN** a higher-priority OpenCode configuration file is malformed and a later file or native MCP source is valid
- **THEN** Core skips the malformed compatibility file without making the valid sources unavailable

#### Scenario: Nested working directory uses root project file
- **WHEN** MCP is read or written from a subdirectory of a Git repository
- **THEN** Core uses the repository root `.mcp.json`

#### Scenario: A copied Git marker cannot redirect MCP writes
- **WHEN** a checkout points at linked-worktree metadata that does not link back to that checkout's `.git` file
- **THEN** Core does not use the other worktree's main checkout as its MCP write target

#### Scenario: An MCP template reference does not grant environment access
- **WHEN** a native `${VAR}` or normalized OpenCode `{env:VAR}` reference names a variable not explicitly authorized for that effective source and server
- **THEN** Core does not read the value from the process environment, write a resolved value back, or place it in logs

#### Scenario: Failed file expansion preserves the value
- **WHEN** an OpenCode `{file:path}` reference is unreadable or exceeds the size limit
- **THEN** the original placeholder is retained rather than becoming null or unbounded content

#### Scenario: Unsupported remote transport is explicit
- **WHEN** a converted OpenCode MCP entry uses WS or SSE and the runtime connector lacks that transport
- **THEN** the contract and status retain the transport and connection returns Unsupported rather than selecting another connector

### Requirement: Explicit MCP sources and serialization

The system SHALL support Additional `.mcp.json` discovery, isolated launch-time dynamic MCP input, and host-owned managed configuration without making compatibility files writable. Source exclusivity SHALL NOT bypass MCP policy evaluation.

#### Scenario: Managed configuration overrides strict mode
- **WHEN** a managed MCP file exists and strict mode is enabled
- **THEN** the system considers only entries from the managed file (including the case where the file declares no entries)

#### Scenario: Independent project edits retain both configurations
- **WHEN** two writers add distinct servers to the same canonical project file concurrently
- **THEN** the final complete JSON document contains both additions

#### Scenario: Shadowed compatibility removal preserves the native server
- **WHEN** an explicit OpenCode remove selects an entry shadowed by a native entry of the same name
- **THEN** removal returns a conflict and does not disable the native server
