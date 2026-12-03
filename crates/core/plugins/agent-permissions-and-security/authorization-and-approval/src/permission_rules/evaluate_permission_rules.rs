//! 规则模块作为一个可选检查项接入权限判断：按“进程级 → 工作区级 → 会话级”的顺序取规则并判断。
use super::manage_permission_rules::{ManagePermissionRules, evaluate_permission_rules};
use permission_approval_contracts::permission::*;
use std::sync::Arc;

/// 进程级规则的作用域：整个进程共用一份。
pub fn process_rule_scope() -> EvaluationScope {
    EvaluationScope {
        subject: "*".into(),
        workspace: None,
        session: String::new(),
    }
}

/// 工作区级规则的作用域：同一个工作目录的会话共用一份。
pub fn workspace_rule_scope(directory: &str) -> EvaluationScope {
    EvaluationScope {
        subject: "*".into(),
        workspace: Some(directory.to_owned()),
        session: String::new(),
    }
}

/// 把一次判断用到的三层规则在判断时取齐，避免切换模式或目录时混用。
struct LayeredRuleSnapshot {
    rules: Arc<ManagePermissionRules>,
    load_directory: Option<super::sync_configured_rules::LoadDirectoryHook>,
}

/// 可选的规则检查项；移除此实现不需要修改权限判断主流程。
pub struct EvaluatePermissionRules {
    rules: Arc<ManagePermissionRules>,
    // 工作目录第一次参与判断前调用，用来加载该目录配置里的规则；没有配置时为空。
    load_directory: Option<super::sync_configured_rules::LoadDirectoryHook>,
}

impl EvaluatePermissionRules {
    /// 只使用内存里已有的规则。
    pub fn new(rules: Arc<ManagePermissionRules>) -> Self {
        Self {
            rules,
            load_directory: None,
        }
    }

    /// 工作目录第一次参与判断前先执行这个加载动作。
    pub fn with_load_directory(
        mut self,
        load: super::sync_configured_rules::LoadDirectoryHook,
    ) -> Self {
        self.load_directory = Some(load);
        self
    }
}
impl PermissionPolicy for EvaluatePermissionRules {
    fn descriptor(&self) -> PolicyDescriptor {
        PolicyDescriptor {
            policy_id: "rules".into(),
        }
    }
    fn snapshot<'a>(
        &'a self,
        _: &'a EvaluationScope,
    ) -> PermissionFuture<'a, Arc<dyn PolicySnapshot>> {
        Box::pin(async move {
            Ok(Arc::new(LayeredRuleSnapshot {
                rules: self.rules.clone(),
                load_directory: self.load_directory.clone(),
            }) as Arc<dyn PolicySnapshot>)
        })
    }
}
impl PolicySnapshot for LayeredRuleSnapshot {
    fn evaluate<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            let mut layers = Vec::new();
            layers.push(self.rules.snapshot(process_rule_scope()).await?);
            if let Some(directory) = eval
                .session
                .session_paths
                .working_directory
                .as_deref()
                .and_then(|p| p.to_str())
            {
                // 这个工作目录第一次参与判断时，先把它配置里的规则加载进来。
                if let Some(load) = &self.load_directory {
                    load(directory.to_owned()).await?;
                }
                layers.push(self.rules.snapshot(workspace_rule_scope(directory)).await?);
            }
            layers.push(self.rules.snapshot(eval.request.scope.clone()).await?);
            let refs = layers.iter().map(Arc::as_ref).collect::<Vec<_>>();
            evaluate_permission_rules(&refs, eval).await
        })
    }
}
