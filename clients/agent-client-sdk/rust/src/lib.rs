//! Typed clients for the public CodeAgent API.
mod bug_log;
pub mod crypto;
mod launcher;
mod openapi_support;
mod runtime;

pub use bug_log::{
    BugLogMetadata, BugLogPhase, BugLogUploadError, BugLogUploadResult, BugLogUploader,
    set_bug_log_uploader, upload_bug_log,
};
pub use launcher::{
    ClientCredentials, ClientOverrides, CodeAgent, EventCallback, KillPayload, LaunchError,
    LifecycleEvent, LifecycleEventKind, LogLevel, Logger, ReadyServer, ServerHandle, ServerOptions,
    ServerSnapshot, create_code_agent, create_code_agent_server, kill_early_spawn,
    register_event_cb, set_logger, start_early_spawn, unregister_event_cb,
};
pub use openapi_support::LiteralBool;
pub use runtime::{
    CancellationToken, ClientOptions, Data, Directory, ErrorBody, ErrorEnvelope, EventData,
    EventStream, FetchClient, Fields, FieldsResponse, ResponseStyle, SdkError, SseOptions,
    Transport, TransportBody, TransportError, set_client_credential_defaults,
};

#[path = "gen/mod.rs"]
pub mod generated;
pub use generated::{types, v1, v2};

/// Error returned by a generated public API operation.
pub type ApiOpError = SdkError;

/// Creates a client for the current public API (v2).
pub use v2::{
    create_code_agent_client, create_code_agent_client_data, create_code_agent_client_fetch,
};
