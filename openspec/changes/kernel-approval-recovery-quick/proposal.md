## Why

!454 currently waits for user approval during tool preparation. This breaks the noninteractive preparation contract and prevents the kernel from recording pending approvals before a crash. Public replies also do not reach the durable kernel ledger.

## What Changes

- Keep Before permission evaluation in preparation; defer interaction to the legacy execution path or durable kernel approval domain.
- Bind verdicts to opaque preparation tokens and scope current execution ownership to each assembly.
- Persist approval presentation and expose pending/reply recovery through the existing permission HTTP routes.
- Resume the owning kernel Run after recording an answer. Retain the existing no-reexecution rule when a prepared token was lost across a crash.
- Verify policy, tool runtime, production HTTP/SSE and repository gates; push only the source branch of !454.

## Capabilities

### New Capabilities
- `kernel-approval`: durable pre-gate approval and public reply routing.

### Modified Capabilities

## Impact

Tool runtime, authorization policy, permission HTTP assembly and bootstrap. SQLite adds an optional presentation side table; existing records remain readable. No external contract or master update.
