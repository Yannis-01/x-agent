//! compact-prepare：轮次开始时在后台预生成摘要，自动压缩触发时经 `pre/compact` 校验链交付，
//! 丢弃后进入冷却。
//!
//! 预备插件只经 compact 的 `generate_summary` 生成摘要，并在 `pre/compact` 上把通过校验的预备
//! 摘要直接作为压缩结果交付；压缩边界的提交仍由压缩主流程完成。本插件维护每会话的预备
//! 作用域与生成冷却。
//!
//! 作用域以压缩提示词指纹、模型、锚点与压缩边界标识它覆盖的消息。轮次开始时已有作用域
//! 仍然匹配就沿用，不重复生成（生成中的等它完成）；不再匹配、过期、没有收益，或所在会话
//! 完成了一次压缩时丢弃并进入冷却，冷却结束后由下一次轮次开始重新检测。
//!
//! 交付即拦截：命中后主流程直接提交这份结果、不再调用压缩引擎，所以交付侧没有「再生成一次
//! 摘要」的开销，也就不存在「命中后跳 pass 2」的分支；`compact-llm` 不感知预备摘要，每次运行
//! 都是一次完整生成（pass 1 + 第 12 节轨迹）。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageExt, MessageId, ParentType};
use context_management_contracts::session_management::compact::{
    CompactError, CompactRequest, CompactTrigger, CompactionResult, PreCompactPayload,
};
use context_management_contracts::session_management::service::compact::CompactService;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{CancellationToken, ModelRef, SessionId};
use core_runtime_services::llm::SessionModelFallback;
use model_access_contracts::LlmRuntimeService;
use tokio::sync::Semaphore;

use super::config::PrepareConfig;
use super::state::{PrepareScope, PrepareStore, ScopeState};
use super::validate::{
    MissReason, TokenCounts, ValidateInput, messages_after_compaction, prepared_result,
    scope_mismatch, scope_prefix_fingerprint, validate, without_usage,
};
use crate::codeagent::compact::{compact_error_kind, compaction_policy_fingerprint};
use crate::codeagent::compact_auto::config::{AutoCompactConfig, read_user_settings};

const LOG_TARGET: &str = "codeagent_compact_prepare";
/// 等待在途生成时的轮询间隔。
const WAIT_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// 压缩服务不可用时写入结果的错误码：错误正文不进日志。
const COMPACT_UNAVAILABLE: &str = "compact_service_unavailable";

/// 预备摘要插件：持有每会话的作用域、生成并发许可与当前 Cordis 代次。
#[derive(Clone)]
pub struct CompactPrepare {
    run: PluginRunContext,
    /// 用户设置服务：可得时预备档位叠加用户的全局配置，与自动压缩插件同一口径。
    settings: Option<SettingsProvider>,
    store: Arc<Mutex<PrepareStore>>,
    permits: Arc<Semaphore>,
    next_generation: Arc<Mutex<u64>>,
}

/// 自动压缩的启用状态与阈值。
struct AutoCompaction {
    enabled: bool,
    threshold: u64,
}
/// 前缀 token 下限判定：计量成功且不低于下限才预生成；计量失败按未达到下限处理，不退化为
/// 「视为通过」。
fn prefix_large_enough(measured: Result<u64, &'static str>, minimum: u64) -> bool {
    measured.is_ok_and(|tokens| tokens >= minimum)
}

impl CompactPrepare {
    /// 以当前 Cordis 代次的运行上下文构造插件；`settings` 为用户设置服务，未发布时为空。
    pub fn new(run: PluginRunContext, settings: Option<SettingsProvider>) -> Self {
        Self {
            run,
            settings,
            store: Arc::default(),
            permits: Arc::new(Semaphore::new(PrepareConfig::from_env().max_concurrent)),
            next_generation: Arc::default(),
        }
    }

    /// `LoopStageEvent` 的轮次开始入口：上下文达到预备档位时在后台预生成摘要。
    pub async fn on_loop_stage(&self, payload: &LoopStageNotification) {
        if payload.stage != LoopStage::TurnStart {
            return;
        }
        // 轮次标识为空的通知无法归属到一次轮次，本轮不做任何事。
        if payload.turn_id.as_ref().is_none_or(|turn| turn.is_empty()) {
            return;
        }
        // 每轮开始都会走到这里，未触发预生成是常态，不记日志；日志只记启动生成、丢弃作用域
        // 和交付。
        self.on_turn_start(&payload.session_id).await;
    }

