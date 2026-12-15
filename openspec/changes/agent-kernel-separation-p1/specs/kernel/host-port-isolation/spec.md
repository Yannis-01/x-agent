## ADDED Requirements

### Requirement: Framework independent execution

The execution kernel SHALL compile and execute without a product framework, database driver, HTTP stack, product agent context or working directory dependency.

#### Scenario: Independent Rust embedding

- **WHEN** a Rust host supplies the model, tool, run-store and event ports without CodeAgent context or cwd
- **THEN** the kernel executes and emits committed execution facts through those ports

### Requirement: Host owned authorization

The kernel SHALL consume explicit Ready, Denied, WaitingExternal and Aborted preparation results from its tool port and SHALL require a transactional execution permit before executing a tool.

#### Scenario: Pending approval across reconstruction

- **WHEN** preparation returns WaitingExternal and the host subsequently reconstructs the run
- **THEN** the kernel reconnects the same durable approval and does not execute while it remains pending

### Requirement: Product compatibility outside the state machine

The product adapter SHALL preserve existing event and extension protocols while keeping product DTOs outside the execution state machine.

#### Scenario: Existing extension observes a kernel run

- **WHEN** CodeAgent registers a legacy extension and executes through the kernel
- **THEN** the adapter supplies the existing product context and stage notifications without exposing that context to the pure kernel
