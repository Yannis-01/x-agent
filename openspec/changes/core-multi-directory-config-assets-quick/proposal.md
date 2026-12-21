## Why

Core already has native `.cac` asset catalogs, but users migrating from OpenCode, Claude Code, and the shared `.agents` convention cannot discover their existing skills, commands, agents, or MCP entries. The compatibility contract is documented and the catalog/provider seams already exist, so this change makes the behavior usable without changing native `.cac` precedence.

## What Changes

- Add opt-in `opencodeCompat`, `claudeCompat`, and `agentsCompat` settings, all disabled by default.
- Add shared compatibility utilities for upward project discovery, JSONC, tool-name normalization, argument placeholders, and OpenCode transport/type mappings.
- Load read-only skills, commands, and agents from the enabled compatibility directories with the documented precedence and de-duplication rules.
- Convert OpenCode frontmatter and inline JSON command/agent/MCP definitions to Core representations.
- Accept Claude-style stdio MCP entries without an explicit `type`, and map OpenCode `local`/`remote` entries to Core transports.
- Add regression coverage for discovery, precedence, conversions, and read-only behavior.

## Capabilities

### New Capabilities

- `multi-directory-config-assets`: discover and adapt skills, commands, agents, and MCP assets from enabled compatibility directories.

### Modified Capabilities

-

## Impact

Affected crates are `codeagent-extension-assets`, `skill-management`, `command-management`, `subagent-management`, `mcp`, and the configuration schema. The change adds no external Git dependency and keeps compatibility assets read-only and lowest priority behind native Core sources.
