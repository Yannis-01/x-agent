## 1. 生命周期事件转发

文件: `crates/core/bootstrap/tests/integration/server_lifecycle.rs`（依据 `specs/server-reload-forwarding/spec.md`、`specs/instance-dispose-forwarding/spec.md`）、`crates/core/contracts/core-runtime-services/src/server_lifecycle.rs`（依据 `specs/server-lifecycle-events/spec.md`）、`crates/core/contracts/core-runtime-services/src/lib.rs`、`crates/core/bootstrap/src/server_lifecycle.rs`（依据 `reload-cac.ts::handleReloadRoute`、`instance-cac.ts::handleInstanceDisposeRoute`、`instanceDisposeRuntime-cac.ts::createInstanceDisposeRuntime`）、`crates/core/bootstrap/src/models.rs`、`crates/core/bootstrap/src/service/startup.rs`、`crates/core/bootstrap/src/lib.rs`、`apps/server/tests/integration/rust_sdk.rs`、`crates/core/plugins/session-controller/src/instance_dispose.rs`（依据 `instanceDisposeRuntime-cac.ts::createInstanceDisposeRuntime`）、`crates/core/bootstrap/src/service/public_events.rs`（依据 `specs/server-reload-forwarding/spec.md`、`specs/instance-dispose-forwarding/spec.md`）、`docs/server-reload-and-instance-dispose.md`

- [x] 1.1 Write tests for reload forwarding — anchor: crates/core/bootstrap/tests/integration/server_lifecycle.rs
- [x] 1.2 Write tests for dispose forwarding — anchor: crates/core/bootstrap/tests/integration/server_lifecycle.rs
- [x] 1.3 Implement lifecycle event contracts — anchor: crates/core/contracts/core-runtime-services/src/server_lifecycle.rs::ReloadRequested
- [x] 1.4 Implement reload forwarding handler — anchor: crates/core/bootstrap/src/server_lifecycle.rs::reload ← D:\workspace\CodeAgent\packages\codeagent\src\server\httpapi-cac\routes\handlers\reload-cac.ts::handleReloadRoute
- [x] 1.5 Implement dispose forwarding handler — anchor: crates/core/bootstrap/src/server_lifecycle.rs::dispose ← D:\workspace\CodeAgent\packages\codeagent\src\server\httpapi-cac\routes\handlers\instance-cac.ts::handleInstanceDisposeRoute
- [x] 1.6 Bind lifecycle context and instance reload lock — anchor: crates/core/bootstrap/src/models.rs::ServerState::bind_lifecycle_context
- [x] 1.7 Register v1/v2 lifecycle routes — anchor: crates/core/bootstrap/src/lib.rs::router_with_transport
- [x] 1.8 Remove fixed dispose fixture route — anchor: apps/server/tests/integration/rust_sdk.rs::FixturePlugin::apply
- [x] 1.9 Use Core ErrorResponse for handler error bodies — anchor: crates/core/bootstrap/src/server_lifecycle.rs::error ← D:\workspace\CodeAgent\packages\codeagent\src\server\httpapi-cac\errors-cac.ts::ApiError
- [x] 1.10 Write tests for callback-error aggregation, null types, unbound context and blank workspace — anchor: crates/core/bootstrap/tests/integration/server_lifecycle.rs
- [x] 1.11 Verify the disposed event is global-only on the refactored SSE bus — anchor: crates/core/bootstrap/tests/integration/server_lifecycle.rs::dispose_event_is_not_delivered_to_instance_streams
- [x] 1.13 Implement the session-side dispose subscriber — anchor: crates/core/plugins/session-controller/src/instance_dispose.rs::dispose
- [x] 1.14 Publish server.reloaded after a non-failing reload — anchor: crates/core/bootstrap/src/server_lifecycle.rs::reload
