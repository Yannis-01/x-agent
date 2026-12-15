# Native Rust embedding

An embedding application passes its `ModelPort`, `ToolPort` and `EventSink` to
`EmbeddedAgent::open(ledger_path, model, tools, events)`. The host opens the
transactional execution ledger and constructs `agent-core-kernel` directly.
It does not create Cordis, AgentContext, session routes or a working directory.

Use the returned kernel through `LoopFactory` and `AgentRuntime` from
`agent-core-spec`. Reopening a ledger preserves fences, consumed grants and
unresolved side effects. The application owns conversation history and must
provide durable event acceptance; an in-memory listener is insufficient for
production acknowledgement.

The shared conformance suite compares this entry point with the plugin host
using identical port scripts and fault fixtures. The production CodeAgent
assembly is separately covered by bootstrap's HTTP/approval/restart tests.
