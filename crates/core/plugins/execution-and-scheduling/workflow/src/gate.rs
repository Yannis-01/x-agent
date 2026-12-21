//! 脚本放行门控：命名脚本与预批准直接放行，其余经审批端口询问。
//!
//! 免询问规则绑定"脚本路径 + 内容哈希"两者：只记路径会把"同路径换内容"误放行。
//! 询问结果落成规则由审批方负责；本模块只做判定与"审查后是否被替换"的比对。

/// 一次脚本审查的身份：路径 + 内容哈希。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScriptIdentity {
    /// 脚本路径（规范化后的展示形式由调用方决定）。
    pub path: String,
    /// 脚本内容的哈希（算法由调用方决定，比较时逐字相等）。
    pub hash: String,
}

impl ScriptIdentity {
    /// 用路径与内容哈希构造身份。
    pub fn new(path: impl Into<String>, hash: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            hash: hash.into(),
        }
    }
}

/// 一条免询问规则：路径与内容哈希都必须一致。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScriptRule {
    /// 脚本路径。
    pub path: String,
    /// 审查时的内容哈希。
    pub hash: String,
}

impl ScriptRule {
    /// 用路径与哈希构造规则。
    pub fn new(path: impl Into<String>, hash: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            hash: hash.into(),
        }
    }

    /// 该规则是否覆盖这份脚本身份。
    pub fn allows(&self, identity: &ScriptIdentity) -> bool {
        self.path == identity.path && self.hash == identity.hash
    }
}

/// 放行询问端口；真实实现接权限/审批服务槽。
pub trait ApprovalPort: Send + Sync {
    /// 询问用户是否放行；`Ok(true)` 放行，`Ok(false)` 或错误都按拒绝处理。
    fn ask(&self, identity: &ScriptIdentity) -> Result<bool, String>;
}

/// 门控结论。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GateDecision {
    /// 放行。
    Allow,
    /// 拒绝。
    Deny,
}

/// 判定一次启动是否放行。
///
/// 放行条件按序：命名脚本 / 命中免询问规则 / 审批端口放行。没有审批端口时
/// 未命中前两条一律拒绝——不默认放行。
pub fn decide(
    named: bool,
    rules: &[ScriptRule],
    identity: &ScriptIdentity,
    approval: Option<&dyn ApprovalPort>,
) -> GateDecision {
    if named || rules.iter().any(|rule| rule.allows(identity)) {
        return GateDecision::Allow;
    }
    match approval {
        None => GateDecision::Deny,
        Some(port) => match port.ask(identity) {
            Ok(true) => GateDecision::Allow,
            Ok(false) | Err(_) => GateDecision::Deny,
        },
    }
}

/// 审查之后重读脚本：路径或哈希任一变化都视为被替换。
pub fn unchanged(reviewed: &ScriptIdentity, current: &ScriptIdentity) -> bool {
    reviewed == current
}
