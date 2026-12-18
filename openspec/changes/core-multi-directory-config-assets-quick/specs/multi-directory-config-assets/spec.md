## ADDED Requirements

### Requirement: Compatibility sources are opt-in and read-only

The system SHALL expose `opencodeCompat`, `claudeCompat`, and `agentsCompat` settings that default to false, and SHALL not scan the corresponding directories while a setting is false. Assets found through those sources SHALL not be editable or removable through Core catalog APIs.

#### Scenario: Disabled source is not scanned
- **WHEN** `claudeCompat` is absent or false
- **THEN** `.claude/skills`, `.claude/commands`, and `.claude/agents` are not read

#### Scenario: Compatibility asset cannot be edited
- **WHEN** a caller requests update or removal of an asset whose scope is `Compat`
- **THEN** the catalog returns its existing unsupported/read-only error and leaves the file unchanged

### Requirement: Project compatibility directories are discovered deterministically

The system SHALL walk from the requested working directory toward its effective Git boundary, stop before the home directory, support OpenCode plural and singular child-directory aliases in plural-first order, and de-duplicate the same real path.

#### Scenario: Nearest project source wins
- **WHEN** two ancestor compatibility directories define the same asset name
- **THEN** the directory nearest the working directory is considered first

#### Scenario: OpenCode singular alias is supported
- **WHEN** an OpenCode project contains `.opencode/skill/example.md` but no `skills` directory
- **THEN** the file is discovered as an OpenCode skill

### Requirement: Tools and formats are converted explicitly

The system SHALL map documented OpenCode and legacy tool names to Core names, compare non-MCP names case-insensitively as a fallback, preserve exact matching for names containing `__`, parse JSONC, and convert OpenCode command/agent/MCP fields according to the compatibility mapping.

#### Scenario: OpenCode tool object is converted
- **WHEN** an OpenCode agent declares `tools: {bash: true, write: false}`
- **THEN** Core receives `Bash` in the allowed tools and `Write` in the disallowed tools

#### Scenario: MCP compound names remain exact
- **WHEN** a policy compares `mcp__Docs__search` with `mcp__docs__search`
- **THEN** the case-insensitive fallback is not applied

#### Scenario: JSONC configuration is accepted
- **WHEN** `opencode.jsonc` contains comments around a valid JSON object
- **THEN** the `agent`, `command`, and `mcp` records are parsed without the comments

### Requirement: MCP compatibility preserves native precedence

The system SHALL infer `stdio` for Claude-style entries with a command and no type, map OpenCode `local` and `remote` transports to Core transports, expand documented environment/file values, skip `enabled: false`, and only use OpenCode entries to fill names not already supplied by native sources.

#### Scenario: Claude stdio type is inferred
- **WHEN** an MCP server entry contains `command` but no `type`
- **THEN** it is parsed as a stdio server

#### Scenario: Native MCP entry wins
- **WHEN** native and OpenCode configurations define the same server name
- **THEN** the native entry remains active and the OpenCode entry is ignored