    /// 轮次开始处理器：开关、消息、计量与档位满足时启动后台生成。
    ///
    /// 冷却、已有作用域的沿用与丢弃不在这一层判定：它们与作用域登记在同一次加锁里完成（见
    /// [`Self::register_scope`]），否则两个并发到达的轮次开始回调会各启动一次生成。
    async fn on_turn_start(&self, session_id: &SessionId) {
        let config = PrepareConfig::from_env();
        if !config.enabled {
            return;
        }
        let Some(messages) = self.session_messages(session_id).await else {
            return;
        };
        if messages.len() < 2_usize {
            return;
        }
        let Ok(auto) = self.auto_compact_config(session_id).await else {
            return;
        };
        // 自动压缩未启用（用户设置关闭，或进程级开关关闭）时不预生成：预备摘要只对自动触发的
        // 压缩交付，这时生成摘要不会被使用。
        if !auto.enabled {
            return;
        }
        let Ok(current_tokens) = self.count_tokens(session_id, &messages).await else {
            return;
        };
        let prepare_level = (auto.threshold as f64 * config.ratio) as u64;
        if current_tokens < prepare_level {
            return;
        }
        // 前缀 token 下限：只对够大的前缀预生成，避免把很小的片段压成摘要。前缀是锚点之前的
        // 消息切片（与校验链的指纹范围一致）；计量失败与校验链的 `TokensUnavailable` 同义，
        // 本轮不预生成，不退化为「视为通过」。
        let prefix_index = messages.len() - 1_usize;
        if !prefix_large_enough(
            self.count_tokens(session_id, &messages[..prefix_index])
                .await,
            config.min_prefix_tokens,
        ) {
            return;
        }
        // 请求来源资格：子代理会话不预生成。轮次开始阶段通知不带请求来源，这里以会话的父子
        // 关系判定，与 Hook 插件识别子代理会话的口径相同。放在计量之后：只有真要启动生成时
        // 才查询一次会话信息。
        if self.session_is_subagent(session_id).await {
            return;
        }
        // NOTE(compact-prepare): 设计里的「策略兼容守卫」在这里没有对应的检查。PreCompact hook
        // 否决压缩或改写自定义指令时，Hook 插件在事件链上先于本插件给出结果，预备摘要不会被
        // 采用；自动压缩的摘要生成不读取 hook 追加的附加上下文，预备摘要与引擎摘要在这方面一致。
        // 模型是作用域的匹配要素之一：解析得到后才能在登记时与已有作用域比对。
        let Some(model) = self.resolve_model(session_id).await else {
            return;
        };
        if !self.start_generation(session_id, messages, model, &config) {
            return;
        }
        // 触发了一次后台预生成：流程事件，记下触发它的两个数值。
        agent_telemetry::event!(
            Info,
            "compact_prepare_generation_started",
            session_id = &session_id,
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = %session_id,
            current_tokens,
            prepare_level,
            "compact_prepare_generation_started"
        );
    }

    /// 启动后台生成：模型已知，在锁内登记「生成中」的作用域与生成代次，随后启动任务。
    ///
    /// 登记与启动任务之间没有 `.await`：登记的作用域不会在任务启动前被清理或替换。
    /// 返回 `false` 表示没有登记新的作用域（冷却期内，或已有作用域仍然适用）。
    fn start_generation(
        &self,
        session_id: &SessionId,
        messages: Vec<Message>,
        model: ModelRef,
        config: &PrepareConfig,
    ) -> bool {
        let Some(anchor) = messages.last().map(|message| message.head().id.clone()) else {
            return false;
        };
        let generation = {
            let mut counter = self
                .next_generation
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *counter = counter.saturating_add(1);
            *counter
        };
        let cancellation = CancellationToken::new();
        let scope = PrepareScope {
            state: ScopeState::Generating,
            prefix_fingerprint: scope_prefix_fingerprint(&messages, messages.len() - 1_usize),
            policy_fingerprint: compaction_policy_fingerprint(),
            model: model.clone(),
            anchor,
            anchor_index: messages.len() - 1_usize,
            // 预备时消息里的最后一个压缩边界；没有边界时为空。
            boundary_id: last_boundary_id(&messages),
            created_at: Instant::now(),
            generation,
            cancellation: cancellation.clone(),
        };
        if !self.register_scope(session_id, scope, &messages, config) {
            return false;
        }
        if let Some(evicted) = self.store().evict_oldest(config.max_scopes) {
            evicted.cancellation.cancel();
        }
        let task = GenerationTask {
            run: self.run.clone(),
            store: Arc::clone(&self.store),
            permits: Arc::clone(&self.permits),
            session_id: session_id.clone(),
            generation,
            cancellation,
            model,
            config: *config,
        };
        tokio::spawn(async move { task.run().await });
        true
    }

