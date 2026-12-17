# Agent execution state machine

Hosts must inject four ports from `agent-core-spec`: `ModelPort`, `ToolPort`,
`RunStore`, and `EventSink`. The state machine has no framework, database,
transport, product context or working-directory dependency.

Tool preparation freezes a descriptor without asking a human or executing a
tool. The descriptor commits before host authorization writes a grant mirror.
Pending authorization commits approval/waiting facts and parks the driver.
Recovery reconnects the same approval, records its settled answer, and rebuilds
the live preparation token before a permit can cross the transactional gate.
Changed descriptors fail closed. Crossed calls use trustworthy receipt queries;
unknown effects are reconciled rather than automatically replayed.

The event port receives committed facts; hosts own public projections and
delivery acknowledgements. Optional hooks receive execution snapshots and may
change future input or request a stop. Legacy product payloads are adapted by
the CodeAgent plugin outside this library.

`run-store-sqlite` supplies an independent execution ledger adapter.
`agent-core-embedded` assembles a native Rust host. CodeAgent's existing
`agent_kernel` plugin assembles the same state machine with its service lifecycle.

The current protocol retains legacy admission and serialized record shapes.
The full target v1 protocol migration remains separate from this physical
boundary extraction; this crate does not claim that migration is complete.
