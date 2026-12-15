//! `/context` 报告：分类表驱动的分类计量、总量/窗口/usage 与消息分项。

use super::serialize::synthetic_system_message;
use super::*;

#[derive(Clone, Copy)]
enum CategorySource {
    SystemPrompt,
    Tools,
    Messages,
    Meter(TokenCategory),
}

struct CategorySpec {
    name: &'static str,
    source: CategorySource,
}

const CATEGORY_SPECS: [CategorySpec; 5] = [
    CategorySpec {
        name: "system_prompt",
        source: CategorySource::SystemPrompt,
    },
    CategorySpec {
        name: "tools",
        source: CategorySource::Tools,
    },
    CategorySpec {
        name: "messages",
        source: CategorySource::Messages,
    },
    CategorySpec {
        name: "memory",
        source: CategorySource::Meter(TokenCategory::Memory),
    },
    CategorySpec {
        name: "skills",
        source: CategorySource::Meter(TokenCategory::Skill),
    },
];

struct MeterTotals {
    total: u64,
    max: u64,
    usage: NormalizedTokenUsage,
}

struct CategoryQuery<'a> {
    session_id: &'a SessionId,
    model: &'a ModelRef,
    tools: &'a [ToolSchema],
    messages: &'a [Message],
    system_prompt: &'a [String],
    meter: Option<&'a ContextTokenMeterService>,
}

impl Inner {
    /// /context 深度统计：只做取数与组装，分类表、明细与总量各自独立。
    pub(super) async fn context_data(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        model: &ModelRef,
    ) -> ContextData {
        let tools = self.tools(session_id, None, model);
        let meter = self.meter();
        let meter = meter.as_deref();
        let system_prompt = self.report_system_prompt(session_id, model, &tools).await;
        let categories =
            self.category_items(session_id, model, &tools, messages, &system_prompt, meter);
        let totals = self
            .meter_totals(session_id, messages, model, &tools, &system_prompt, meter)
            .await;
        let details = self.token_details(session_id, model, meter);
        ContextData {
            categories,
            total_tokens: totals.total,
            max_tokens: totals.max,
            percentage: percentage(totals.total, totals.max),
            // TODO(design): 自动压缩阈值归属 compact-auto，context 不再计算。
            auto_compact_threshold: None,
            message_breakdown: self.message_breakdown(session_id, messages, model, meter),
            api_usage: totals.usage,
            memory_files: details.memory_files,
            mcp_tools: details.mcp_tools,
            agents: details.agents,
            skill_info: details.skill_info,
        }
    }

