//! 权限判断的编排：系统白名单 → 规则判断 → 无路径只读放行 → 权限模式 → 路径安全，返回允许、拒绝或询问。
use super::{
    check_path_in_working_directory::WorkingDirectories,
    check_permission_path_safety::{check_permission_path_safety, is_cd_git_combination},
    check_system_permission_whitelist::check_system_permission_whitelist, config::PermissionConfig,
    get_permission_check_rules::get_permission_check_rules,
};
use crate::contracts::permission::*;
use serde_json::Value;
use std::{path::Path, sync::Arc};

/// 权限判断的编排：只负责调用顺序和传递结果，不直接引用规则模块和具体模式。
pub struct EvaluatePermission {
    /// 查询可用权限模式。
    modes: Arc<dyn GetPermissionMode>,
    /// 取得本次使用的可选检查项；规则是其中一个检查项。
    policies: Arc<dyn GetPermissionCheckRules>,
    /// 会话权限状态的接口，实现由本插件的 SessionPermissionMode 提供。
    sessions: Arc<dyn ManageSessionPermissionMode>,
    /// 编排配置。
    config: PermissionConfig,
    /// 派发结论改写事件的上下文；没有时跳过改写。
    rewrite_context: Option<cordis_plugin_sdk::Context>,
    /// 派发退出 plan 模式拦截事件的上下文；没有时直接放行。
    plan_mode_exit_context: Option<cordis_plugin_sdk::Context>,
    /// 工具插件登记的权限豁免表；没有登记表时所有工具都进入权限判断。
    exempt_tools: Option<Arc<dyn permission_contracts::ManagePermissionExemptTools>>,
}

/// 一次判断最终由哪一层给出结论。只用于诊断日志，不参与判断。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DecisionSource {
    SystemWhitelist,
    Rules,
    ReadOnlyWithoutPath,
    Mode,
    PathSafety,
}

impl DecisionSource {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::SystemWhitelist => "system_whitelist",
            Self::Rules => "rules",
            Self::ReadOnlyWithoutPath => "read_only_without_path",
            Self::Mode => "mode",
            Self::PathSafety => "path_safety",
        }
    }
}

/// 一次判断的结论和它的来源，供事件入口写诊断日志。
#[derive(Clone, Debug)]
pub(crate) struct DecisionSummary {
    /// 最终生效的结论：原始结论经 permission.evaluate.decision 改写后得到。
    pub(crate) decision: PermissionDecision,
    /// 权限插件四层编排得出的原始结论，用于诊断日志区分改写前后的结论。
    pub(crate) original_decision: PermissionDecision,
    pub(crate) source: DecisionSource,
    pub(crate) rule_vote: DecisionVote,
    pub(crate) mode_id: String,
    /// 本次判断使用的调用资料；结论改写事件按它定位这次调用。
    pub(crate) request: FrozenToolCall,
}

impl EvaluatePermission {
    /// 创建编排器。
    pub fn new(
        modes: Arc<dyn GetPermissionMode>,
        policies: Arc<dyn GetPermissionCheckRules>,
        sessions: Arc<dyn ManageSessionPermissionMode>,
        config: PermissionConfig,
    ) -> Self {
        let rewrite_context = config.decision_rewrite_context.clone();
        let plan_mode_exit_context = config.plan_mode_exit_context.clone();
        Self {
            modes,
            policies,
            sessions,
            config,
            rewrite_context,
            plan_mode_exit_context,
            exempt_tools: None,
        }
    }

    /// 接入工具插件登记的豁免表；权限判断前按调用资料查表，命中则跳过判断。
    pub fn with_exempt_tools(
        mut self,
        exempt_tools: Arc<dyn permission_contracts::ManagePermissionExemptTools>,
    ) -> Self {
        self.exempt_tools = Some(exempt_tools);
        self
    }

    /// 这次调用登记的工具是否豁免权限判断；没有登记表时一律不豁免。
    pub(crate) fn is_tool_exempt(&self, source: &tool_execution_contracts::ToolSourceId, name: &str) -> bool {
        self.exempt_tools.as_ref().is_some_and(|registry| {
            tool_execution_contracts::ToolName::new(name)
                .is_ok_and(|name| registry.is_exempt(source, &name))
        })
    }