    /// 在同一次加锁内判定已有作用域的沿用，并登记新的作用域。
    ///
    /// 冷却期内不登记。已有作用域与当前上下文仍然匹配（见 [`scope_mismatch`]）且未过期时
    /// 沿用它：生成中的等待这次生成，已就绪的留待交付，都不重复生成。否则丢弃它并进入冷却，
    /// 冷却结束后由下一次轮次开始重新检测。返回是否登记了新的作用域。
    fn register_scope(
        &self,
        session_id: &SessionId,
        scope: PrepareScope,
        messages: &[Message],
        config: &PrepareConfig,
    ) -> bool {
        let mut store = self.store();
        let now = Instant::now();
        if store.in_cooldown(session_id, now) {
            return false;
        }
        let Some(existing) = store.scope(session_id) else {
            store.insert(session_id.clone(), scope);
            return true;
        };
        let cause = scope_mismatch(existing, &scope.model, messages, &scope.policy_fingerprint)
            .or_else(|| expired(existing, now, config.ttl));
        let Some(cause) = cause else {
            return false;
        };
        Self::discard_scope(&mut store, session_id, &cause, config);
        false
    }

    /// 丢弃该会话的预备作用域并进入生成冷却；调用方须持有状态锁 `store`。
    ///
    /// 在途生成随作用域一起取消。冷却期内不预生成、不交付；冷却结束后由下一次轮次开始
    /// 重新检测，条件满足时重新生成。
    fn discard_scope(
        store: &mut PrepareStore,
        session_id: &SessionId,
        reason: &dyn std::fmt::Debug,
        config: &PrepareConfig,
    ) {
        let discarded = store
            .discard(session_id, config.cooldown, Instant::now())
            .is_some_and(|scope| {
                scope.cancellation.cancel();
                true
            });
        agent_telemetry::event!(
            Info,
            "compact_prepare_scope_discarded",
            session_id = &session_id
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = %session_id,
            reason = ?reason,
            had_scope = discarded,
            cooldown_ms = config.cooldown.as_millis() as u64,
            "compact_prepare_scope_discarded"
        );
    }