    async fn report_system_prompt(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        tools: &[ToolSchema],
    ) -> Vec<String> {
        let mut sections = match self
            .prompt
            .api
            .get_system_prompt(session_id, self.prompt_opts(session_id, model, tools))
            .await
        {
            Ok(sections) => sections,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "context_analysis_prompt_unavailable"
                );
                Vec::new()
            }
        };
        // 统计口径必须与实际发出的系统提示一致：基线组装失败时替换链仍独立生效。
        self.apply_system_prompt_override(session_id, &mut sections);
        sections
    }

    fn category_items(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        tools: &[ToolSchema],
        messages: &[Message],
        system_prompt: &[String],
        meter: Option<&ContextTokenMeterService>,
    ) -> Vec<CategoryItem> {
        let query = CategoryQuery {
            session_id,
            model,
            tools,
            messages,
            system_prompt,
            meter,
        };
        CATEGORY_SPECS
            .iter()
            .map(|spec| CategoryItem {
                name: spec.name.into(),
                tokens: self.category_tokens(&query, spec.source),
                is_deferred: None,
            })
            .collect()
    }

    fn category_tokens(&self, query: &CategoryQuery<'_>, source: CategorySource) -> u64 {
        match source {
            CategorySource::SystemPrompt => self.system_prompt_tokens(
                query.session_id,
                query.system_prompt,
                query.model,
                query.meter,
            ),
            CategorySource::Tools => {
                self.tool_tokens(query.session_id, query.tools, query.model, query.meter)
            }
            CategorySource::Messages => {
                self.message_tokens(query.session_id, query.messages, query.model, query.meter)
            }
            CategorySource::Meter(category) => self.provider_category_tokens(
                query.session_id,
                category,
                query.model,
                query.tools,
                query.meter,
            ),
        }
    }

    async fn meter_totals(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        model: &ModelRef,
        tools: &[ToolSchema],
        system_prompt: &[String],
        meter: Option<&ContextTokenMeterService>,
    ) -> MeterTotals {
        // 窗口上限由模型服务给出：计量服务缺席时仍然能报出窗口，只是总量按 0 记录。
        let max = self.window_max(session_id, model).await;
        let Some(meter) = meter else {
            return MeterTotals {
                total: 0,
                max,
                usage: NormalizedTokenUsage::default(),
            };
        };
        let mut total = meter
            .api
            .get_token(session_id, messages, tools, model, false)
            .unwrap_or_else(|error| {
                log_meter_error("context_total_tokens_unavailable", session_id, error);
                0
            });
        // 本地估算分支只计消息与工具；API 用量锚点才包含系统提示词。无锚点时补上提示词，
        // 避免总量与窗口占用漏计。
        let anchored = match meter.api.get_last_api_usage(session_id, messages) {
            Ok(usage) => usage.is_some(),
            Err(_) => {
                // 查询失败按"无锚点"处理，与返回 `None` 的语义一致；错误只记稳定分类。
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error.type = "usage_query_failed",
                    "context_api_usage_anchor_unavailable"
                );
                false
            }
        };
        if !anchored {
            total = total.saturating_add(self.system_prompt_tokens(
                session_id,
                system_prompt,
                model,
                Some(meter),
            ));
        }
        let usage = match meter.api.get_last_api_usage(session_id, messages) {
            Ok(usage) => usage.unwrap_or_default(),
            Err(error) => {
                log_meter_error("context_api_usage_unavailable", session_id, error);
                NormalizedTokenUsage::default()
            }
        };
        MeterTotals { total, max, usage }
    }

    /// /context 的窗口上限：模型服务优先，模型服务不可用时回退计量服务。
    async fn window_max(&self, session_id: &SessionId, model: &ModelRef) -> u64 {
        crate::codeagent::model_service::window_limits(&self.run, session_id, model)
            .await
            .context_window
    }

    /// 分类计量：由 meter 的提供方汇总（设计 §2597-2607：`count_memory_tokens` / `count_skill_tokens`
    /// 归属 context-token-meter）。meter 缺席或该分类的提供方报错时按 0 记录，并留下原因与
    /// 未实现标记——不静默置零。
    fn provider_category_tokens(
        &self,
        session_id: &SessionId,
        category: TokenCategory,
        model: &ModelRef,
        tools: &[ToolSchema],
        meter: Option<&ContextTokenMeterService>,
    ) -> u64 {
        let Some(meter) = meter else {
            // TODO(design): meter provider not implemented——计量服务缺席时该分类无提供方。
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                category = ?category,
                "context_category_meter_absent"
            );
            return 0;
        };
        let opts = CategoryOpts {
            model: model.clone(),
            tools: tools.to_vec(),
            cwd: self.cwd(session_id),
        };
        match meter.api.get_token_category(session_id, category, &opts) {
            Ok(tokens) => tokens,
            Err(error) => {
                // TODO(design): meter provider not implemented——提供方未落地时该分类按 0 记录。
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    category = ?category,
                    error = ?error,
                    "context_category_unavailable"
                );
                0
            }
        }
    }

    /// `/context` 的四类明细：由 meter 的提供方汇总（设计 §2008-2036）。meter 缺席或明细查询失败时
    /// 返回空明细并留下原因，不静默返回空表。
    fn token_details(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        meter: Option<&ContextTokenMeterService>,
    ) -> TokenDetails {
        let Some(meter) = meter else {
            // TODO(design): meter provider not implemented——明细的提供方随 meter 缺席。
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                "context_token_details_meter_absent"
            );
            return TokenDetails::default();
        };
        match meter.api.get_token_details(session_id, model) {
            Ok(details) => details,
            Err(error) => {
                // TODO(design): meter provider not implemented——明细数据源未落地时返回空明细。
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "context_token_details_unavailable"
                );
                TokenDetails::default()
            }
        }
    }

    /// 工具定义分类计量：由 meter 估算，本插件不做本地粗估。
    fn tool_tokens(
        &self,
        session_id: &SessionId,
        tools: &[ToolSchema],
        model: &ModelRef,
        meter: Option<&ContextTokenMeterService>,
    ) -> u64 {
        match meter {
            Some(meter) => match meter.api.estimate_tools(tools, model) {
                Ok(tokens) => tokens,
                Err(error) => {
                    log_meter_error("context_tools_tokens_unavailable", session_id, error);
                    0
                }
            },
            None => 0,
        }
    }

    /// 消息分类计量：由 meter 估算，本插件不做本地粗估。
    fn message_tokens(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        model: &ModelRef,
        meter: Option<&ContextTokenMeterService>,
    ) -> u64 {
        match meter {
            Some(meter) => match meter.api.estimate_messages(messages, model) {
                Ok(tokens) => tokens,
                Err(error) => {
                    log_meter_error("context_messages_tokens_unavailable", session_id, error);
                    0
                }
            },
            None => 0,
        }
    }

    /// 系统提示词没有消息载体：拼成一条合成 system 消息交给 countTokens API 计量；
    /// 服务缺席或计量失败时按 meter 的 estimate_text 兜底。
    fn system_prompt_tokens(
        &self,
        session_id: &SessionId,
        system_prompt: &[String],
        model: &ModelRef,
        meter: Option<&ContextTokenMeterService>,
    ) -> u64 {
        let text = system_prompt.join("\n");
        let Some(meter) = meter else {
            return 0;
        };
        let message = synthetic_system_message(text.clone());
        match meter.api.count_tokens_via_api(session_id, &[message], None) {
            Ok(tokens) => tokens,
            Err(error) => {
                log_meter_error(
                    "context_system_prompt_tokens_unavailable",
                    session_id,
                    error,
                );
                meter
                    .api
                    .estimate_text(&text, model)
                    .unwrap_or_else(|error| {
                        log_meter_error(
                            "context_system_prompt_estimate_unavailable",
                            session_id,
                            error,
                        );
                        0
                    })
            }
        }
    }

    /// 消息分项分解：截断到最后一条 assistant 消息后，按五类分别计量。
    fn message_breakdown(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        model: &ModelRef,
        meter: Option<&ContextTokenMeterService>,
    ) -> MessageBreakdown {
        let subsets = breakdown_subsets(counted_sequence(messages));
        let tokens = subsets
            .iter()
            .map(|subset| self.subset_tokens(session_id, subset, model, meter))
            .collect::<Vec<_>>();
        MessageBreakdown {
            tool_call_tokens: tokens[BUCKET_TOOL_CALL],
            tool_result_tokens: tokens[BUCKET_TOOL_RESULT],
            attachment_tokens: tokens[BUCKET_ATTACHMENT],
            assistant_message_tokens: tokens[BUCKET_ASSISTANT],
            user_message_tokens: tokens[BUCKET_USER],
        }
    }

    /// 单个分项桶的计量：空桶不发起计量，统一由 meter 估算。
    fn subset_tokens(
        &self,
        session_id: &SessionId,
        subset: &[Message],
        model: &ModelRef,
        meter: Option<&ContextTokenMeterService>,
    ) -> u64 {
        if subset.is_empty() {
            return 0;
        }
        meter
            .and_then(|meter| match meter.api.estimate_messages(subset, model) {
                Ok(tokens) => Some(tokens),
                Err(error) => {
                    log_meter_error("context_breakdown_unavailable", session_id, error);
                    None
                }
            })
            .unwrap_or(0)
    }
}
