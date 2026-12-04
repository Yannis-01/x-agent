//! 规则匹配器：工具级匹配、命令内容匹配、文件路径内容匹配，以及一个参考用的字段匹配。
use super::parse_permission_command::invokes_cmd;
use super::preprocess_permission_command::{
    CommandShell, match_command_pattern, match_file_path_pattern, split_permission_command,
};
use crate::contracts::{permission::*, permission_rules::*};
use serde_json::Value;
use std::sync::Arc;

/// 内置匹配器加上通过 Cordis 单独声明的匹配器。
pub struct GetPermissionRuleMatcherWithDefaults {
    extensions: Arc<dyn GetPermissionRuleMatcher>,
}
impl GetPermissionRuleMatcherWithDefaults {
    /// 内置匹配器之外的匹配器通过传入的接口查询。
    pub fn new(extensions: Arc<dyn GetPermissionRuleMatcher>) -> Self {
        Self { extensions }
    }
}
impl GetPermissionRuleMatcher for GetPermissionRuleMatcherWithDefaults {
    fn get_permission_rule_matcher<'a>(
        &'a self,
        id: &'a str,
    ) -> PermissionFuture<'a, Arc<dyn RuleMatcher>> {
        Box::pin(async move {
            match id {
                "tool_name_equals" => Ok(Arc::new(ToolNameEquals) as Arc<dyn RuleMatcher>),
                "command_content" => Ok(Arc::new(CommandContent) as Arc<dyn RuleMatcher>),
                "file_path_content" => Ok(Arc::new(FilePathContent) as Arc<dyn RuleMatcher>),
                "command_invokes_cmd" => Ok(Arc::new(CommandInvokesCmd) as Arc<dyn RuleMatcher>),
                "input_field_equals" => Ok(Arc::new(InputFieldEquals) as Arc<dyn RuleMatcher>),
                _ => self.extensions.get_permission_rule_matcher(id).await,
            }
        })
    }
}
fn invalid() -> PermissionError {
    PermissionError::InvalidRequest("invalid rule matcher parameters".into())
}
fn compiled(spec: &RuleSpec, schema: &str, payload: Value) -> CompiledRule {
    CompiledRule {
        spec: spec.clone(),
        compiled_schema: schema.into(),
        payload,
    }
}
fn shell_of(tool: &str) -> Option<CommandShell> {
    match tool {
        "Bash" => Some(CommandShell::Bash),
        "PowerShell" => Some(CommandShell::PowerShell),
        _ => None,
    }
}

/// 工具级匹配。Bash 和 PowerShell 的工具级允许规则不能放行任何调用，必须使用内容级规则。
pub struct ToolNameEquals;
impl RuleMatcher for ToolNameEquals {
    fn descriptor(&self) -> MatcherDescriptor {
        MatcherDescriptor {
            matcher_id: "tool_name_equals".into(),
            compiled_schema: "tool-name/v1".into(),
        }
    }
    fn compile<'a>(&'a self, spec: &'a RuleSpec) -> PermissionFuture<'a, CompiledRule> {
        Box::pin(async move {
            if spec.matcher_id != "tool_name_equals"
                || spec
                    .parameters
                    .get("name")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
            {
                return Err(invalid());
            }
            Ok(compiled(spec, "tool-name/v1", spec.parameters.clone()))
        })
    }
    fn evaluate<'a>(
        &'a self,
        rule: &'a CompiledRule,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, bool> {
        Box::pin(async move {
            if rule.compiled_schema != "tool-name/v1" {
                return Err(PermissionError::MatcherIncompatible);
            }
            let name = rule
                .payload
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            let blocked =
                matches!(name, "Bash" | "PowerShell") && rule.spec.behavior == DecisionVote::Allow;
            Ok(!blocked && eval.request.tool_name == name)
        })
    }
}

/// 命令内容匹配：从 input 里取 command，拆成子命令后逐条匹配。
pub struct CommandContent;
impl RuleMatcher for CommandContent {
    fn descriptor(&self) -> MatcherDescriptor {
        MatcherDescriptor {
            matcher_id: "command_content".into(),
            compiled_schema: "command-content/v1".into(),
        }
    }
    fn compile<'a>(&'a self, spec: &'a RuleSpec) -> PermissionFuture<'a, CompiledRule> {
        Box::pin(async move {
            let tool = spec
                .parameters
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            let _ = spec
                .parameters
                .get("pattern")
                .and_then(Value::as_str)
                .filter(|p| !p.trim().is_empty())
                .ok_or_else(invalid)?;
            shell_of(tool).ok_or_else(invalid)?;
            Ok(compiled(
                spec,
                "command-content/v1",
                spec.parameters.clone(),
            ))
        })
    }
    fn evaluate<'a>(
        &'a self,
        rule: &'a CompiledRule,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, bool> {
        Box::pin(async move {
            if rule.compiled_schema != "command-content/v1" {
                return Err(PermissionError::MatcherIncompatible);
            }
            let tool = rule
                .payload
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            if eval.request.tool_name != tool {
                return Ok(false);
            }
            let shell = shell_of(tool).ok_or_else(invalid)?;
            let pattern = rule
                .payload
                .get("pattern")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            let Some(command) = eval.request.input.get("command").and_then(Value::as_str) else {
                // 没有命令内容时无法匹配内容级规则。
                return Ok(false);
            };
            Ok(split_permission_command(command, shell)
                .iter()
                .any(|sub| match_command_pattern(pattern, sub, shell)))
        })
    }
}