    /// `pre/compact` 拦截处理器：预备摘要通过校验链时返回压缩结果，未命中时返回 `None`。
    ///
    /// 未命中时由订阅处把入参原样交给下游（继续事件链），本处理器不给出决策：给出决策即结束
    /// 事件链，后面的订阅方不会再运行。
    // NOTE(compact-prepare): 命中时这里直接给出决策，事件链在本插件处结束：排在后面的订阅方
    // （会中止、改写自定义指令或自己给出结果的）不会运行。交付的结果带 `origin = Prepared`，
    // 压缩主流程据此知道下游已无撤销机会并记录诊断日志；「只登记命中、由主流程在链尾决定是否
    // 采用」仍未接线——它要求本处理器不返回决策，需要事件链提供「登记命中后继续」的中间态。
    pub async fn on_pre_compact(&self, payload: &PreCompactPayload) -> Option<CompactionResult> {
        let config = PrepareConfig::from_env();
        // 总开关在每次交付判定时重读：关闭（包括强制关闭）后不再交付已经就绪的预备摘要。
        if !config.enabled {
            return None;
        }
        // 触发来源不是自动，或带有自定义指令：不拦截，原样向下传递。
        if payload.trigger != CompactTrigger::Auto || payload.custom_instructions.is_some() {
            return None;
        }
        let deadline = Instant::now() + config.timeout;
        // 交付前可能要等待在途生成：记下等待时长，日志里才能把「压缩前卡了多久」和后台
        // 生成对上。
        let waiting = Instant::now();
        loop {
            // 收益性校验要先知道作用域是否就绪：未就绪时不必计量，直接等待在途生成。
            let pending = {
                let mut store = self.store();
                self.pending_measurement(&mut store, payload)
            };
            let tokens = match pending {
                // 作用域不存在、未就绪或锚点不在入参消息里：不计量，交给校验链给出未命中原因。
                None => None,
                Some((anchor_index, summary_text)) => {
                    self.token_counts(
                        &payload.session_id,
                        &payload.messages,
                        anchor_index,
                        &summary_text,
                    )
                    .await
                }
            };
            // 计量在锁外进行；回到锁内按当前作用域执行完整校验链。等待在途生成期间锚点与摘要
            // 可能变化，因此每次重试都重新计量。
            let decision = {
                let mut store = self.store();
                self.validate_locked(&mut store, payload, tokens, &config)
            };
            match decision {
                Ok(result) => {
                    agent_telemetry::event!(
                        Info,
                        "compact_prepare_delivered",
                        session_id = &payload.session_id,
                    );
                    tracing::info!(
                        target: LOG_TARGET,
                        session_id = %payload.session_id,
                        waited_ms = waiting.elapsed().as_millis() as u64,
                        "compact_prepare_delivered"
                    );
                    return Some(result);
                }
                Err(MissReason::NotReady) if Instant::now() < deadline => {
                    tokio::time::sleep(WAIT_POLL_INTERVAL).await;
                }
                Err(reason) => {
                    agent_telemetry::event!(
                        Debug,
                        "compact_prepare_not_delivered",
                        session_id = &payload.session_id,
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = %payload.session_id,
                        reason = ?reason,
                        current_tokens = tokens.as_ref().map(|counts| counts.current),
                        after_compaction_tokens =
                            tokens.as_ref().map(|counts| counts.after_compaction),
                        "compact_prepare_not_delivered"
                    );
                    return None;
                }
            }
        }
    }

    /// 在锁内执行校验链；命中后删除该会话的作用域（同一个预备摘要只交付一次）。
    ///
    /// 未命中且作用域已不能再用时丢弃作用域并进入冷却。
    fn validate_locked(
        &self,
        store: &mut PrepareStore,
        payload: &PreCompactPayload,
        current_tokens: Option<TokenCounts>,
        config: &PrepareConfig,
    ) -> Result<CompactionResult, MissReason> {
        if store.in_cooldown(&payload.session_id, Instant::now()) {
            return Err(MissReason::InCooldown);
        }
        // 没有作用域时没有在途生成可等待：与「生成中」区分开，不进入等待循环。
        let scope = store
            .scope(&payload.session_id)
            .ok_or(MissReason::NoScope)?;
        let input = ValidateInput {
            trigger: payload.trigger,
            custom_instructions: payload.custom_instructions.clone(),
            // 提示词指纹由本插件计算：`pre/compact` 的入参不带指纹。
            policy_fingerprint: compaction_policy_fingerprint(),
            model: payload.model.clone(),
            messages: &payload.messages,
            tokens: current_tokens,
        };
        let outcome = validate(scope, &input, Instant::now(), config.ttl);
        match outcome {
            Ok(hit) => {
                // 同一个预备摘要只交付一次：命中后立即删除作用域。
                store.remove(&payload.session_id);
                Ok(prepared_result(hit, payload.trigger))
            }
            // 作用域不再适用，或摘要没有收益：丢弃并进入冷却，冷却结束后由下一次轮次开始
            // 重新检测。
            Err(reason) if reason.discards_scope() => {
                Self::discard_scope(store, &payload.session_id, &reason, config);
                Err(reason)
            }
            Err(reason) => Err(reason),
        }
    }

