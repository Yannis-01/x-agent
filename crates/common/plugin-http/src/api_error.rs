use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Map, Value, json};

macro_rules! error_codes {
    ($($variant:ident => $wire:literal,)+) => {
        /// Stable SDK error categories.
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
        pub enum ApiErrorCode {
            $(#[serde(rename = $wire)] $variant,)+
        }

        impl ApiErrorCode {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire,)+
                }
            }
        }
    };
}

error_codes! {
    InvalidRequest => "invalid_request",
    Conflict => "conflict",
    Unauthorized => "unauthorized",
    Forbidden => "forbidden",
    NotFound => "not_found",
    ActivePromptConflict => "active_prompt_conflict",
    RuntimeCapacityExceeded => "runtime_capacity_exceeded",
    WorkspaceWriteConflict => "workspace_write_conflict",
    PermissionAlreadyReplied => "permission_already_replied",
    EventBacklogTruncated => "event_backlog_truncated",
    ResourceGone => "resource_gone",
    ClientClosed => "client_closed",
    UnsupportedFeature => "unsupported_feature",
    ServerError => "server_error",
    SyncDisabled => "sync_disabled",
    Timeout => "timeout",
    PermissionModeNotAllowed => "permission_mode_not_allowed",
    NoCurrentGoal => "no_current_goal",
    PendingGoalReplacement => "pending_goal_replacement",
    NoPendingReplacement => "no_pending_replacement",
    OnlyActiveCanPause => "only_active_can_pause",
    OnlyPausedCanResume => "only_paused_can_resume",
    NonPersistentSession => "non_persistent_session",
    SessionRunning => "session_running",
    ExportRenderFailed => "export_render_failed",
    FileWriteFailed => "file_write_failed",
    RecapGenerationFailed => "recap_generation_failed",
    MfaRequired => "mfa_required",
    ChallengeExpired => "challenge_expired",
    HwidLoginFailed => "hwid_login_failed",
    TokenExchangeError => "token_exchange_error",
    InvalidMfaCode => "invalid_mfa_code",
    LoginTimeout => "login_timeout",
    OauthConfigUnavailable => "oauth_config_unavailable",
    GatewayTimeout => "gateway_timeout",
    ServiceUnavailable => "service_unavailable",
    ServerOnlyUnsupported => "server_only_unsupported",
    RecoveryPipelineError => "recovery_pipeline_error",
}

impl ApiErrorCode {
    fn allows_status(self, status: StatusCode) -> bool {
        match status.as_u16() {
            400 => matches!(self, Self::InvalidRequest | Self::UnsupportedFeature),
            401 => matches!(self, Self::Unauthorized),
            403 => matches!(self, Self::Forbidden),
            404 => matches!(self, Self::NotFound | Self::NoCurrentGoal),
            409 => matches!(
                self,
                Self::Conflict
                    | Self::ActivePromptConflict
                    | Self::WorkspaceWriteConflict
                    | Self::PermissionAlreadyReplied
                    | Self::EventBacklogTruncated
                    | Self::MfaRequired
                    | Self::FileWriteFailed
                    | Self::PendingGoalReplacement
                    | Self::NoPendingReplacement
                    | Self::OnlyActiveCanPause
                    | Self::OnlyPausedCanResume
            ),
            410 => matches!(self, Self::ResourceGone | Self::ChallengeExpired),
            500 => matches!(self, Self::ServerError | Self::RecoveryPipelineError),
            503 => matches!(self, Self::ServiceUnavailable | Self::ServerOnlyUnsupported),
            504 => matches!(self, Self::GatewayTimeout),
            _ => true,
        }
    }

