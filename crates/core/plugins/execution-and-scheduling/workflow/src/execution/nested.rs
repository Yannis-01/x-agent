//! 文件型嵌套子运行：把 `subWorkflow` 的脚本路径解析到发现根并执行一层。
//!
//! 路径只允许绝对路径或相对某个发现根的路径；相对当前工作目录的隐式查找被拒绝，
//! 避免脚本用 `subWorkflow` 绕过发现根的可见范围。子运行深度固定为 1，因此它内部
//! 再调 `subWorkflow` 会被拒绝。

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use crate::workflow::contract::validate;
use crate::workflow::execution::admission::Quota;
use crate::workflow::execution::sandbox::{
    AgentDispatcher, ExecutionConfig, SubWorkflowRequest, SubWorkflowRunner, execute_with_config,
};

/// 从发现根读取脚本并在 depth=1 上执行的嵌套端口。
pub struct FileSubWorkflowRunner {
    /// 子运行派发子代理用的端口。
    dispatcher: Arc<dyn AgentDispatcher>,
    /// 允许解析相对路径的根目录，按给定顺序查找。
    roots: Vec<PathBuf>,
    /// 子运行使用的配额。
    quota: Quota,
}

impl FileSubWorkflowRunner {
    /// 用派发端口、根目录与配额构造端口。
    pub fn new(dispatcher: Arc<dyn AgentDispatcher>, roots: Vec<PathBuf>, quota: Quota) -> Self {
        Self {
            dispatcher,
            roots,
            quota,
        }
    }

    /// 解析脚本路径：绝对路径必须是文件；相对路径只在发现根下查找。
    fn locate(&self, script_path: &str) -> Option<PathBuf> {
        let candidate = PathBuf::from(script_path);
        if candidate.is_absolute() {
            return candidate.is_file().then_some(candidate);
        }
        self.roots
            .iter()
            .map(|root| root.join(&candidate))
            .find(|path| path.is_file())
    }
}

impl SubWorkflowRunner for FileSubWorkflowRunner {
    fn run(&self, request: SubWorkflowRequest) -> Result<Value, String> {
        let path = self
            .locate(&request.script_path)
            .ok_or_else(|| "the script path could not be read".to_owned())?;
        let source = std::fs::read_to_string(&path)
            .map_err(|_| "the script path could not be read".to_owned())?;
        validate(&source).map_err(|_| "the nested script is not a valid workflow".to_owned())?;
        let args_json = serde_json::to_string(&request.args).unwrap_or_else(|_| "null".to_owned());
        let config = ExecutionConfig {
            quota: self.quota,
            depth: 1,
            sub_workflows: None,
            args_json,
            reuse: Vec::new(),
            caller: None,
        };
        execute_with_config(&source, Arc::clone(&self.dispatcher), config)
            .map(|outcome| outcome.result)
            .map_err(|error| error.to_string())
    }
}
