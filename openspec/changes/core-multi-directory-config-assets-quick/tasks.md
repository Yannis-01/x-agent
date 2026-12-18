## 1. Shared compatibility foundation

- [x] 1.1 Add shared tool-name normalization, bracket-aware tool-list parsing, JSONC parsing, path discovery, and transport/color/placeholder helpers to `extension-assets`.
- [x] 1.2 Add unit coverage for the mappings, Windows-safe path comparisons, JSONC, and deterministic upward discovery.
- [x] 1.3 Extend frontmatter parsing with the documented problematic-scalar retry without changing native field semantics.

## 2. Skills and commands

- [ ] 2.1 Add read-only Claude and agents filesystem providers with recursive command scanning and SKILL.md-only skill scanning.
- [ ] 2.2 Add OpenCode directory and inline JSON discovery with explicit command/skill conversion and placeholder index conversion.
- [ ] 2.3 Register compatibility providers behind the three settings and add precedence/de-duplication tests.

## 3. Agents

- [ ] 3.1 Allow compatible agent names and add Claude/agents recursive providers.
- [ ] 3.2 Convert OpenCode agent frontmatter and inline JSON agents, including tools, permission, effort, color, and prompt file references.
- [ ] 3.3 Register agent compatibility providers and enforce read-only CRUD behavior.

## 4. MCP and integration

- [ ] 4.1 Add Claude type inference and OpenCode JSON/JSONC MCP transport/value conversion.
- [ ] 4.2 Enforce MCP source precedence and enabled/remove semantics.
- [ ] 4.3 Add end-to-end fixtures covering all compatibility directories and run repository boundary/layout checks.

