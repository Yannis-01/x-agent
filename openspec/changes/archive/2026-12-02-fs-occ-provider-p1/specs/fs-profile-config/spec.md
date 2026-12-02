## Purpose

Define the top-level `fs` Profile section that configures the file service and its read-record store.

## ADDED Requirements

### Requirement: The fs section is top-level
The Profile SHALL accept a top-level `fs` mapping with `backend`, `cwd`, `max_text_bytes`, `diff_basis_max_bytes`, `max_dir_entries` and `read_state` keys, and SHALL reject the former `core_primitives` key as unknown.

#### Scenario: Valid fs section
- **WHEN** a Profile is parsed from `fs:\n  backend: local\n  cwd: /tmp`
- **THEN** parsing succeeds with backend `local` and cwd `/tmp`

#### Scenario: Former key is rejected
- **WHEN** a Profile is parsed from `core_primitives:\n  fs:\n    backend: local`
- **THEN** parsing fails and the error names `core_primitives` as the offending field

### Requirement: fs settings are validated with field paths
The Profile SHALL reject a relative `fs.cwd` and out-of-range read-record limits, naming the offending field.

#### Scenario: Relative cwd
- **WHEN** `fs.cwd` is `relative/dir`
- **THEN** validation fails and the error names `fs.cwd`

#### Scenario: Read-record limit below the minimum
- **WHEN** `fs.read_state.max_entries` is 8
- **THEN** validation fails and the error names `fs.read_state`
