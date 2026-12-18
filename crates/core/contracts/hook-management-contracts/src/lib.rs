//! Internal CodeAgent declarative hook contracts. Origins are supplied by the trusted host.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};

pub type HookFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, HookError>> + Send + 'a>>;
#[derive(Debug, thiserror::Error)]
pub enum HookError {
    #[error("invalid hook: {0}")]
    Invalid(String),
    #[error("hook capability unavailable: {0}")]
    Unavailable(String),
    #[error("hook denied: {0}")]
    Denied(String),
    #[error("hook execution failed: {0}")]
    Execution(String),
    #[error("hook generation retired")]
    Retired,
    #[error("hook timeout")]
    Timeout,
    #[error("hook capacity exhausted")]
    Overload,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HookLevel {
    Project,
    User,
    Managed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HookSourceKind {
    Settings,
    Plugin,
    Frontmatter,
    Builtin,
    Session,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HookDialect {
    #[default]
    CodeAgent,
    Claude,
    Codex,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookOrigin {
    #[serde(default)]
    pub dialect: HookDialect,
    pub id: String,
    pub level: HookLevel,
    pub kind: HookSourceKind,
    pub cwd: PathBuf,
    pub session_id: Option<String>,
    pub content_hash: String,
    pub security: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HookHandler {
    Callback {
        callback: CallbackRef,
    },
    Command {
        #[serde(default)]
        command: String,
        #[serde(default)]
        args: Option<Vec<String>>,
    },
    Http {
        url: String,
        #[serde(default)]
        method: Option<String>,
        #[serde(default, rename = "allowedEnvVars")]
        allowed_env_vars: Option<Vec<String>>,
        #[serde(default)]
        headers: std::collections::BTreeMap<String, String>,
    },
    McpTool {
        server: String,
        tool: String,
        #[serde(default)]
        input: Value,
    },
    Prompt {
        prompt: String,
        #[serde(default)]
        model: Option<String>,
    },
    Agent {
        #[serde(default)]
        prompt: String,
        #[serde(default)]
        model: Option<String>,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HookDefinition {
    pub id: Option<String>,
    #[serde(flatten)]
    pub handler: HookHandler,
    pub timeout: Option<u64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default, rename = "additionalContextLimit")]
    pub additional_context_limit: Option<usize>,
    #[serde(default, rename = "async")]
    pub background: bool,
    #[serde(default, rename = "asyncRewake")]
    pub async_rewake: bool,
    #[serde(default)]
    pub once: bool,
    #[serde(default, rename = "if")]
    pub condition: Option<String>,
    #[serde(default, rename = "statusMessage")]
    pub status_message: Option<String>,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default, rename = "commandPowershell")]
    pub command_powershell: Option<String>,
    #[serde(default, rename = "onFailure")]
    pub on_failure: FailurePolicy,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FailurePolicy {
    #[default]
    Continue,
    Block,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HookMatcher {
    #[serde(default)]
    pub matcher: Option<String>,
    pub hooks: Vec<HookDefinition>,
}
#[derive(Clone, Debug)]
pub struct HookRegistration {
    pub origin: HookOrigin,
    pub settings: Value,
}

/// Installation scope of a plugin-provided hook source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginHookScope {
    Global,
    Project { root: std::path::PathBuf },
    Local { root: std::path::PathBuf },
}

/// Identity of a plugin hook registration. `owner_lease` is a secret capability
/// issued per plugin-management catalog instance; it never enters public output.
#[derive(Clone)]
pub struct PluginHookSource {
    pub plugin_id: String,
    pub version: String,
    pub scope: PluginHookScope,
    /// Absolute validation directory: the scope root, or the working directory
    /// for global sources. Execution always uses the request cwd.
    pub cwd: std::path::PathBuf,
    pub owner_lease: String,
}

impl PluginHookSource {
    /// Stable path-free source identity. Project roots are reduced to a digest.
    pub fn source_id(&self) -> String {
        let (tag, digest) = match &self.scope {
            PluginHookScope::Global => ("global", "none".to_owned()),
            PluginHookScope::Project { root } => ("project", path_digest(root)),
            PluginHookScope::Local { root } => ("local", path_digest(root)),
        };
        format!(
            "plugin:{}@{}:{}:{}",
            self.plugin_id, self.version, tag, digest
        )
    }
}

impl std::fmt::Debug for PluginHookSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHookSource")
            .field("plugin_id", &self.plugin_id)
            .field("version", &self.version)
            .field("scope", &self.scope)
            .field("owner_lease", &"[redacted]")
            .finish()
    }
}

fn path_digest(path: &std::path::Path) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(path.to_string_lossy().as_bytes()))[..32].to_owned()
}

