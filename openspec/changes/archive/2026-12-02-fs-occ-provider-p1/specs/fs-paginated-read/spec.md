## Purpose

Define paginated text reads over the file service so that large files can be consumed in bounded line windows with explicit truncation and total-size information.

## ADDED Requirements

### Requirement: Line-window reads return exactly the requested lines
The file service SHALL return the closed 1-based line range requested, together with the file version, the effective range and the total line count.

#### Scenario: Window inside the file
- **WHEN** a 100-line file `l1`..`l100` (LF) is read with range 10..20 and a byte limit of 4096
- **THEN** the text equals `"l10\n".."l20\n"` (11 lines), the effective range is 10..20, `truncated` is false and `total_lines` is 100

#### Scenario: Window extends past the end of the file
- **WHEN** the same file is read with range 90..200
- **THEN** the text equals `"l90\n".."l100\n"`, the effective range is 90..100, `truncated` is false and `total_lines` is 100

### Requirement: Byte limit truncates at a line boundary
The file service SHALL stop returning lines once the next whole line would exceed the byte limit, mark the result as truncated and narrow the effective range accordingly.

#### Scenario: Limit fits three lines
- **WHEN** the same file is read with range 10..20 and byte limit 12 (`"l10\nl11\nl12\n"` is 12 bytes)
- **THEN** the text is `"l10\nl11\nl12\n"`, the effective range is 10..12 and `truncated` is true

### Requirement: Invalid windows are rejected
The file service SHALL reject a range whose start is below 1, whose end is smaller than its start, or whose start is beyond the last line.

#### Scenario: Start below one
- **WHEN** the range is 0..5
- **THEN** the call fails with code `NotFound`

#### Scenario: End before start
- **WHEN** the range is 5..2
- **THEN** the call fails with code `NotFound`

#### Scenario: Start past the last line
- **WHEN** a 100-line file is read with range 101..110
- **THEN** the call fails with code `NotFound`

### Requirement: Model-driven window reads record the read range
The file service SHALL record the effective range as the session's read record when the window read is issued on behalf of a session.

#### Scenario: Probe after a window read
- **WHEN** the session calls `read_text_range_for(owner, target, 2..3)` on a 5-line file
- **THEN** `probe_read_state(owner, target)` returns a record whose range is 2..3
