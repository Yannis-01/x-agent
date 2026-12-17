//! Typed clients for the public CodeAgent API.
mod bug_log;
pub mod crypto;
mod launcher;
mod message;
mod session_model;
pub use session_model::ModelSync;
pub use crypto::{CryptoError, CryptoErrorType, clean, decrypt, encrypt, exists};
pub use message::{
    AssistantMessage, AssistantMessageError, Message, MessageError, UserMessage,
    is_assistant_message, is_user_message,
};
mod connection;
mod openapi_support;
mod resident;
pub use connection::{ConnectError, Connection, ConnectionMode, connect, connect_with};
mod runtime;
pub use resident::{
    ResidentConnection, ResidentError, ResidentOptions, connect_or_start_resident,
    connect_or_start_resident_with_options, ensure_resident_connection, resident_client_options,
};

pub use bug_log::{
    BugLogMetadata, BugLogPhase, BugLogUploadError, BugLogUploadResult, BugLogUploader,
    KnownBugType, has_bug_log_uploader, set_bug_log_uploader, upload_bug_log,
};
pub use launcher::{
    ClientCredentials, ClientOverrides, CodeAgent, EventCallback, KillPayload, KillReason,
    LaunchError, LifecycleEvent, LifecycleEventKind, LogLevel, Logger, ReadyServer, ServerHandle,
    ServerOptions, ServerSnapshot, VersionMismatch, build_kill_payload, bundled_runtime_name,
    check_runtime_version, create_code_agent, create_code_agent_server, create_code_agent_v1,
    kill_early_spawn, register_event_cb, resolve_bundled_runtime, set_logger, start_early_spawn,
    unregister_event_cb,
};
pub use openapi_support::LiteralBool;
pub use runtime::{
    CallArgs, CancellationToken, ClientOptions, CursorEventStream, Data, Directory, ErrorBody,
    ErrorEnvelope, ErrorInterceptor, EventData, EventFrame, EventStream, FetchClient, Fields,
    FieldsResponse, FrameAcknowledgement, InterceptorSet, Interceptors, RequestInterceptor,
    RequestOptions, RequestValidator, ResponseInterceptor, ResponseStyle, ResponseTransformer,
    ResponseValidator, SdkError, SseOptions, SseProgress, Transport, TransportBody, TransportError,
    sdk_api_key, sdk_app_id, set_client_credential_defaults,
};

#[path = "gen/mod.rs"]
#[allow(missing_docs)]
pub mod generated;
pub use generated::{types, v1, v2};

/// Error returned by a generated public API operation.
pub type ApiOpError = SdkError;

/// Creates a client for the current public API (v2).
pub use v2::{
    create_code_agent_client, create_code_agent_client_data, create_code_agent_client_fetch,
};