/// Receipt for one plugin registration.
#[derive(Clone, Debug)]
pub struct PluginHookRegistration {
    pub generation: u64,
    pub token: u64,
    pub content_hash: String,
}

/// Public, secret-free view of one managed plugin source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginHookIndexEntry {
    pub source_id: String,
    pub plugin_id: String,
    pub version: String,
    pub scope: PluginHookScope,
    pub hook_count: usize,
    pub generation: u64,
    pub content_hash: String,
}
#[derive(Clone, Debug)]
pub struct ExecuteCodeAgentHookRequest {
    pub invocation_id: Option<String>,
    pub recheck: Option<RecheckTarget>,
    pub hook_name: String,
    pub cwd: PathBuf,
    pub session_id: String,
    pub input: Value,
    pub managed: bool,
    pub decision_only: bool,
    pub budget: Duration,
    pub non_interactive: bool,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum HookDecision {
    Allow,
    Ask,
    Defer,
    Deny,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HookResult {
    /// Protocol success, distinct from whether the event consumes blocking decisions.
    pub succeeded: bool,
    pub target_invocation_id: Option<String>,
    pub provenance: Option<HookOrigin>,
    pub non_blocking_error: Option<String>,
    pub security_denied: bool,
    pub hook_id: String,
    pub origin_id: String,
    pub decision: Option<HookDecision>,
    pub reason: Option<String>,
    pub updated_input: Option<Value>,
    /// PermissionRequest allow 携带的权限更新（`updatedPermissions` 原始 JSON），交 permission 服务写入。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_updates: Option<Value>,
    /// PreCompact 纯文本 stdout 映射的压缩提示词覆盖（追加在用户指令之后）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_instructions: Option<String>,
    /// PostToolUse 钩子替换后的工具输出（`updatedToolOutput`）：对所有工具生效。
    ///
    /// 值按工具产物结构给出，替换后模型看到的是替换值本身。
    pub updated_tool_output: Option<Value>,
    /// PostToolUse 钩子替换后的工具输出（`updatedMCPToolOutput`）：只对 MCP 工具生效。
    ///
    /// 与 `updated_tool_output` 分开保留：两个字段可以同时出现，作用域不同。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_mcp_tool_output: Option<Value>,
    pub additional_context: Option<String>,
    pub system_message: Option<String>,
    pub stop_reason: Option<String>,
    pub worktree_path: Option<String>,
    pub environment_script: Option<String>,
    pub env_delta: Option<std::collections::BTreeMap<String, String>>,
    pub wake_session: bool,
    pub context_artifact: Option<PathBuf>,
    pub effects: HookEffects,
    pub stop_loop: bool,
    /// Raw process exit code when the handler produced one; feeds the audit record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub diagnostics: Vec<String>,
}
/// Session/agent-loop adapter. Consumers take one notification only when assembling new input.
/// Updating state never interrupts a running invocation or changes its permission context.
pub trait HookNotifications: Send + Sync {
    fn set_session_state(
        &self,
        session_id: &str,
        barrier_open: bool,
        running_invocations: Vec<String>,
    );
    fn take_next(&self, session_id: &str) -> Option<HookResult>;
}
/// Event-specific data for the session/client/MCP owner. No effect is executed by EventBus.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HookEffects {
    pub initial_user_message: Option<String>,
    pub session_title: Option<String>,
    pub watch_paths: Option<Vec<String>>,
    pub reload_skills: Option<bool>,
    pub display_content: Option<String>,
    pub terminal_sequence: Option<String>,
    pub elicitation_action: Option<String>,
    pub elicitation_content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation_response: Option<Value>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HookBatchResult {
    #[serde(rename = "additionalContexts", alias = "additional_contexts")]
    pub additional_contexts: Vec<String>,
    #[serde(rename = "blockingErrors", alias = "blocking_errors")]
    pub blocking_errors: Vec<String>,
    pub outcome: HookOutcome,
    pub provenance: Vec<HookOrigin>,
    pub generation: u64,
    #[serde(rename = "permissionBehavior", alias = "decision")]
    pub decision: Option<HookDecision>,
    #[serde(rename = "updatedInput", alias = "updated_input")]
    pub updated_input: Option<Value>,
    /// PostToolUse 聚合后的工具输出替换值（`updatedToolOutput`）：对所有工具生效。
    #[serde(rename = "updatedToolOutput", alias = "updated_tool_output")]
    pub updated_tool_output: Option<Value>,
    /// PostToolUse 聚合后的工具输出替换值（`updatedMCPToolOutput`）：只对 MCP 工具生效。
    #[serde(rename = "updatedMcpToolOutput", alias = "updated_mcp_tool_output")]
    pub updated_mcp_tool_output: Option<Value>,
    pub stop_loop: bool,
    pub results: Vec<HookResult>,
    pub diagnostics: Vec<String>,
}
#[derive(Clone, Debug)]
pub struct HookInvocation {
    /// Session-owned bash ENV_FILE; never provided for a decision-only invocation.
    pub environment_file: Option<PathBuf>,
    pub origin: HookOrigin,
    pub definition: HookDefinition,
    pub request: ExecuteCodeAgentHookRequest,
    /// Shared wall-clock deadline; cleanup may continue after it, but output must be discarded.
    pub deadline: Option<std::time::Instant>,
}
#[derive(Clone, Debug)]
pub struct HookRawOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub environment_script: Option<String>,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct HookGrants {
    pub allow: bool,
    pub rewrite: bool,
    pub context: bool,
    pub environment: bool,
}
/// Host owns trust/hash revalidation, JS regex, rule parsing and capability execution.
/// Dropping execute must reclaim the entire process tree; raw kernel credentials must not be inherited.
/// agent 型 hook 的一次只读子代理请求。
#[derive(Clone, Debug)]
pub struct ReadonlyAgentRequest {
    /// 发起调用的会话。
    pub session_id: String,
    /// 子代理任务说明（hook 的 prompt）。
    pub prompt: String,
    /// 请求的模型；`None` 用默认。
    pub model: Option<String>,
    /// 触发本次调用的 hook 事件名；ok=false 的阻断形态按它映射。
    pub hook_name: String,
}

/// 只读子代理执行器：同步运行并返回条件门回答 JSON（`{"ok":bool,...}`）。
/// 执行失败返回 Err；条件不满足以 `ok=false` 表达，由执行臂映射为标准阻断出参。
pub type ReadonlyAgentRunner =
    std::sync::Arc<dyn Fn(ReadonlyAgentRequest) -> HookFuture<'static, Value> + Send + Sync>;

/// prompt 型 hook 的一次模型补全请求。
#[derive(Clone, Debug)]
pub struct PromptRequest {
    /// 发起调用的会话。
    pub session_id: String,
    /// 用户提示词（hook 的 prompt）。
    pub prompt: String,
    /// 请求的模型 ID；`None` 用作用域默认模型。
    pub model: Option<String>,
    /// 触发本次调用的 hook 事件名；ok=false 的阻断形态按它映射。
    pub hook_name: String,
}

/// 模型补全执行器：返回条件门回答 JSON（`{"ok":bool,...}`）。
/// 执行失败返回 Err；条件不满足以 `ok=false` 表达，由执行臂映射为标准阻断出参。
pub type PromptRunner =
    std::sync::Arc<dyn Fn(PromptRequest) -> HookFuture<'static, Value> + Send + Sync>;

pub trait HookHost: Send + Sync {
    /// Workspace trust is checked once before the batch. No missing gateway may imply trust.
    fn workspace_trusted<'a>(
        &'a self,
        _request: &'a ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, bool> {
        Box::pin(async { Err(HookError::Unavailable("workspace trust gateway".into())) })
    }

    fn callback<'a>(
        &'a self,
        _call: &'a HookInvocation,
        _reference: &'a CallbackRef,
    ) -> HookFuture<'a, CallbackOutput> {
        Box::pin(async { Err(HookError::Unavailable("callback provider".into())) })
    }
    /// URL whitelist and destination-IP approval. The native HTTP runner pins these DNS answers.
    fn authorize_http<'a>(
        &'a self,
        _call: &'a HookInvocation,
        _url: &'a str,
        _addresses: &'a [std::net::IpAddr],
    ) -> HookFuture<'a, ()> {
        Box::pin(async { Err(HookError::Denied("HTTP destination not approved".into())) })
    }
    /// Only variables approved for HTTP header expansion; never the whole session environment.
    fn http_environment<'a>(
        &'a self,
        _call: &'a HookInvocation,
    ) -> HookFuture<'a, std::collections::BTreeMap<String, String>> {
        Box::pin(async { Ok(std::collections::BTreeMap::new()) })
    }
    /// Explicit session environment snapshot. The executor never inherits the kernel environment.
    fn environment<'a>(
        &'a self,
        _call: &'a HookInvocation,
    ) -> HookFuture<'a, std::collections::BTreeMap<String, String>> {
        Box::pin(async { Err(HookError::Unavailable("session environment".into())) })
    }
    fn authorize<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookGrants>;
    fn matches<'a>(&'a self, pattern: &'a str, value: &'a str) -> HookFuture<'a, bool>;
    fn condition<'a>(&'a self, rule: &'a str, input: &'a Value) -> HookFuture<'a, bool>;
    fn execute<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookRawOutput>;
    fn deliver<'a>(
        &'a self,
        request: &'a ExecuteCodeAgentHookRequest,
        result: HookResult,
    ) -> HookFuture<'a, ()>;
    /// Offers the provider-owned process executor to hosts that run command handlers natively.
    /// Hosts that delegate commands elsewhere ignore it.
    fn attach_process_executor(&self, _executor: subprocess_contracts::SubprocessExecutorService) {}
    /// 组合根注入 MCP 工具执行器，供 mcp_tool 型 hook 在已有连接上调用工具。
    fn attach_mcp_executor(&self, _executor: mcp_contracts::hooks::McpToolHookExecutorService) {}
    /// 组合根注入只读子代理执行器，供 agent 型 hook 运行只读子代理并返回结果。
    fn attach_readonly_agent(&self, _runner: ReadonlyAgentRunner) {}
    /// 组合根注入模型补全执行器，供 prompt 型 hook 调用模型并返回结果。
    fn attach_prompt_runner(&self, _runner: PromptRunner) {}
}
pub trait CodeAgentHooks: Send + Sync {
    fn invoke<'a>(
        &'a self,
        request: ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, HookBatchResult> {
        self.execute(request)
    }
    fn attach(
        &self,
        scope: HookScope,
        registrations: Vec<HookRegistration>,
    ) -> Result<HookDisposer, HookError> {
        self.register(scope, registrations)
    }
    fn detach(&self, disposer: HookDisposer) -> Result<(), HookError> {
        disposer.dispose()
    }
    /// Freeze declarative settings supplied by the real configuration service.
    /// The trusted session owner supplies the workspace binding, never hook input JSON.
    fn initialize_workspace_session<'a>(
        &'a self,
        _session_id: String,
        _binding: configuration_and_feature_flags_contracts::settings::WorkspaceBinding,
    ) -> HookFuture<'a, u64> {
        Box::pin(async {
            Err(HookError::Unavailable(
                "settings provider not connected".into(),
            ))
        })
    }
    fn initialize_session<'a>(
        &'a self,
        session_id: String,
        cwd: PathBuf,
        provider: std::sync::Arc<dyn HookSettingsProvider>,
    ) -> HookFuture<'a, u64> {
        Box::pin(async move {
            let mut registrations = Vec::new();
            for source in [
                HookSettingsSource::User,
                HookSettingsSource::Additional,
                HookSettingsSource::Project,
                HookSettingsSource::Local,
                HookSettingsSource::Flag,
            ] {
                if let Some(mut registration) =
                    provider.get_settings_for_source(source, &cwd).await?
                {
                    registration.origin.cwd = cwd.clone();
                    registration.origin.session_id = Some(session_id.clone());
                    registrations.push(registration);
                }
            }
            self.replace_scope(HookScope::Session { session_id }, registrations)
        })
    }
    fn register(
        &self,
        scope: HookScope,
        registrations: Vec<HookRegistration>,
    ) -> Result<HookDisposer, HookError>;
    fn unregister(&self, scope: HookScope, selector: HookSelector) -> Result<(), HookError>;
    fn replace_scope(
        &self,
        scope: HookScope,
        registrations: Vec<HookRegistration>,
    ) -> Result<u64, HookError>;
    fn evaluate_decision<'a>(&'a self, req: DecisionRecheck) -> HookFuture<'a, HookBatchResult> {
        let mut request = req.request;
        request.decision_only = true;
        request.recheck = Some(RecheckTarget {
            hook_id: req.guard_id,
            generation: req.generation,
        });
        self.execute(request)
    }
    fn replace(&self, registrations: Vec<HookRegistration>) -> Result<u64, HookError>;
    fn execute<'a>(
        &'a self,
        request: ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, HookBatchResult>;
    fn event_catalog(&self) -> Vec<HookEventMetadata>;
    fn hooks_disabled(&self, cwd: &std::path::Path, session_id: &str) -> Result<bool, HookError>;
    fn list(&self, cwd: &std::path::Path, session_id: &str) -> Result<Vec<HookInfo>, HookError>;
    /// Load the settings-backed hook snapshot for a directory before listing or
    /// dispatching. The HTTP projection calls this on demand so a freshly
    /// connected client sees user and project hooks without a prior session.
    fn prepare_settings<'a>(
        &'a self,
        cwd: &'a std::path::Path,
        session_id: &'a str,
    ) -> HookFuture<'a, ()>;
    /// Registers a managed plugin source. The engine rebuilds every origin from
    /// `source`; callers cannot forge kind/id/level/cwd/security. Same-source
    /// registration atomically replaces the previous one and returns a fresh
    /// owner token used for retirement-safe cleanup.
    fn register_plugin(
        &self,
        source: PluginHookSource,
        registrations: Vec<HookRegistration>,
    ) -> Result<PluginHookRegistration, HookError> {
        let _ = (source, registrations);
        Err(HookError::Unavailable(
            "plugin hook registration is unsupported".into(),
        ))
    }
    /// Removes one managed source only when `token` still matches the index.
    fn unregister_plugin(&self, source_id: &str, token: u64) -> Result<bool, HookError> {
        let _ = (source_id, token);
        Err(HookError::Unavailable(
            "plugin hook registration is unsupported".into(),
        ))
    }
    /// Removes stale sources owned by `owner_lease` that are not in `keep`.
    fn prune_plugin_sources(
        &self,
        owner_lease: &str,
        keep: Vec<String>,
    ) -> Result<usize, HookError> {
        let _ = (owner_lease, keep);
        Err(HookError::Unavailable(
            "plugin hook registration is unsupported".into(),
        ))
    }
    /// Retires every source owned by `owner_lease`; the lease cannot register again.
    fn retire_plugin_owner(&self, owner_lease: &str) -> Result<usize, HookError> {
        let _ = owner_lease;
        Err(HookError::Unavailable(
            "plugin hook registration is unsupported".into(),
        ))
    }
    /// Secret-free index of managed plugin sources, sorted by source id.
    fn plugin_hooks(&self) -> Result<Vec<PluginHookIndexEntry>, HookError> {
        Err(HookError::Unavailable(
            "plugin hook registration is unsupported".into(),
        ))
    }
    fn set_disabled(&self, disabled: bool) -> Result<(), HookError>;
    fn end_session(&self, session_id: &str) -> Result<(), HookError>;

    // ---- SessionHookRegistrar primitives (design 3.1.6.6.3) ----

    /// Registers one session-scoped entry. Invalid event names are silently ignored.
    fn add_session_hook(
        &self,
        session_id: &str,
        event: &str,
        matcher: Option<String>,
        definition: HookDefinition,
    ) -> Result<(), HookError> {
        if canonical_event(event).is_none() {
            return Ok(());
        }
        let registration = session_registration(event, matcher, definition)?;
        // The registration is owned by the session lifecycle (end_session / remove / clear);
        // dropping the disposer here would immediately unregister the entry.
        self.register(
            HookScope::Session {
                session_id: session_id.into(),
            },
            vec![registration],
        )?
        .into_session_owned();
        Ok(())
    }

    /// Registers a `function` hook (boolean-simplified kernel wrapper). The implementation
    /// identified by `callback_id` must be registered on the host callback table in
    /// `CallbackMode::Boolean`. Returns the generated hook entry id for later removal.
    fn add_function_hook(
        &self,
        session_id: &str,
        event: &str,
        matcher: Option<String>,
        callback_id: &str,
        error_msg: Option<String>,
    ) -> Result<String, HookError> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let hook_id = format!(
            "function-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        if canonical_event(event).is_none() {
            // Silently ignored per design 3.1.6.6.3; the returned id stays inert.
            return Ok(hook_id);
        }
        let definition = HookDefinition {
            id: Some(hook_id.clone()),
            handler: HookHandler::Callback {
                callback: CallbackRef {
                    mode: CallbackMode::Boolean,
                    callback_id: callback_id.into(),
                    error_msg,
                },
            },
            timeout: None,
            timeout_ms: None,
            additional_context_limit: None,
            background: false,
            async_rewake: false,
            once: false,
            condition: None,
            status_message: None,
            shell: None,
            command_powershell: None,
            on_failure: FailurePolicy::default(),
        };
        let registration = session_registration(event, matcher, definition)?;
        // Owned by the session lifecycle; removed via remove_function_hook or session end.
        self.register(
            HookScope::Session {
                session_id: session_id.into(),
            },
            vec![registration],
        )?
        .into_session_owned();
        Ok(hook_id)
    }

    fn remove_function_hook(&self, session_id: &str, hook_id: &str) -> Result<(), HookError> {
        self.unregister(
            HookScope::Session {
                session_id: session_id.into(),
            },
            HookSelector::ByHookId {
                hook_id: hook_id.into(),
            },
        )
    }

    fn remove_session_hook(
        &self,
        session_id: &str,
        event: &str,
        matcher: Option<String>,
        index: usize,
    ) -> Result<(), HookError> {
        self.unregister(
            HookScope::Session {
                session_id: session_id.into(),
            },
            HookSelector::ByIndex {
                event: event.into(),
                matcher,
                index,
            },
        )
    }

    /// Clears session-scoped registrations; frozen settings entries are preserved.
    fn clear_session_hooks(&self, session_id: &str) -> Result<(), HookError> {
        self.unregister(
            HookScope::Session {
                session_id: session_id.into(),
            },
            HookSelector::All,
        )
    }
}

