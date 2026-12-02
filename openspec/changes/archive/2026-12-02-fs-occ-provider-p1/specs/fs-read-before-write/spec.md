## Purpose

Define the read-before-write contract for model-driven file mutations: a write issued on behalf of a session must be based on content that session actually read and that has not changed since, with partial reads, session end and third-party writers handled deterministically.

## ADDED Requirements

### Requirement: Model-driven writes require a prior read
The file service SHALL reject a model-driven write (`write_text_for`) to an existing file when the owning session has no recorded read of that file, and SHALL allow it when the session has read the file and the file is unchanged.

#### Scenario: Existing file was never read
- **WHEN** `write_text_for(owner, target, "new", None)` is called for an existing file whose content is `"old"` and the session has no read record
- **THEN** the call fails with code `NotObserved` and the file content remains `"old"`

#### Scenario: Target does not exist
- **WHEN** `write_text_for(owner, target, "new", None)` is called for a path that does not exist
- **THEN** the file is created with content `"new"` and the outcome operation is `Create`

#### Scenario: File was read and is unchanged
- **WHEN** the session calls `read_text_for(owner, target)` and then `write_text_for(owner, target, "new", None)` on the same unchanged file
- **THEN** the write succeeds, the outcome operation is `Update`, and the file content is `"new"`

### Requirement: Writes based on stale reads are rejected
The file service SHALL reject a model-driven write when the file's current version differs from the version recorded by the session's latest read, and SHALL treat a successful model-driven write as a fresh read of the written content.

#### Scenario: File changed externally after the read
- **WHEN** the session reads the file, an external writer replaces its content, and the session calls `write_text_for`
- **THEN** the call fails with code `StaleVersion` and the externally written content is preserved

#### Scenario: Consecutive writes without a new read
- **WHEN** the session reads the file, calls `write_text_for` successfully, and calls `write_text_for` again without reading
- **THEN** the second write succeeds and the file holds the second content

### Requirement: Partial reads only permit edits inside the read range
The file service SHALL reject a model-driven write based on a partial read unless the caller declares the touched line range and that range lies inside the read range.

#### Scenario: Partial read without a touched range
- **WHEN** the session reads lines 2..3 of a 5-line file and calls `write_text_for(owner, target, content, None)`
- **THEN** the call fails with code `NotObserved`

#### Scenario: Touched range inside the read range
- **WHEN** the session reads lines 2..3 and calls `write_text_for(owner, target, content, Some(2..3))`
- **THEN** the write succeeds

#### Scenario: Touched range outside the read range
- **WHEN** the session reads lines 2..3 and calls `write_text_for(owner, target, content, Some(2..4))`
- **THEN** the call fails with code `NotObserved`

### Requirement: Ending a session drops its read records
The file service SHALL forget every read record of a session when `end_session` is called for it, and SHALL leave other sessions' records untouched.

#### Scenario: Write after the session ended
- **WHEN** the session reads a file, `end_session(owner.session_id)` is called, and `write_text_for` is called again
- **THEN** the call fails with code `NotObserved`

#### Scenario: Other sessions keep their records
- **WHEN** sessions A and B read the same file and `end_session` is called for A
- **THEN** B's `write_text_for` succeeds

### Requirement: Third-party edits invalidate read records
The file service SHALL offer a trusted literal edit (`direct_edit`) that needs no read record, performs an exact single-match replacement preserving line endings outside the match, and SHALL cause later model-driven writes based on earlier reads to fail as stale.

#### Scenario: Direct edit after a session read
- **WHEN** the session reads the file, `direct_edit(target, edit)` replaces `"old"` with `"new"`, and the session calls `write_text_for`
- **THEN** the call fails with code `StaleVersion`

#### Scenario: Direct edit match failures leave the file untouched
- **WHEN** `direct_edit` is called with an `old_string` that does not occur, or occurs more than once without `replace_all`
- **THEN** the call fails with `EditNotFound` or `AmbiguousEdit` respectively and the file content is unchanged

#### Scenario: Direct edit preserves line endings outside the match
- **WHEN** the file content is `"a\r\nb\r\nc\n"` and `direct_edit` replaces `"b"` with `"B"`
- **THEN** the file content is `"a\r\nB\r\nc\n"`

### Requirement: Trusted writes are not subject to read records
The file service SHALL allow trusted callers to write without any read record and SHALL not record a read when a trusted read is used.

#### Scenario: Unconditional trusted write
- **WHEN** `write_text(target, "new", Unconditional)` is called without any prior read
- **THEN** the write succeeds

#### Scenario: Trusted read records nothing
- **WHEN** the session calls `read_text(target)` and then `write_text_for(owner, target, "new", None)`
- **THEN** the write fails with code `NotObserved`