    /// Derives the SDK reason using the fixed aliases and versioned request path.
    pub fn default_error_code(self, path: &str) -> String {
        let fixed = match self {
            Self::ResourceGone => "resource.not_found",
            Self::ActivePromptConflict => "reload.conflict",
            Self::WorkspaceWriteConflict => "worktree.write_conflict",
            Self::EventBacklogTruncated => "events.backlog_truncated",
            Self::MfaRequired => "auth.mfa_required",
            Self::ChallengeExpired => "auth.challenge_expired",
            _ => {
                let route = path.split('?').next().unwrap_or(path);
                let mut segments = route.split('/');
                if let (Some(""), Some("api"), Some("v1" | "v2"), Some(domain)) = (
                    segments.next(),
                    segments.next(),
                    segments.next(),
                    segments.next(),
                ) && !domain.is_empty()
                {
                    let domain = match domain {
                        "question" => "permission",
                        "workspaces" | "find" => "workspace",
                        "marketplaces" | "market" => "marketplace",
                        "sandbox" | "review" | "commit" => "session",
                        "log" | "perf" | "update" | "component" | "components" | "insights"
                        | "feedback" | "hooks" | "assets" | "global" | "instance" | "obs"
                        | "feed" => "config",
                        domain => domain,
                    };
                    return format!("{domain}.{}", self.as_str());
                }
                "server.error"
            }
        };
        fixed.into()
    }
}

/// Indicates a status and error category combination rejected by the SDK contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidApiError {
    pub status: StatusCode,
    pub code: ApiErrorCode,
}

impl std::fmt::Display for InvalidApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "HTTP {} does not allow {}",
            self.status.as_u16(),
            self.code.as_str()
        )
    }
}

impl std::error::Error for InvalidApiError {}