fn session_registration(
    event: &str,
    matcher: Option<String>,
    definition: HookDefinition,
) -> Result<HookRegistration, HookError> {
    let origin = HookOrigin {
        dialect: HookDialect::CodeAgent,
        id: format!("session-hook:{event}"),
        level: HookLevel::User,
        kind: HookSourceKind::Session,
        cwd: std::env::current_dir()
            .map_err(|_| HookError::Invalid("absolute cwd required".into()))?,
        session_id: None,
        content_hash: "runtime-registration".into(),
        security: false,
    };
    let mut block = serde_json::Map::new();
    if let Some(matcher) = matcher {
        block.insert("matcher".into(), serde_json::Value::String(matcher));
    }
    let definition =
        serde_json::to_value(&definition).map_err(|e| HookError::Invalid(e.to_string()))?;
    block.insert("hooks".into(), serde_json::Value::Array(vec![definition]));
    let mut hooks = serde_json::Map::new();
    hooks.insert(
        event.into(),
        serde_json::Value::Array(vec![serde_json::Value::Object(block)]),
    );
    let mut settings = serde_json::Map::new();
    settings.insert("hooks".into(), serde_json::Value::Object(hooks));
    Ok(HookRegistration {
        origin,
        settings: serde_json::Value::Object(settings),
    })
}

