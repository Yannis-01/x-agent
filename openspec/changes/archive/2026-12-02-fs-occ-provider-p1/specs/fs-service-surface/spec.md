## Purpose

Define the externally observable surface of the `codeagent.fs` service around read records and session cleanup, independent of any event listener, and confirm that the sandbox fence covers model-driven mutations.

## ADDED Requirements

### Requirement: Read records are queryable
The file service SHALL report no read record before a model-driven read and a complete-view record with the content fingerprint afterwards.

#### Scenario: No record before a read
- **WHEN** `probe_read_state(owner, target)` is called before any model-driven read
- **THEN** it returns no record

#### Scenario: Complete view after a full read
- **WHEN** the session calls `read_text_for(owner, target)` on a file with content `"hello\n"`
- **THEN** `probe_read_state(owner, target)` returns a record with no range restriction and a content fingerprint equal to the SHA-256 of `"hello\n"`

### Requirement: Freshness needs no event listener
The file service SHALL decide read-before-write internally, without any event listener being registered in the runtime.

#### Scenario: Read then write without listeners
- **WHEN** the runtime has no fs event listener mounted and the session calls `read_text_for` then `write_text_for`
- **THEN** the write succeeds and the file holds the new content

### Requirement: The sandbox fence covers model-driven mutations
Under the sandboxed backend the file service SHALL apply the caller's file access policy to model-driven writes and direct edits.

#### Scenario: Write outside the writable root
- **WHEN** the caller's policy is `workspace_write` with root R and `write_text_for` targets a path outside R
- **THEN** the call fails with code `AccessDenied` and no file is created

#### Scenario: Direct edit outside the writable root
- **WHEN** the caller's policy is `workspace_write` with root R and `direct_edit` targets an existing file outside R
- **THEN** the call fails with code `AccessDenied`
