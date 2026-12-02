mod native;
pub use native::*;

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(transform = event_union)]
#[serde(untagged)]
pub enum Event {
    EventSessionCreated(crate::events::session::EventSessionCreated),
    EventSessionUpdated(crate::events::session::EventSessionUpdated),
    EventSessionDeleted(crate::events::session::EventSessionDeleted),
    EventSessionError(crate::events::session::EventSessionError),
    EventSessionStatus(crate::events::session::EventSessionStatus),
    EventSessionIdle(crate::events::session::EventSessionIdle),
    EventSessionCompacted(crate::events::session::EventSessionCompacted),
    EventSessionStateChanged(crate::events::session::EventSessionStateChanged),
    EventSessionHookOutput(crate::events::session::EventSessionHookOutput),
    EventSessionHookExecution(crate::events::session::EventSessionHookExecution),
    EventSessionCompleted(crate::events::session::EventSessionCompleted),
    EventSessionReverted(crate::events::session::EventSessionReverted),
    EventSessionAbortedSilent(crate::events::session::EventSessionAbortedSilent),
    EventQueuedCommandConsumed(crate::events::session::EventQueuedCommandConsumed),
    EventQueuedCommandSnapshot(crate::events::session::EventQueuedCommandSnapshot),
    EventStreamingFallback(crate::events::streaming::EventStreamingFallback),
    EventSessionNextCompactionStarted(crate::events::session::EventSessionNextCompactionStarted),
    EventSessionNextCompactionDelta(crate::events::session::EventSessionNextCompactionDelta),
    EventSessionNextCompactionEnded(crate::events::session::EventSessionNextCompactionEnded),
    EventSessionNextToolInputStarted(crate::events::session::EventSessionNextToolInputStarted),
    EventSessionNextToolInputDelta(crate::events::session::EventSessionNextToolInputDelta),
    EventSessionNextToolInputEnded(crate::events::session::EventSessionNextToolInputEnded),
    EventSessionNextToolProgress(crate::events::session::EventSessionNextToolProgress),
    EventMessageUpdated(crate::events::message::EventMessageUpdated),
    EventMessageCreated(crate::events::message::EventMessageCreated),
    EventMessageRemoved(crate::events::message::EventMessageRemoved),
    EventMessagePartUpdated(crate::events::message::EventMessagePartUpdated),
    EventMessagePartDelta(crate::events::message::EventMessagePartDelta),
    EventBackgroundToolTaskStarted(
        crate::events::background_tool_result::EventBackgroundToolTaskStarted,
    ),
    EventBackgroundToolResult(crate::events::background_tool_result::EventBackgroundToolResult),
    EventBackgroundToolTaskTerminated(
        crate::events::background_tool_result::EventBackgroundToolTaskTerminated,
    ),
    EventPermissionAsked(crate::events::permission::EventPermissionAsked),
    EventPermissionReplied(crate::events::permission::EventPermissionReplied),
    EventPermissionModeChanged(crate::events::permission::EventPermissionModeChanged),
    EventPermissionRulesUpdated(crate::events::permission::EventPermissionRulesUpdated),
    EventPermissionTimeout(crate::events::permission::EventPermissionTimeout),
    EventPermissionRequested(crate::events::permission::EventPermissionRequested),
    EventQuestionAsked(crate::events::question::EventQuestionAsked),
    EventQuestionReplied(crate::events::question::EventQuestionReplied),
    EventQuestionRejected(crate::events::question::EventQuestionRejected),
    EventCommandExecuted(crate::events::command::EventCommandExecuted),
    EventTaskStarted(crate::events::task::EventTaskStarted),
    EventTaskProgress(crate::events::task::EventTaskProgress),
    EventTaskNotification(crate::events::task::EventTaskNotification),
    EventTaskSubagentIdle(crate::events::task::EventTaskSubagentIdle),
    EventTeamMemberModeChanged(crate::events::team::EventTeamMemberModeChanged),
    EventTeamSandboxPermissionRequest(crate::events::team::EventTeamSandboxPermissionRequest),
    EventTeamSandboxPermissionResponse(crate::events::team::EventTeamSandboxPermissionResponse),
    EventTeamPermissionRequest(crate::events::team::EventTeamPermissionRequest),
    EventTeamPermissionResponse(crate::events::team::EventTeamPermissionResponse),
    EventTeamPlanApprovalRequest(crate::events::team::EventTeamPlanApprovalRequest),
    EventTeamPlanApprovalResponse(crate::events::team::EventTeamPlanApprovalResponse),
    EventTeamMemberStatusChanged(crate::events::team::EventTeamMemberStatusChanged),
    EventTeamMemberTerminated(crate::events::team::EventTeamMemberTerminated),
    EventTeamDeleted(crate::events::team::EventTeamDeleted),
    EventTeamInboxMessage(crate::events::team::EventTeamInboxMessage),
    EventTeamPermissionUpdate(crate::events::team::EventTeamPermissionUpdate),
    EventTeamModeSetRequest(crate::events::team::EventTeamModeSetRequest),
    EventFileEdited(crate::events::file::EventFileEdited),
    EventFileWatcherUpdated(crate::events::file::EventFileWatcherUpdated),
    EventFileHistoryUpdated(crate::events::file_history::EventFileHistoryUpdated),
    EventMcpToolsChanged(crate::events::mcp::EventMcpToolsChanged),
    EventMcpConfigChanged(crate::events::mcp::EventMcpConfigChanged),
    EventMcpStatus(crate::events::mcp::EventMcpStatus),
    EventMcpSessionUpdate(crate::events::mcp::EventMcpSessionUpdate),
    EventMcpSessionReload(crate::events::mcp::EventMcpSessionReload),
    EventMcpElicitationRequest(crate::events::mcp::EventMcpElicitationRequest),
    EventMcpElicitationComplete(crate::events::mcp::EventMcpElicitationComplete),
    EventPluginAdded(crate::events::plugin::EventPluginAdded),
    EventPluginListChanged(crate::events::plugin::EventPluginListChanged),
    EventInstallationUpdated(crate::events::installation::EventInstallationUpdated),
    EventServerConnected(crate::events::server::EventServerConnected),
    EventServerHeartbeat(crate::events::server::EventServerHeartbeat),
    EventServerInstanceDisposed(crate::events::server::EventServerInstanceDisposed),
    EventServerReloaded(crate::events::server::EventServerReloaded),
    EventComponentStatusUpdated(crate::events::component::EventComponentStatusUpdated),
    EventModelChanged(crate::events::model::EventModelChanged),
    EventTodoUpdated(crate::events::todo::EventTodoUpdated),
    EventCompactBoundary(crate::events::compact_boundary::EventCompactBoundary),
    EventLoopDetected(crate::events::field_loop::EventLoopDetected),
    EventLspUpdated(crate::events::lsp::EventLspUpdated),
    EventProvidersRefreshed(crate::events::providers::EventProvidersRefreshed),
    EventVcsBranchUpdated(crate::events::vcs::EventVcsBranchUpdated),
    EventAccountAdded(crate::events::account::EventAccountAdded),
    EventAccountRemoved(crate::events::account::EventAccountRemoved),
    EventAccountSwitched(crate::events::account::EventAccountSwitched),
    EventCatalogModelUpdated(crate::events::catalog::EventCatalogModelUpdated),
    EventCronTaskFired(crate::events::cron::EventCronTaskFired),
    EventGlobalConfigUpdated(crate::events::global::EventGlobalConfigUpdated),
    EventVerboseChanged(crate::events::verbose::EventVerboseChanged),
    EventThinkingChanged(crate::events::thinking::EventThinkingChanged),
    EventDreamStarted(crate::events::dream::EventDreamStarted),
    EventDreamProgress(crate::events::dream::EventDreamProgress),
    EventDreamCompleted(crate::events::dream::EventDreamCompleted),
    EventDreamFailed(crate::events::dream::EventDreamFailed),
    EventDreamAborted(crate::events::dream::EventDreamAborted),
    EventSdkMessage(crate::events::sdk::EventSdkMessage),
    EventWorkingDirectoriesUpdated(
        crate::events::working_directories::EventWorkingDirectoriesUpdated,
    ),
    EventQueueStatusChanged(crate::events::queue::EventQueueStatusChanged),
    EventReviewProgressWorkerStarted(crate::events::review::EventReviewProgressWorkerStarted),
    EventReviewProgressWorkerActivity(crate::events::review::EventReviewProgressWorkerActivity),
    EventReviewProgressWorkerFinished(crate::events::review::EventReviewProgressWorkerFinished),
    EventReviewProgressWorkerFailed(crate::events::review::EventReviewProgressWorkerFailed),
    EventReviewProgressMergeStarted(crate::events::review::EventReviewProgressMergeStarted),
    EventReviewProgressMergeFinished(crate::events::review::EventReviewProgressMergeFinished),
    EventReviewProgressReviewDirectComplete(
        crate::events::review::EventReviewProgressReviewDirectComplete,
    ),
    EventReviewProgressReviewCompleted(crate::events::review::EventReviewProgressReviewCompleted),
    EventReviewProgressReviewFailed(crate::events::review::EventReviewProgressReviewFailed),
    EventReviewProgressReviewCancelled(crate::events::review::EventReviewProgressReviewCancelled),
    EventTuiPromptInjectRequest(crate::events::tui::EventTuiPromptInjectRequest),
    EventTuiPromptAppendRequest(crate::events::tui::EventTuiPromptAppendRequest),
}

#[doc = "GET /event (`event.subscribe`). 200 text/event-stream. Server-sent event stream for the instance"]
pub type EventSubscribeEvent200TextEventStream = crate::events::event::Event;

// The published v1 and v2 unions list the idle event twice. Keep one wire
// variant so deserialization and exhaustive Rust matches stay unambiguous.
fn event_union(schema: &mut schemars::Schema) {
    crate::openapi_support::exclusive_union(schema);
    if let Some(branches) = schema
        .get_mut("oneOf")
        .and_then(serde_json::Value::as_array_mut)
        && let Some(index) = branches
            .iter()
            .position(|branch| branch["$ref"] == "#/components/schemas/EventTaskSubagentIdle")
    {
        branches.insert(index + 1, branches[index].clone());
    }
}