#[derive(Clone, Debug)]
pub struct HookInfo {
    pub config: Value,
    pub plugin_name: Option<String>,
    pub unavailable_reason: Option<String>,
    pub matcher: Option<String>,
    pub handler_type: String,
    pub source: HookSourceKind,
    pub id: String,
    pub event: String,
    pub origin_id: String,
    pub level: HookLevel,
    pub trigger_available: bool,
    pub enabled: bool,
}

/// Shared MCP and ITF-E17 capabilities. Implementations enforce the caller's model/tool grants.
/// The agent operation deliberately has no permission-mode override: it must be read-only.
pub trait HookCapabilities: Send + Sync {
    fn mcp<'a>(
        &'a self,
        invocation: &'a HookInvocation,
        server: &'a str,
        tool: &'a str,
        input: Value,
    ) -> HookFuture<'a, Value>;
    fn prompt<'a>(
        &'a self,
        invocation: &'a HookInvocation,
        prompt: String,
        model: Option<String>,
    ) -> HookFuture<'a, Value>;
    fn readonly_agent<'a>(
        &'a self,
        invocation: &'a HookInvocation,
        prompt: String,
        model: Option<String>,
    ) -> HookFuture<'a, Value>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallbackMode {
    Boolean,
    Full,
    SdkProxy,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallbackRef {
    pub mode: CallbackMode,
    #[serde(rename = "callbackId", alias = "callback_id")]
    pub callback_id: String,
    #[serde(default)]
    pub error_msg: Option<String>,
}
/// Reference for the `function` handler: a boolean-simplified kernel callback.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FunctionRef {
    #[serde(rename = "callbackId", alias = "callback_id")]
    pub callback_id: String,
    #[serde(default)]
    pub error_msg: Option<String>,
}
#[derive(Clone, Debug)]
pub enum CallbackOutput {
    Boolean(bool),
    Full(Value),
    Detached,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HookScope {
    Global,
    Cwd { cwd: PathBuf },
    Session { session_id: String },
}
#[derive(Clone, Debug)]
pub enum HookSelector {
    ByIndex {
        event: String,
        matcher: Option<String>,
        index: usize,
    },
    ByHookId {
        hook_id: String,
    },
    BySourceId {
        source_id: String,
    },
    /// Removes every entry in the scope. Session-scope keeps its frozen settings entries.
    All,
}
pub struct HookDisposer {
    pub registration_id: u64,
    pub generation: u64,
    cleanup: Option<Box<dyn FnOnce() -> Result<(), HookError> + Send + Sync>>,
}
impl HookDisposer {
    pub fn new(
        registration_id: u64,
        generation: u64,
        cleanup: impl FnOnce() -> Result<(), HookError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            registration_id,
            generation,
            cleanup: Some(Box::new(cleanup)),
        }
    }
    pub fn into_session_owned(mut self) {
        self.cleanup.take();
    }
    pub fn dispose(mut self) -> Result<(), HookError> {
        self.cleanup.take().map_or(Ok(()), |cleanup| cleanup())
    }
}
impl Drop for HookDisposer {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            let _ = cleanup();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HookOutcome {
    #[default]
    Success,
    Blocked,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookEventMetadata {
    pub event: String,
    pub trigger_available: bool,
    pub can_block: bool,
}

/// 41 canonical event names: 28 dispatched by the Hooks pipeline,
/// 11 Extension-callback events and 2 declared-only events (design 3.1.6.5.3).
pub const EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "TaskCreated",
    "TaskCompleted",
    "TeammateIdle",
    "SessionStart",
    "SessionEnd",
    "PreCompact",
    "PostCompact",
    "Notification",
    "PermissionRequest",
    "PermissionDenied",
    "Setup",
    "InstructionsLoaded",
    "CwdChanged",
    "FileChanged",
    "WorktreeCreate",
    "WorktreeRemove",
    "Elicitation",
    "ElicitationResult",
    "ConfigChange",
    "MessageDisplay",
    "PreShellExecute",
    "SessionCompacting",
    "SessionCompactionAutocontinue",
    "CommandExecuteBefore",
    "SystemPromptTransform",
    "ChatMessage",
    "ChatParams",
    "ChatHeaders",
    "ToolDefinitionTransform",
    "ExperimentalChatMessagesTransform",
    "ExperimentalTextComplete",
    "PostShellExecute",
    "PostRewind",
];

/// Legacy `/hooks` catalog order, matching the old SDK `HOOK_EVENTS` list.
pub const LEGACY_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "Notification",
    "UserPromptSubmit",
    "SessionStart",
    "SessionEnd",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "PermissionRequest",
    "PermissionDenied",
    "Setup",
    "TeammateIdle",
    "TaskCreated",
    "TaskCompleted",
    "Elicitation",
    "ElicitationResult",
    "ConfigChange",
    "WorktreeCreate",
    "WorktreeRemove",
    "InstructionsLoaded",
    "CwdChanged",
    "FileChanged",
];
/// 22 historical aliases normalized to canonical keys.
pub const ALIASES: &[(&str, &str)] = &[
    ("BeforeToolUse", "PreToolUse"),
    ("AfterToolUse", "PostToolUse"),
    ("AfterToolUseFailure", "PostToolUseFailure"),
    ("PromptSubmit", "UserPromptSubmit"),
    ("AgentStop", "Stop"),
    ("AgentStopFailure", "StopFailure"),
    ("SubagentEnd", "SubagentStop"),
    ("CreateTask", "TaskCreated"),
    ("CompleteTask", "TaskCompleted"),
    ("SessionStop", "SessionEnd"),
    ("BeforeCompact", "PreCompact"),
    ("AfterCompact", "PostCompact"),
    ("Notify", "Notification"),
    ("RequestPermission", "PermissionRequest"),
    ("DenyPermission", "PermissionDenied"),
    ("SessionSetup", "Setup"),
    ("LoadInstructions", "InstructionsLoaded"),
    ("DirectoryChanged", "CwdChanged"),
    ("FileModified", "FileChanged"),
    ("CreateWorktree", "WorktreeCreate"),
    ("RemoveWorktree", "WorktreeRemove"),
    ("ConfigurationChange", "ConfigChange"),
];
pub fn canonical_event(name: &str) -> Option<&'static str> {
    EVENTS
        .iter()
        .copied()
        .find(|e| *e == name)
        .or_else(|| ALIASES.iter().find(|(a, _)| *a == name).map(|(_, e)| *e))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookSettingsSource {
    User,
    Additional,
    Project,
    Local,
    Flag,
    Managed,
}
pub trait HookSettingsProvider: Send + Sync {
    fn get_settings_for_source<'a>(
        &'a self,
        source: HookSettingsSource,
        cwd: &'a std::path::Path,
    ) -> HookFuture<'a, Option<HookRegistration>>;
}