    /// 退出 plan 模式拦截事件的派发上下文。
    pub(crate) fn plan_exit_context(&self) -> Option<&cordis_plugin_sdk::Context> {
        self.plan_mode_exit_context.as_ref()
    }

    /// 根据本次调用资料和插件自己管理的会话权限状态，返回允许、拒绝或需要确认。
    pub async fn evaluate_permission(
        &self,
        request: FrozenToolCall,
    ) -> Result<PermissionDecision, PermissionError> {
        self.evaluate_permission_with_source(request)
            .await
            .map(|summary| summary.decision)
    }

    /// 与 [Self::evaluate_permission] 相同，另外给出结论由哪一层做出。
    pub(crate) async fn evaluate_permission_with_source(
        &self,
        request: FrozenToolCall,
    ) -> Result<DecisionSummary, PermissionError> {
        let summary = self.evaluate_permission_core(request).await?;
        let original_decision = summary.decision.clone();
        let decision = self
            .rewrite_decision(summary.decision, &summary.request)
            .await?;
        Ok(DecisionSummary {
            decision,
            original_decision,
            ..summary
        })
    }

    /// 不含结论改写的四层编排；改写由 [Self::evaluate_permission_with_source] 统一应用。
    async fn evaluate_permission_core(
        &self,
        mut request: FrozenToolCall,
    ) -> Result<DecisionSummary, PermissionError> {
        // TODO(权限事件生命周期)：上游超时/取消如何传入并影响评估，待真实事件契约确认。
        // 1. 按 sessionId 从本插件的状态表取得会话权限状态（当前模式、工作目录等）。
        let session = self
            .sessions
            .get_session_permission_mode(request.scope.session.clone())
            .await?;
        let mode_id = session.binding.mode_id.clone();
        // 2. 找到当前模式，并检查状态格式和可用性。
        let mode = self
            .modes
            .get_permission_mode(&session.binding.mode_id)
            .await?;
        if mode.descriptor().state_schema != session.binding.state_schema {
            return Err(PermissionError::ModeStateIncompatible);
        }
        if !mode.is_available(&session).await? {
            return Err(PermissionError::ModeUnavailable(session.binding.mode_id));
        }
        // 工具声明的目标路径可能是相对路径，工具自己按会话的工作目录解析；这里按同一个目录补全，
        // 否则会被当成相对于服务端进程所在的目录，工作目录内的文件就被误判为目录外。
        if let Some(path) = request
            .input
            .get("resolvedFilePath")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            && Path::new(path).is_relative()
            && let Some(directory) = &session.session_paths.working_directory
        {
            request.input["resolvedFilePath"] =
                Value::String(directory.join(path).to_string_lossy().into_owned());
        }
        // 3. 读取工具输入里的读写标记和文件路径。
        let read_only = request
            .input
            .get("isReadOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut reasons = Vec::new();
        // 4. 第 0 步：系统白名单。命中时直接允许，不再执行后面的判断。
        if let Some(path) = request
            .input
            .get("resolvedFilePath")
            .and_then(Value::as_str)
            .filter(|p| !p.trim().is_empty())
            .map(Path::new)
            && let Some(entry) = check_system_permission_whitelist(
                path,
                read_only,
                &session.session_paths,
                &self.config.whitelist_directories,
            )
        {
            let decision = PermissionDecision::Allow {
                reasons: vec![format!("system whitelist matched: {}", entry.label())],
            };
            return Ok(DecisionSummary {
                decision: decision.clone(),
                original_decision: decision,
                source: DecisionSource::SystemWhitelist,
                rule_vote: DecisionVote::Abstain,
                mode_id,
                request: request.clone(),
            });
        }
        // 5. 取得本次使用的检查项。
        let policies =
            get_permission_check_rules(self.policies.as_ref(), &self.config.required_policies)
                .await?;
        // 6. 组装本次判断的上下文：调用资料、会话状态和路径判断能力。
        let directories = self.working_directories(&session).await;
        let mut eval = Evaluation {
            request: request.clone(),
            session: session.clone(),
            rule_outcome: DecisionVote::Abstain,
            paths: Arc::new(directories.clone()),
        };
        // 7. 第 1 步：规则判断，得到结果 A。一期只有规则这一个检查项；没有检查项时结果为询问。
        let rule_result = match policies.first() {
            Some(policy) => policy.evaluate(&eval).await?,
            None => VoteWithReason {
                vote: DecisionVote::Ask,
                reason: "no rule check is configured".into(),
            },
        };
        eval.rule_outcome = rule_result.vote;
        reasons.push(format!("rules: {}", rule_result.reason));
        // 规则已经拒绝时立即返回，不执行模式判断和路径安全检查。
        if eval.rule_outcome == DecisionVote::Deny {
            let decision = PermissionDecision::Deny {
                reasons,
                code: Some(permission_contracts::denial_code::RULE.to_owned()),
            };
            return Ok(DecisionSummary {
                decision: decision.clone(),
                original_decision: decision,
                source: DecisionSource::Rules,
                rule_vote: DecisionVote::Deny,
                mode_id,
                request: request.clone(),
            });
        }
        // 没有目标路径的只读调用不访问任何文件，不是文件操作，与当前权限模式无关：
        // 规则没有拒绝时直接允许，不再交给模式判断。显式的拒绝规则在上面已经生效；
        // 内置的 cd+git 组合否决是针对命令的拒绝类检查，在这里先于放行执行。
        if read_only
            && !has_resolved_file_path(&request)
            && !cd_git_command_denied(&request, &directories)
        {
            let decision = PermissionDecision::Allow {
                reasons: vec![format!(
                    "rules: {}; read-only call without a target path is not a file operation",
                    rule_result.reason
                )],
            };
            return Ok(DecisionSummary {
                decision: decision.clone(),
                original_decision: decision,
                source: DecisionSource::ReadOnlyWithoutPath,
                rule_vote: eval.rule_outcome,
                mode_id,
                request: request.clone(),
            });
        }
        // 8. 第 2 步：当前权限模式根据结果 A 做出决策，得到结果 B。
        let mode_result = mode.evaluate_permission_mode(&eval).await?;
        reasons.push(format!("mode: {}", mode_result.reason));
        // 9. 第 3 步：路径安全检查，得到最终结果。
        // 当前模式不限定目录时，路径安全检查只保留显式配置的拒绝规则。
        let final_result = check_permission_path_safety(
            mode_result.vote,
            &eval,
            &policies,
            &directories,
            mode.confines_to_working_directories(),
        )
        .await?;
        if final_result.vote != mode_result.vote {
            reasons.push(format!("path safety: {}", final_result.reason));
        }
        // 10. 返回三态结果；询问时的展示内容在事件接入后按真实资料补齐。
        // TODO(权限返回映射)：Ask 的展示内容需结合真实事件资料补齐，当前为通用文案。
        let source = if final_result.vote != mode_result.vote {
            DecisionSource::PathSafety
        } else {
            DecisionSource::Mode
        };
        let decision = match final_result.vote {
            DecisionVote::Allow => PermissionDecision::Allow { reasons },
            DecisionVote::Deny => {
                let code = denial_code(source, &reasons).to_owned();
                PermissionDecision::Deny {
                    reasons,
                    code: Some(code),
                }
            }
            // 非交互式启动没有可以实时答复的调用方，需要确认的操作直接拒绝，不发起询问。
            DecisionVote::Ask | DecisionVote::Abstain if !self.config.interactive => {
                reasons.push("non-interactive launch denies asks".into());
                PermissionDecision::Deny {
                    reasons,
                    code: Some(permission_contracts::denial_code::NON_INTERACTIVE.to_owned()),
                }
            }
            DecisionVote::Ask | DecisionVote::Abstain => PermissionDecision::Ask(AskDetails {
                title: "Confirm tool execution".into(),
                message: "This operation requires your approval.".into(),
                details: Value::Null,
                reasons,
            }),
        };
        Ok(DecisionSummary {
            decision: decision.clone(),
            original_decision: decision,
            source,
            rule_vote: eval.rule_outcome,
            mode_id,
            request: eval.request.clone(),
        })
    }

    /// 把原始结论交给 permission.evaluate.decision 的监听器改写；没有上下文时原样返回。
    async fn rewrite_decision(
        &self,
        decision: PermissionDecision,
        call: &FrozenToolCall,
    ) -> Result<PermissionDecision, PermissionError> {
        let Some(context) = &self.rewrite_context else {
            return Ok(decision);
        };
        super::decision_rewrite::rewrite(context, call, &decision)
            .await
            .map_err(|_| {
                PermissionError::InvalidRequest("permission decision rewrite failed".into())
            })
    }

    // 组装当前会话的允许目录：工作目录、原始工作目录，以及配置里该工作目录的额外目录。
    // 插件配置里的 additional_directories 是备用值，测试或未挂载配置模块时使用。
    /// 会话当前的权限状态快照。
    pub async fn session_snapshot(
        &self,
        session_id: &str,
    ) -> Result<SessionSnapshot, PermissionError> {
        self.sessions
            .get_session_permission_mode(session_id.to_owned())
            .await
    }

    /// 会话允许操作的目录：工作目录、原始工作目录和额外目录。
    pub async fn working_directories(&self, session: &SessionSnapshot) -> WorkingDirectories {
        let mut directories = Vec::new();
        if let Some(directory) = &session.session_paths.working_directory {
            directories.push(directory.clone());
        }
        if let Some(directory) = &session.session_paths.original_working_directory {
            directories.push(directory.clone());
        }
        if let Some(reader) = &self.config.settings_reader {
            let settings = reader
                .read_permission_settings(session.session_paths.working_directory.as_deref())
                .await;
            if let Ok(settings) = settings {
                // 对该会话移除的配置目录不再计入。
                if let Some(sessions) = &self.config.session_additional_directories {
                    directories.extend(
                        settings
                            .additional_directories
                            .into_iter()
                            .filter(|directory| {
                                !sessions.is_excluded(&session.session_id, directory)
                            }),
                    );
                } else {
                    directories.extend(settings.additional_directories);
                }
            }
        }
        directories.extend(self.config.additional_directories.iter().cloned());
        // 只对当前会话生效的目录由权限插件自己保存，会话结束后清除。
        if let Some(sessions) = &self.config.session_additional_directories {
            directories.extend(sessions.get(&session.session_id));
        }
        WorkingDirectories::new(directories)
    }
}

/// 按拒绝来源映射稳定分类码。auto 模式分类器的两种拒绝在来源上仍属于模式层，
/// 通过模式给出的原因文本区分；文本与 `auto_mode.rs` 中导出的常量保持一致。
fn denial_code(source: DecisionSource, reasons: &[String]) -> &'static str {
    use crate::permission_modes::CLASSIFIER_UNAVAILABLE_DENY;
    use permission_contracts::denial_code;
    match source {
        DecisionSource::SystemWhitelist | DecisionSource::Rules => denial_code::RULE,
        DecisionSource::ReadOnlyWithoutPath => denial_code::MODE,
        DecisionSource::PathSafety => denial_code::PATH_SAFETY,
        DecisionSource::Mode => {
            let mode_text = reasons
                .iter()
                .find_map(|reason| reason.strip_prefix("mode: "));
            match mode_text {
                Some(text) if text == "auto mode classifier denied the operation" => {
                    denial_code::AUTO_CLASSIFIER
                }
                Some(text) if text == CLASSIFIER_UNAVAILABLE_DENY => {
                    denial_code::AUTO_CLASSIFIER_UNAVAILABLE
                }
                _ => denial_code::MODE,
            }
        }
    }
}

/// 调用资料里是否带有工具声明的目标路径；没有路径的调用不针对任何文件。
fn has_resolved_file_path(request: &FrozenToolCall) -> bool {
    request
        .input
        .get("resolvedFilePath")
        .and_then(Value::as_str)
        .is_some_and(|path| !path.trim().is_empty())
}

/// 内置的 cd+git 组合否决：先 cd 到允许目录之外、再执行 git 的命令，在所有模式下都拒绝。
fn cd_git_command_denied(request: &FrozenToolCall, directories: &WorkingDirectories) -> bool {
    request.tool_name == "Bash"
        && request
            .input
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|command| is_cd_git_combination(command, directories))
}
