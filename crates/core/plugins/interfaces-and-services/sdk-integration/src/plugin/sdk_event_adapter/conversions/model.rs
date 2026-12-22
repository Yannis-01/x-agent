//! 将公开模型事实转换为 SDK 契约。会话标识只信任已绑定的外层。
use super::{AdaptedEvent, EventAdapter};
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopError, LoopErrorReason};
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::model::{
    EventModelCatalogEmptyProperties, EventModelPermissionLostProperties,
    EventModelPermissionRestoredProperties,
};
use core_wire::events::{
    catalog::EventCatalogModelUpdatedProperties,
    providers::EventProvidersRefreshedProperties,
    session::{
        ConnectionError, ConnectionErrorData, ConnectionErrorName, EventSessionErrorProperties,
        EventSessionErrorPropertiesError, EventSessionErrorPropertiesResult, UnknownError,
        UnknownErrorData, UnknownErrorName,
    },
    streaming::EventStreamingFallbackProperties,
};

use sdk_integration_contracts::services::sse_output::SseOutputError;

pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("cac-llm/public.catalog.updated", catalog_updated),
    (
        "cac-llm/public.catalog.model_updated",
        catalog_model_updated,
    ),
    (
        "cac-llm/public.session.model_permission_lost",
        permission_lost,
    ),
    (
        "cac-llm/public.session.model_permission_restored",
        permission_restored,
    ),
    ("cac-llm/public.catalog.empty", catalog_empty),
    (
        "cac-llm/public.retry.streaming_fallback",
        streaming_fallback,
    ),
    ("cac-llm/public.session.retry_scheduled", session_retry),
    ("cac-llm/public.session.model_result_ready", sdk_message),
    // 迁移前已落账的模型记录。
    ("cac-llm/catalog.updated", catalog_updated),
    ("cac-llm/catalog.model_updated", catalog_model_updated),
    ("model.permission.lost", permission_lost),
    ("model.permission.restored", permission_restored),
    ("model.catalog.empty", catalog_empty),
    ("streaming.fallback", streaming_fallback),
    ("sdk.message", sdk_message),
];

type Converted = Result<Option<AdaptedEvent>, SseOutputError>;

fn session(event: &PublicEventEnvelope) -> Result<String, SseOutputError> {
    event
        .session_id
        .clone()
        .ok_or(SseOutputError::InvalidEnvelope)
}

fn field<T: serde::de::DeserializeOwned>(
    event: &PublicEventEnvelope,
    key: &str,
) -> Result<T, SseOutputError> {
    T::deserialize(&event.properties[key]).map_err(|_| SseOutputError::ConversionFailed)
}

pub(super) fn catalog_updated(_: &PublicEventEnvelope) -> Converted {
    AdaptedEvent::new(EventProvidersRefreshedProperties {
        providers: None,
        default: None,
    })
    .map(Some)
}

pub(super) fn catalog_model_updated(event: &PublicEventEnvelope) -> Converted {
    use std::collections::BTreeMap;

    let revision: u64 = field(event, "revision")?;
    // SDK 用 number 表示版本。不能把不同版本舍入成同一个值。
    if revision > (1_u64 << 53) - 1 {
        return Err(SseOutputError::ConversionFailed);
    }
    let mut model = BTreeMap::from([
        ("id".into(), field::<String>(event, "model_id")?.into()),
        (
            "providerID".into(),
            field::<String>(event, "provider_id")?.into(),
        ),
        ("enabled".into(), field::<bool>(event, "enabled")?.into()),
    ]);
    let mut limit = serde_json::Map::new();
    for (source, key) in [
        ("context_window", "context"),
        ("max_input_tokens", "input"),
        ("max_output_tokens", "output"),
    ] {
        if let Some(value) = field::<Option<u32>>(event, source)? {
            limit.insert(key.into(), value.into());
        }
    }
    if !limit.is_empty() {
        model.insert("limit".into(), limit.into());
    }
    AdaptedEvent::new(EventCatalogModelUpdatedProperties {
        revision: Some(revision as f64),
        model: Some(model),
    })
    .map(Some)
}

pub(super) fn permission_lost(event: &PublicEventEnvelope) -> Converted {
    AdaptedEvent::new(EventModelPermissionLostProperties {
        session_id: session(event)?,
        model: field(event, "model")?,
        reason: field(event, "reason")?,
        message: field(event, "message")?,
    })
    .map(Some)
}

pub(super) fn permission_restored(event: &PublicEventEnvelope) -> Converted {
    AdaptedEvent::new(EventModelPermissionRestoredProperties {
        session_id: session(event)?,
        model: field(event, "model")?,
    })
    .map(Some)
}

pub(super) fn catalog_empty(event: &PublicEventEnvelope) -> Converted {
    AdaptedEvent::new(EventModelCatalogEmptyProperties {
        session_id: session(event)?,
        reason: field(event, "reason")?,
        message: field(event, "message")?,
    })
    .map(Some)
}