    /// 在锁内判断是否需要为收益性校验计量。
    ///
    /// 只有作用域已就绪时才返回计量所需的锚点位置与摘要正文；作用域不存在、生成中或处于
    /// 冷却期时返回 `Ok(None)`，由校验链给出未命中原因。
    fn pending_measurement(
        &self,
        store: &mut PrepareStore,
        payload: &PreCompactPayload,
    ) -> Option<(usize, String)> {
        if store.in_cooldown(&payload.session_id, Instant::now()) {
            return None;
        }
        let scope = store.scope(&payload.session_id)?;
        let ScopeState::Ready { summary_text, .. } = &scope.state else {
            return None;
        };
        // 锚点不在入参消息里时同样不计量：校验链会以「锚点缺失」未命中。
        payload
            .messages
            .iter()
            .position(|message| message.head().id == scope.anchor)
            .map(|anchor_index| (anchor_index, summary_text.clone()))
    }

    /// 收益性校验的两个 token 数：当前上下文与压缩后的消息列表都去掉 usage 后按消息内容计量。
    /// 压缩后的列表是设计口径的 `summary + tail`（摘要消息 + 锚点之后保留的消息，不含压缩边界；
    /// `详细设计-内核-上下文-上下文管理-压缩.md` 第 605/653 行 AR-PREP-B02）。任一次计量取不到
    /// 结果时返回 `None`。
    ///
    /// 计量服务会把列表里最近一条带 usage 的助手消息当作基准；保留的尾部里这样的回复记录的是
    /// 压缩前的上下文用量，不去掉的话压缩前后的 token 数相同，预备摘要永远通不过收益性校验。
    async fn token_counts(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        anchor_index: usize,
        summary_text: &str,
    ) -> Option<TokenCounts> {
        let after = messages_after_compaction(messages, anchor_index, summary_text)?;
        let current = self
            .count_tokens(session_id, &without_usage(messages))
            .await
            .ok()?;
        let after_compaction = self
            .count_tokens(session_id, &without_usage(&after))
            .await
            .ok()?;
        Some(TokenCounts {
            current,
            after_compaction,
        })
    }

