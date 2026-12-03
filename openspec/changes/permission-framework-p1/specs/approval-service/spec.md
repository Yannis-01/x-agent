## Purpose

提供独立于权限裁决的确认请求插件，统一管理创建、状态、回复、等待、取消与内存回收，并通过可替换业务效果策略支持始终允许。工具等申请方使用公共服务，权限核心不持有审批状态或等待者。

## ADDED Requirements

### Requirement: Independent approval plugin

Approval SHALL be independently mounted with no permission-mode or rule dependency and SHALL use an replaceable in-memory store in this release.

#### Scenario: Independently mounted approval
- **WHEN** approval is mounted without permission
- **THEN** a caller can create and query requests

#### Scenario: New instance after restart
- **WHEN** approval is remounted with a new instance
- **THEN** the fresh in-memory store contains none of the previous requests

### Requirement: Scoped and idempotent creation

Approval SHALL bind each request to its caller scope and operation and SHALL return the same retained request for equivalent creation retries within that scope.

#### Scenario: Request creation
- **WHEN** a caller creates a valid request
- **THEN** it receives an identifier and the current recorded state

#### Scenario: Equivalent creation retry
- **WHEN** the same scope and idempotency key submit the same request
- **THEN** the service returns the same identifier without a second record or creation event

#### Scenario: Conflicting creation retry
- **WHEN** the same scope and key submit a different request
- **THEN** creation reports an idempotency conflict

#### Scenario: Creation retry after handler retirement
- **WHEN** an equivalent retained request is retried after its effect handler retires or creation capacity is exhausted
- **THEN** the service returns the same identifier and its current state without treating the retry as a new request

#### Scenario: Scope isolation
- **WHEN** a caller accesses a request outside its authorized subject, workspace or session scope
- **THEN** the service returns no request data

### Requirement: Reply state machine

Approval SHALL support Once, Always and Reject replies as defined in approval-design.md A8, allow only one terminal request decision, and reject unsupported reply choices.

#### Scenario: Single request approval or rejection
- **WHEN** a valid Pending request receives Once or Reject
- **THEN** its resulting state is Approved or Rejected respectively

#### Scenario: Complete state and command matrix
- **WHEN** any request state receives a reply, cancellation or expiration command
- **THEN** the recorded transition follows the complete state-machine contract and terminal states never reverse

#### Scenario: Equivalent reply retry
- **WHEN** an identical accepted reply command is repeated
- **THEN** the original decision identity is replayed with the latest request view and without a second state change or effect task

#### Scenario: Replay after effect completion
- **WHEN** an accepted Always reply is retried after its business effect has completed
- **THEN** the accepted decision identity stays fixed while the returned view exposes the completed effect rather than the old Pending snapshot

#### Scenario: Conflicting reply command
- **WHEN** a reply command ID is reused with different contents
- **THEN** the service reports an idempotency conflict

#### Scenario: Competing terminal commands
- **WHEN** distinct reply and cancellation or expiration commands compete
- **THEN** at most one first terminal transition is applied and the actual recorded outcome is returned

### Requirement: Reliable result observation

Approval SHALL expose consistent recorded state to queries and asynchronous observers independently of external event delivery.

#### Scenario: Reply after waiting starts
- **WHEN** a request completes with an active waiter
- **THEN** the waiter receives an outcome consistent with the record

#### Scenario: Reply before waiting starts
- **WHEN** waiting begins after both decision and any requested effect have completed
- **THEN** the recorded outcome is returned immediately

#### Scenario: Multiple waiters
- **WHEN** one of several waiting futures is dropped
- **THEN** the request remains unchanged and other waiters can complete

#### Scenario: External event delivery fails
- **WHEN** external event notification fails after a state commit
- **THEN** queries and local waiters still observe the committed result

### Requirement: Bounded request lifecycle

Approval SHALL enforce configured capacity limits, expire Pending requests at their deadline, support explicit cancellation and reclaim retained terminal records.

#### Scenario: Deadline reached
- **WHEN** current monotonic time is equal to or later than a Pending request's deadline
- **THEN** queries, new replies, cancellation and waiting consistently observe Expired and cannot produce another terminal decision

#### Scenario: Request cancellation
- **WHEN** a caller cancels a Pending request
- **THEN** queries and waiters observe Cancelled

#### Scenario: Capacity boundary
- **WHEN** a create, wait or list operation exceeds its configured limit
- **THEN** the operation reports a bounded-resource error without cancelling unrelated requests

#### Scenario: Terminal retention ends
- **WHEN** a completed record with no active effect task exceeds its retention window
- **THEN** new queries report not found while previously admitted observers do not hang

#### Scenario: Plugin retirement
- **WHEN** Cordis invokes approval's business closing callback with Pending requests
- **THEN** those requests become Cancelled and their observers receive that business outcome

### Requirement: Pluggable Always authorization

Approval SHALL offer Always only for a bound validated business plan, support dynamically registered effect handlers and keep rule or mode mutation outside the generic approval core.

#### Scenario: Always is not offered
- **WHEN** a request has no valid Always plan but receives an Always reply
- **THEN** the reply is rejected and the request remains Pending

#### Scenario: New effect handler
- **WHEN** a committed effect handler is registered and a new request references a validated plan for it
- **THEN** Always can be offered without changing the approval state machine

#### Scenario: Handler plan compatibility
- **WHEN** the current handler supports or rejects a previously frozen plan schema
- **THEN** the supported plan retains its original parameters and scope, while an unsupported plan is reported as not applied without reinterpretation

### Requirement: Accurate Always outcomes

Approval SHALL record the single-request decision separately from the long-term effect and SHALL report whether Always was applied, was not applied or has an unknown outcome.

#### Scenario: Effect applied
- **WHEN** the bound handler confirms a committed effect
- **THEN** the request is Approved with effective reply Always

#### Scenario: Effect not applied
- **WHEN** the handler confirms no effect was applied or is unavailable before starting
- **THEN** the current request remains Approved with effective reply Once and an explicit downgrade

#### Scenario: Effect outcome unknown
- **WHEN** the handler cannot determine whether the effect committed
- **THEN** the request records OutcomeUnknown without falsely claiming successful Always or a clean downgrade

#### Scenario: Reply caller disconnects
- **WHEN** the caller stops waiting after an Always command and its effect job have been accepted
- **THEN** the recorded effect remains available for Cordis-managed processing and retry does not create another effect record

#### Scenario: Effect still pending
- **WHEN** the tool waits for an Approved request whose Always effect is Pending
- **THEN** waiting continues until the effect reports a completed outcome or the call is cancelled

#### Scenario: Effect processing deadline
- **WHEN** a queued or running effect reaches its processing deadline
- **THEN** an unclaimed job cannot later execute and a running job reports completion only after its local work has actually ended

### Requirement: Idempotent business grant adapters

The supplied rule-grant and session-mode-grant adapters SHALL apply only their bound plans and SHALL respect business version conflicts.

#### Scenario: Rule grant retry
- **WHEN** the same rule grant effect ID and payload are applied again
- **THEN** the original transaction receipt is replayed without duplicate grants or restoring rules the user removed afterward

#### Scenario: Mode selection changed
- **WHEN** a mode grant's expected session revision no longer matches
- **THEN** the handler reports NotApplied without overwriting the user's newer selection