/// Metadata-only handoff to EL-K11. Implementations must use a bounded, nonblocking queue.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookExecutionRecord {
    pub invocation_id: String,
    pub hook_id: String,
    pub source_id: String,
    pub event: String,
    pub handler_type: String,
    pub generation: u64,
    pub elapsed_ms: u64,
    pub outcome: HookOutcome,
    pub diagnostic_count: usize,
    pub security_denied: bool,
    /// Exit status is metadata; command text and absolute paths never enter reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}
pub trait HookReportSink: Send + Sync {
    fn try_emit(&self, record: HookExecutionRecord) -> Result<(), Box<HookExecutionRecord>>;
}

#[derive(Clone, Debug)]
pub struct RecheckTarget {
    pub hook_id: String,
    pub generation: u64,
}
#[derive(Clone, Debug)]
pub struct DecisionRecheck {
    pub guard_id: String,
    pub generation: u64,
    pub request: ExecuteCodeAgentHookRequest,
}

/// Query metadata is the read-only projection consumed by `/hooks`. Only the
/// fields the typed wire contract declares for the handler type survive, and
/// unset optionals are omitted so the strict `HookEntryConfig` still decodes.
/// Callback handlers are filtered before list.
pub fn hook_list_metadata(definition: &Value) -> Value {
    let Some(object) = definition.as_object() else {
        return Value::Object(Default::default());
    };
    let fields: &[&str] = match object.get("type").and_then(Value::as_str) {
        Some("command") => &[
            "id",
            "type",
            "command",
            "timeout",
            "statusMessage",
            "shell",
            "commandPowershell",
            "if",
            "async",
            "asyncRewake",
            "once",
        ],
        Some("prompt" | "agent") => &[
            "id",
            "type",
            "prompt",
            "model",
            "timeout",
            "statusMessage",
            "if",
            "once",
        ],
        Some("http") => &[
            "id",
            "type",
            "url",
            "timeout",
            "statusMessage",
            "if",
            "once",
            "allowedEnvVars",
            "headers",
        ],
        Some("mcp_tool") => &[
            "id",
            "type",
            "server",
            "tool",
            "input",
            "timeout",
            "statusMessage",
            "if",
            "once",
        ],
        _ => &["id", "type"],
    };
    Value::Object(
        object
            .iter()
            .filter(|(key, value)| fields.contains(&key.as_str()) && !value.is_null())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

pub mod services;
