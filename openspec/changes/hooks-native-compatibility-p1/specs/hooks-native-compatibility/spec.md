## ADDED Requirements

### Requirement: Tool runtime consumes one declarative result per invocation

Hooks SHALL return the rewritten complete input through the native rewrite producer and reuse the decision for that invocation in the native before waterfall.

#### Scenario: A tool call is rewritten and assessed
- **WHEN** a registered PreToolUse hook runs for a tool call
- **THEN** the rewrite result reaches tool preparation and the decision is consumed once by the before stage

#### Scenario: A Hook requests approval or denies a call
- **WHEN** a PreToolUse handler returns ask or deny
- **THEN** the existing tool policy pipeline receives Ask or Deny respectively

### Requirement: Existing business events drive compatibility

Hooks SHALL adapt verified native producer events, translate supported outputs into the consumer's contract, and document missing producer or consumer capabilities by event and owning crate.

#### Scenario: The tool runtime publishes a successful or failed result
- **WHEN** the runtime publishes a terminal result for an entered tool call
- **THEN** Hooks dispatches the corresponding declared post hook and delivers supported effects through the existing port


### Requirement: PermissionRequest may reject native approval

Hooks SHALL translate an explicit declarative deny into the native approval rejection and preserve the downstream approval flow for other results.

#### Scenario: A permission request Hook denies or leaves approval pending
- **WHEN** the tool runtime dispatches a native approval request
- **THEN** an explicit Hook denial rejects it, and other Hook results leave the downstream approval authority in control