    /// 经计量服务对一份完整消息列表计量；计量服务不可用或计量失败时返回错误码。
    async fn count_tokens(
        &self,
        session_id: &SessionId,
        messages: &[Message],
    ) -> Result<u64, &'static str> {
        let model = self
            .resolve_model(session_id)
            .await
            .ok_or("model_unavailable")?;
        let meter = self
            .run
            .get::<ContextTokenMeterService>()
            .map_err(|_| "meter_unavailable")?;
        let messages = messages.to_vec();
        meter
            .call(move |service, _| {
                service
                    .api
                    .get_token(session_id, &messages, &[], &model, true)
            })
            .map_err(|_| "token_estimate_failed")?
            .map_err(|_| "token_estimate_failed")
    }

    /// `session-management/compact/completed` 订阅处理器：丢弃该会话的预备作用域并进入生成冷却。
    /// 会话标识来自事件外层。
    ///
    /// 压缩提交后消息前缀已经变了，预备摘要不再适用。冷却期内不预生成：压缩完成后同一轮内
    /// 到达的轮次开始（工具循环的下一段迭代、续推）不会立刻为刚压缩过的上下文再生成一份，
    /// 冷却结束后由下一次轮次开始重新检测。
    pub fn on_compaction_completed(&self, session_id: &SessionId) {
        let config = PrepareConfig::from_env();
        let mut store = self.store();
        Self::discard_scope(&mut store, session_id, &"compaction_completed", &config);
    }

    /// `session.closed` 订阅处理器：删除该会话的预备作用域并取消在途生成。
    pub fn on_session_closed(&self, session_id: &SessionId) {
        if let Some(scope) = self.store().remove(session_id) {
            scope.cancellation.cancel();
        }
    }

    fn store(&self) -> std::sync::MutexGuard<'_, PrepareStore> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn session_messages(&self, session_id: &SessionId) -> Option<Vec<Message>> {
        let session = self.run.get::<SessionService>().ok()?;
        session
            .call(|service, _| service.api.get_session_messages(session_id, None))
            .ok()?
            .ok()
            .map(|view| view.messages)
    }

    /// 自动压缩是否启用及其阈值，与自动压缩插件同一口径；窗口取不到时返回错误码。
    async fn auto_compact_config(
        &self,
        session_id: &SessionId,
    ) -> Result<AutoCompaction, &'static str> {
        let (model, window) = self
            .resolve_model_and_window(session_id)
            .await
            .ok_or("window_unavailable")?;
        let window = match window {
            Some(window) if window > 0 => window,
            _ => {
                let meter = self
                    .run
                    .get::<ContextTokenMeterService>()
                    .map_err(|_| "meter_unavailable")?;
                meter
                    .call(|service, _| {
                        service
                            .api
                            .get_effective_context_window_size(session_id, &model)
                    })
                    .map_err(|_| "window_unavailable")?
                    .map_err(|_| "window_unavailable")?
                    .context_window
            }
        };
        // 设置服务可得时叠加用户全局配置（`autoCompactEnabled` / `autoCompactThrd`），与自动压缩
        // 插件同一口径。
        // TODO(compact-prepare): 轮次开始阶段通知不带工作目录，这里只能按进程的当前工作目录
        // 绑定工作区；进程工作目录与用户会话的工作目录不一致时，读到的项目配置可能不是该会话的。
        let config = AutoCompactConfig::from_env();
        let config = match self.settings.as_ref() {
            Some(settings) => {
                let directory = std::env::current_dir().map_err(|_| "cwd_unavailable")?;
                match read_user_settings(settings, &directory).await {
                    Some(user) => config.with_user(user),
                    None => config,
                }
            }
            None => config,
        };
        Ok(AutoCompaction {
            enabled: config.auto_enabled && !config.disabled,
            threshold: config.thresholds(window).auto_compact,
        })
    }

    /// 该会话是否为子代理会话：以会话的父子关系为准，带父会话的会话由主会话派生。
    ///
    /// 会话服务不可用或查询失败时按非子代理处理；随后的消息读取同样会失败，本轮不会预生成。
    async fn session_is_subagent(&self, session_id: &SessionId) -> bool {
        let Ok(session) = self.run.get::<SessionService>() else {
            return false;
        };
        session
            .call_async(move |service, _| async move { service.api.get_session(session_id).await })
            .await
            .ok()
            .and_then(|response| response.ok())
            .is_some_and(|response| response.info.parent_type == Some(ParentType::Parent))
    }

    async fn resolve_model(&self, session_id: &SessionId) -> Option<ModelRef> {
        self.resolve_model_and_window(session_id)
            .await
            .map(|(model, _)| model)
    }

    /// 通过模型运行时的会话作用域解析模型与窗口，步骤与自动压缩插件的 `query_resolved_model` 相同。
    async fn resolve_model_and_window(
        &self,
        session_id: &SessionId,
    ) -> Option<(ModelRef, Option<u64>)> {
        let service = self.run.get::<LlmRuntimeService>().ok()?;
        let context = model_call_context(session_id);
        let scope_context = context.clone();
        service
            .call_async(|service, _| async move {
                let api = service.bind(context, None).ok()?;
                let window = SessionModelFallback::Initial
                    .scope(&scope_context, api.model_context_window(None))
                    .await;
                match window {
                    Ok(window) => Some((window.model, Some(u64::from(window.context_window)))),
                    Err(_) => {
                        let prepared = SessionModelFallback::Initial
                            .scope(&scope_context, api.prepare_call(None, None))
                            .await
                            .ok()?;
                        let window = prepared
                            .model_info
                            .capabilities
                            .context_window
                            .filter(|window| *window > 0);
                        Some((prepared.model_info.model.clone(), window.map(u64::from)))
                    }
                }
            })
            .await
            .ok()
            .flatten()
    }
}

