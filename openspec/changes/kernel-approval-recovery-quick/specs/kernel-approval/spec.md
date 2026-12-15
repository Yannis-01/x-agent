## ADDED Requirements

### Requirement: Noninteractive preparation
The runtime SHALL freeze effective arguments and return a permission verdict without asking the user or executing the tool.

#### Scenario: Legacy permission Ask
- **WHEN** preparation determines that a tool requires user approval
- **THEN** prepare returns a frozen token without interaction, and the legacy execution path asks exactly once before executing

### Requirement: Durable kernel approval gate
The kernel SHALL persist pending approval and park the run before issuing an execution permit for an Ask verdict.

#### Scenario: Approval remains unanswered
- **WHEN** the user has not answered
- **THEN** the durable history contains ApprovalPending or WaitingExternal and contains no ExecutionPermitted for the call

### Requirement: Public approval recovery
Public permission routes SHALL list and answer durable kernel approvals using the original approval identity after restart.

#### Scenario: Restart with a pending approval
- **WHEN** a service restarts while an approval is pending
- **THEN** the public list retains its ID, session and tool, and an answer is durably recorded without blindly re-executing a lost prepared token

#### Scenario: Answer cannot be reversed
- **WHEN** a second answer contradicts a committed terminal answer
- **THEN** the reply is rejected and no additional tool execution occurs