/// 文件路径内容匹配：从 input 里取 file_path，按路径模式匹配。
pub struct FilePathContent;
impl RuleMatcher for FilePathContent {
    fn descriptor(&self) -> MatcherDescriptor {
        MatcherDescriptor {
            matcher_id: "file_path_content".into(),
            compiled_schema: "file-path/v1".into(),
        }
    }
    fn compile<'a>(&'a self, spec: &'a RuleSpec) -> PermissionFuture<'a, CompiledRule> {
        Box::pin(async move {
            let tool = spec
                .parameters
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            let _ = spec
                .parameters
                .get("pattern")
                .and_then(Value::as_str)
                .filter(|p| !p.trim().is_empty())
                .ok_or_else(invalid)?;
            if tool.is_empty() {
                return Err(invalid());
            }
            Ok(compiled(spec, "file-path/v1", spec.parameters.clone()))
        })
    }
    fn evaluate<'a>(
        &'a self,
        rule: &'a CompiledRule,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, bool> {
        Box::pin(async move {
            if rule.compiled_schema != "file-path/v1" {
                return Err(PermissionError::MatcherIncompatible);
            }
            let tool = rule
                .payload
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            if eval.request.tool_name != tool {
                return Ok(false);
            }
            let pattern = rule
                .payload
                .get("pattern")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            // Read、Write、Edit 的路径参数叫 file_path，Glob、Grep 的叫 path。
            let Some(path) = eval
                .request
                .input
                .get("file_path")
                .or_else(|| eval.request.input.get("path"))
                .and_then(Value::as_str)
            else {
                return Ok(false);
            };
            Ok(match_file_path_pattern(pattern, path))
        })
    }
}

/// 识别命令位置的 cmd 调用，包括嵌套在 bash -c、powershell -Command 等里面的多层调用。
pub struct CommandInvokesCmd;
impl RuleMatcher for CommandInvokesCmd {
    fn descriptor(&self) -> MatcherDescriptor {
        MatcherDescriptor {
            matcher_id: "command_invokes_cmd".into(),
            compiled_schema: "command-invokes-cmd/v1".into(),
        }
    }
    fn compile<'a>(&'a self, spec: &'a RuleSpec) -> PermissionFuture<'a, CompiledRule> {
        Box::pin(async move {
            let tool = spec
                .parameters
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            shell_of(tool).ok_or_else(invalid)?;
            Ok(compiled(
                spec,
                "command-invokes-cmd/v1",
                spec.parameters.clone(),
            ))
        })
    }
    fn evaluate<'a>(
        &'a self,
        rule: &'a CompiledRule,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, bool> {
        Box::pin(async move {
            if rule.compiled_schema != "command-invokes-cmd/v1" {
                return Err(PermissionError::MatcherIncompatible);
            }
            let tool = rule
                .payload
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            if eval.request.tool_name != tool {
                return Ok(false);
            }
            let shell = shell_of(tool).ok_or_else(invalid)?;
            let Some(command) = eval.request.input.get("command").and_then(Value::as_str) else {
                return Ok(false);
            };
            Ok(invokes_cmd(command, shell))
        })
    }
}

/// 按 JSON 顶层字段等值匹配，保留作扩展示例。
pub struct InputFieldEquals;
impl RuleMatcher for InputFieldEquals {
    fn descriptor(&self) -> MatcherDescriptor {
        MatcherDescriptor {
            matcher_id: "input_field_equals".into(),
            compiled_schema: "input-field/v1".into(),
        }
    }
    fn compile<'a>(&'a self, spec: &'a RuleSpec) -> PermissionFuture<'a, CompiledRule> {
        Box::pin(async move {
            if spec.matcher_id != "input_field_equals"
                || spec
                    .parameters
                    .get("field")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                || spec.parameters.get("equals").is_none()
            {
                return Err(invalid());
            }
            Ok(compiled(spec, "input-field/v1", spec.parameters.clone()))
        })
    }
    fn evaluate<'a>(
        &'a self,
        rule: &'a CompiledRule,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, bool> {
        Box::pin(async move {
            if rule.compiled_schema != "input-field/v1" {
                return Err(PermissionError::MatcherIncompatible);
            }
            let field = rule
                .payload
                .get("field")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            let expected = rule.payload.get("equals").ok_or_else(invalid)?;
            Ok(eval.request.input.get(field) == Some(expected))
        })
    }
}