/// 一次后台生成的结局，决定日志的级别；失败只记错误种类，`Engine` 变体的正文不进日志。
enum GenerationOutcome {
    Ready,
    Aborted,
    Failed(&'static str),
}

/// 一次后台预生成任务：不持有状态锁跨 `.await`，结束时按代次比对后写入结果。
struct GenerationTask {
    run: PluginRunContext,
    store: Arc<Mutex<PrepareStore>>,
    permits: Arc<Semaphore>,
    session_id: SessionId,
    generation: u64,
    cancellation: CancellationToken,
    model: ModelRef,
    config: PrepareConfig,
}

impl GenerationTask {
    async fn run(self) {
        let started = Instant::now();
        let Ok(_permit) = self.permits.acquire().await else {
            return;
        };
        // TODO(compact-prepare): 生成期间的用户取消信号未接入，后台任务只响应作用域失效时的取消。
        let request = CompactRequest {
            operation_id: uuid::Uuid::new_v4().to_string(),
            trigger: CompactTrigger::Auto,
            custom_instructions: None,
            message_id: None,
            direction: None,
            model: self.model.clone(),
            deadline: Instant::now() + self.config.timeout,
            cancellation: self.cancellation.clone(),
        };
        let outcome = match self.run.get::<CompactService>() {
            Ok(compact) => {
                let session_id = self.session_id.clone();
                compact
                    .call_async(|service, _| async move {
                        service.api.generate_summary(&session_id, request).await
                    })
                    .await
                    .unwrap_or(Err(CompactError::Engine(COMPACT_UNAVAILABLE.to_owned())))
            }
            Err(_) => Err(CompactError::Engine(COMPACT_UNAVAILABLE.to_owned())),
        };
        let outcome = if self.cancellation.is_cancelled() {
            Err(CompactError::Aborted)
        } else {
            outcome
        };
        let reported = match &outcome {
            Ok(_) => GenerationOutcome::Ready,
            Err(CompactError::Aborted) => GenerationOutcome::Aborted,
            Err(error) => GenerationOutcome::Failed(compact_error_kind(error)),
        };
        let applied = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .record_generation_outcome(
                &self.session_id,
                self.generation,
                outcome,
                self.config.cooldown,
            );
        // 结果没有被采用（作用域已被替换或清理）时，这次生成不再对应任何作用域，不记日志。
        if applied {
            self.report(reported, started.elapsed());
        }
    }

    /// 把一次后台生成的结局写进日志：摘要就绪是流程事件，失败是错误，中止只进调试日志。
    fn report(&self, outcome: GenerationOutcome, elapsed: Duration) {
        let elapsed_ms = elapsed.as_millis() as u64;
        match outcome {
            GenerationOutcome::Ready => {
                agent_telemetry::event!(
                    Info,
                    "compact_prepare_summary_ready",
                    session_id = &self.session_id,
                );
                tracing::info!(
                    target: LOG_TARGET,
                    session_id = %self.session_id,
                    elapsed_ms,
                    "compact_prepare_summary_ready"
                )
            }
            // 作用域失效（会话关闭、压缩完成、作用域数超限）会中止在途生成，属于正常流程。
            GenerationOutcome::Aborted => {
                agent_telemetry::event!(
                    Debug,
                    "compact_prepare_generation_aborted",
                    session_id = &self.session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %self.session_id,
                    elapsed_ms,
                    "compact_prepare_generation_aborted"
                )
            }
            GenerationOutcome::Failed(error_kind) => {
                agent_telemetry::event!(
                    Warn,
                    "compact_prepare_generation_failed",
                    session_id = &self.session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %self.session_id,
                    elapsed_ms,
                    error_kind,
                    cooldown_ms = self.config.cooldown.as_millis() as u64,
                    "compact_prepare_generation_failed"
                )
            }
        }
    }
}

/// 入参消息里最后一个压缩边界的消息标识；没有边界时为空。
fn last_boundary_id(messages: &[Message]) -> Option<MessageId> {
    messages
        .iter()
        .rev()
        .find(|message| matches!(message, Message::CompactBoundary(_)))
        .map(|message| message.head().id.clone())
}

/// 已就绪的摘要是否已超过存活时长 `ttl`；生成中的作用域还没有完成时间，不会过期。
fn expired(scope: &PrepareScope, now: Instant, ttl: Duration) -> Option<MissReason> {
    match &scope.state {
        ScopeState::Ready { completed_at, .. } if now.duration_since(*completed_at) >= ttl => {
            Some(MissReason::Expired)
        }
        _ => None,
    }
}

/// 两个插件的业务调用上下文：主体为插件名，超时 5 秒。
fn model_call_context(session_id: &SessionId) -> core_contracts::CallContext {
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut context = core_contracts::CallContext::new(
        core_contracts::RequestId::new(request_id.clone()),
        core_contracts::TraceId::new(request_id),
        Instant::now() + Duration::from_secs(5),
        core_contracts::SubjectId::new("compact-prepare"),
    );
    context.session_id = Some(session_id.clone());
    context
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_prepare/prepare.rs"]
mod tests;