/// A checked SDK error that can be returned by an Axum handler.
#[derive(Debug, Serialize)]
pub struct ApiError {
    #[serde(skip)]
    status: StatusCode,
    code: ApiErrorCode,
    error_code: String,
    #[serde(skip)]
    explicit_error_code: bool,
    message: Box<str>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    details: Map<String, Value>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum FieldSegment {
    Key(String),
    Index(usize),
}

/// Field information shared by the HTTP extractors and business validation.
#[derive(Default)]
pub(crate) struct Validation {
    pub message: Option<&'static str>,
    pub path: Vec<FieldSegment>,
    pub expected: Option<Value>,
}

impl Validation {
    pub(crate) fn field_path(field: Option<&str>) -> Vec<FieldSegment> {
        match field {
            Some(name)
                if !name.is_empty() && name.len() <= 256 && !name.contains(char::is_control) =>
            {
                vec![FieldSegment::Key(name.to_owned())]
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn into_error(self, code: impl Into<String>, message: &str) -> ApiError {
        let issue_message = self.message.unwrap_or(message);
        let mut issue = json!({"path": self.path, "message": issue_message});
        let mut summary = message.to_owned();
        if let Some(expected) = self.expected {
            if let Value::Array(options) = &expected {
                let names = options.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                summary = format!("{issue_message}: expected one of {}", names.join("|"));
            }
            issue["expected"] = expected;
        }
        let mut details = Map::new();
        details.insert("validation_errors".into(), Value::Array(vec![issue]));
        ApiError::invalid_request(code, summary).with_details(details)
    }
}

impl From<core_wire::ErrorResponse> for ApiError {
    fn from(problem: core_wire::ErrorResponse) -> Self {
        let status =
            StatusCode::from_u16(problem.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut details: Map<String, Value> = problem
            .details
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect();
        if let Some(id) = problem.request_id {
            details.insert("request_id".into(), Value::String(id));
        }
        if let Some(instance) = problem.instance {
            details.insert("instance".into(), Value::String(instance));
        }
        if let Some(seconds) = problem.retry_after {
            details.insert("retry_after".into(), seconds.into());
        }
        Self::from_status(status, problem.code, problem.detail)
            .with_details(details)
            .with_retryable(problem.retryable)
    }
}

impl ApiError {
    /// Map an HTTP failure to its SDK category while keeping the business reason.
    pub fn from_status(
        status: StatusCode,
        reason: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        let status = if status.is_client_error() || status.is_server_error() {
            status
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        let code = match status {
            StatusCode::UNAUTHORIZED => ApiErrorCode::Unauthorized,
            StatusCode::FORBIDDEN => ApiErrorCode::Forbidden,
            StatusCode::NOT_FOUND => ApiErrorCode::NotFound,
            StatusCode::CONFLICT => ApiErrorCode::Conflict,
            StatusCode::GONE => ApiErrorCode::ResourceGone,
            StatusCode::REQUEST_TIMEOUT => ApiErrorCode::Timeout,
            StatusCode::TOO_MANY_REQUESTS => ApiErrorCode::RuntimeCapacityExceeded,
            StatusCode::SERVICE_UNAVAILABLE => ApiErrorCode::ServiceUnavailable,
            StatusCode::GATEWAY_TIMEOUT => ApiErrorCode::GatewayTimeout,
            other if other.is_client_error() => ApiErrorCode::InvalidRequest,
            _ => ApiErrorCode::ServerError,
        };
        let reason = reason.into();
        let reason = if status == StatusCode::UNAUTHORIZED && reason == "permission_denied" {
            "auth.invalid_request".to_owned()
        } else {
            reason
        };
        Self::checked(status, code, message).with_error_code(reason)
    }

    /// Preserve the service's retry decision in the SDK error details.
    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.details
            .insert("retryable".into(), Value::Bool(retryable));
        self
    }

    /// Validates the status and category. The default reason is `server.error`
    /// unless the category has a fixed alias or a request path is supplied.
    pub fn new(
        status: StatusCode,
        code: ApiErrorCode,
        message: impl Into<String>,
    ) -> Result<Self, InvalidApiError> {
        if !code.allows_status(status) {
            return Err(InvalidApiError { status, code });
        }
        Ok(Self::checked(status, code, message))
    }

    /// 这个错误的 HTTP 状态码。
    pub fn status_code(&self) -> StatusCode {
        self.status
    }

    /// 返回给调用方的错误原因：显式设置的理由，或按请求路径生成的理由。
    pub fn reason(&self) -> &str {
        &self.error_code
    }

    fn checked(status: StatusCode, code: ApiErrorCode, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            error_code: code.default_error_code(""),
            explicit_error_code: false,
            message: message.into().into_boxed_str(),
            details: Map::new(),
        }
    }

    /// SDK authentication failure when the request has no bearer token.
    pub fn bearer_required() -> Self {
        Self::checked(
            StatusCode::UNAUTHORIZED,
            ApiErrorCode::Unauthorized,
            "Missing authentication token",
        )
        .with_error_code("auth.invalid_request")
    }

    pub fn invalid_request(error_code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::checked(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidRequest,
            message,
        )
        .with_error_code(error_code)
    }

    /// Returns a 400 for a body field. Pass only public option names, or `&[]`
    /// for a validation rule without a fixed list of choices.
    pub fn validation_error(
        error_code: impl Into<String>,
        field: &str,
        message: &str,
        options: &[&str],
    ) -> Self {
        Validation {
            message: None,
            path: Validation::field_path(Some(field)),
            expected: (!options.is_empty()).then(|| json!(options)),
        }
        .into_error(error_code, message)
    }

    pub fn not_found(error_code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::checked(StatusCode::NOT_FOUND, ApiErrorCode::NotFound, message)
            .with_error_code(error_code)
    }

    pub fn method_not_allowed() -> Self {
        Self::checked(
            StatusCode::METHOD_NOT_ALLOWED,
            ApiErrorCode::InvalidRequest,
            "Method Not Allowed",
        )
        .with_error_code("server.invalid_request")
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::checked(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorCode::ServerError,
            message,
        )
    }

    /// Sets the reason explicitly, for example `webhook.record_not_found`.
    pub fn with_error_code(mut self, error_code: impl Into<String>) -> Self {
        self.error_code = error_code.into();
        self.explicit_error_code = true;
        self
    }

    /// Derives the reason from this path when no explicit reason has been set.
    pub fn with_request_path(mut self, path: &str) -> Self {
        if !self.explicit_error_code {
            self.error_code = self.code.default_error_code(path);
        }
        self
    }

    pub fn with_details(mut self, mut details: Map<String, Value>) -> Self {
        if let Some(headers) = details.remove("response_headers")
            && let Value::Object(mut headers) = headers
        {
            headers.retain(|name, _| {
                matches!(
                    name.to_ascii_lowercase().as_str(),
                    "access-control-allow-origin"
                        | "access-control-allow-credentials"
                        | "access-control-allow-headers"
                        | "access-control-allow-methods"
                        | "access-control-expose-headers"
                        | "vary"
                )
            });
            if !headers.is_empty() {
                details.insert("response_headers".into(), Value::Object(headers));
            }
        }
        self.details = details;
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct Envelope {
            error: ApiError,
        }

        let mut response = (self.status, Json(Envelope { error: self })).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        if response.status() == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}