pub(super) fn streaming_fallback(event: &PublicEventEnvelope) -> Converted {
    // 保留升级前日志中的提示和 promptID。
    let (prompt_id, message) = match event.properties.get("recovery_mode") {
        Some(mode) if mode == "non_streaming" => (None, Some("正在恢复生成".into())),
        Some(_) => return Err(SseOutputError::ConversionFailed),
        None if event.r#type == "streaming.fallback" => {
            (field(event, "promptID")?, field(event, "message")?)
        }
        None => return Err(SseOutputError::ConversionFailed),
    };
    AdaptedEvent::new(EventStreamingFallbackProperties {
        session_id: session(event)?,
        prompt_id,
        message,
    })
    .map(Some)
}

/// 仅匹配最后一次模型请求的公开错误码，不按自由文本或失败大类推断。
pub(super) fn terminal_connection_error(
    error: &LoopError,
) -> Option<EventSessionErrorPropertiesError> {
    if error.phase != ErrorPhase::ModelRequest {
        return None;
    }
    let (error_code, code, message) = match (&error.reason, error.message.as_str()) {
        (LoopErrorReason::Transient, code)
            if code == core_contracts::ErrorCategory::Timeout.code() =>
        {
            (
                Some("ConnectionError_001".into()),
                "api_timeout",
                "Request timed out",
            )
        }
        (LoopErrorReason::HandlerFailed, "unexpected_eof") => (
            None,
            "unexpected_eof",
            "Connection closed before the model finished responding",
        ),
        _ => return None,
    };
    Some(EventSessionErrorPropertiesError::ConnectionError(
        ConnectionError {
            name: ConnectionErrorName::ConnectionError,
            error_code,
            data: ConnectionErrorData {
                code: Some(code.into()),
                message: message.into(),
                provider_id: None,
            },
        },
    ))
}

pub(super) fn session_retry(event: &PublicEventEnvelope) -> Converted {
    let retry_number: u32 = field(event, "retry_number")?;
    let max_retries: u32 = field(event, "max_retries")?;
    let delay_ms: u64 = field(event, "delay_ms")?;
    AdaptedEvent::new(EventSessionErrorProperties {
        session_id: Some(session(event)?),
        error: Some(EventSessionErrorPropertiesError::UnknownError(
            UnknownError {
                name: UnknownErrorName::UnknownError,
                error_code: Some(field(event, "error_category")?),
                data: UnknownErrorData {
                    message: "The model request failed and will be retried.".into(),
                    field_ref: None,
                },
            },
        )),
        result: Some(EventSessionErrorPropertiesResult::Error),
        retry: Some(true),
        attempt: Some(f64::from(retry_number)),
        max_retries: Some(f64::from(max_retries)),
        field_final: Some(false),
        retry_delay_ms: Some(delay_ms as f64),
    })
    .map(Some)
}

// 事件日志只含模型插件筛选后的字段。这里独立校验回放数据。
#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PublicModelResult {
    Reply {
        model_request_id: String,
        model_id: String,
        message_id: Option<String>,
        content: Vec<serde_json::Value>,
        stop_reason: String,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
    },
    Failed {
        model_request_id: String,
        error_code: String,
        message: String,
    },
}

pub(super) fn sdk_message(event: &PublicEventEnvelope) -> Converted {
    use core_wire::events::sdk::EventSdkMessageProperties;
    use serde_json::json;
    use std::collections::BTreeMap;

    // 保持升级前已写入的 SDK 消息可回放。
    if !event.properties.is_object() {
        return Err(SseOutputError::InvalidEnvelope);
    }
    if event.r#type == "sdk.message" && event.properties.get("kind").is_none() {
        return Ok(None);
    }
    let session_id = session(event)?;
    let result: PublicModelResult = serde::Deserialize::deserialize(&event.properties)
        .map_err(|_| SseOutputError::ConversionFailed)?;
    let mut message = BTreeMap::from([("session_id".to_owned(), json!(session_id))]);
    match result {
        PublicModelResult::Reply {
            model_request_id,
            model_id,
            message_id,
            content,
            stop_reason,
            input_tokens,
            output_tokens,
            cached_input_tokens,
        } => {
            let id = message_id.as_ref().unwrap_or(&model_request_id);
            message.extend([
                ("type".into(),json!("assistant")),
                ("uuid".into(),json!(id)),
                ("model_request_id".into(),json!(model_request_id)),
                ("message".into(),json!({
                    "id":id,"role":"assistant","model":model_id,"content":content,"stop_reason":stop_reason,
                    "usage":{"input_tokens":input_tokens,"output_tokens":output_tokens,"cache_read_input_tokens":cached_input_tokens}
                })),
            ]);
        }
        PublicModelResult::Failed {
            model_request_id,
            error_code,
            message: detail,
        } => {
            message.extend([
                ("type".into(), json!("assistant_error")),
                ("uuid".into(), json!(model_request_id)),
                ("model_request_id".into(), json!(model_request_id)),
                ("message".into(), json!(detail)),
                ("error_code".into(), json!(error_code)),
            ]);
        }
    }
    AdaptedEvent::new(EventSdkMessageProperties {
        session_id: Some(session_id),
        message,
    })
    .map(Some)
}
