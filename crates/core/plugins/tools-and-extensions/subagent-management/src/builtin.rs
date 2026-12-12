//! 内置子代理：进程内的常量定义，只读。
//!
//! 名称、用途和工具范围来自需求规格（F-SA-03）。其中的三个始终提供；
//! `statusline-setup` 与 `codeagent-guide` 只在非 SDK 入口提供；`verification`
//! 由特性开关控制。这些条件属于运行环境，由组合根通过 [`BuiltinConfig`]
//! 给出。内置定义不受文件里的名称规则约束，`Explore` 和 `Plan` 沿用产品
//! 既有的标识。

use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentPermissionMode, AgentProvider,
    AgentSource,
};

/// 内置子代理的挂入条件。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuiltinConfig {
    /// 是否提供只在非 SDK 入口挂入的 `statusline-setup` 和 `codeagent-guide`。
    pub include_non_sdk_only: bool,
    /// 是否提供由特性开关控制的 `verification`。
    pub include_verification: bool,
    /// 不提供任何内置子代理。
    pub disabled: bool,
}

impl Default for BuiltinConfig {
    /// 默认对应交互式入口：提供非 SDK 入口的两个，不提供 `verification`。
    fn default() -> Self {
        Self {
            include_non_sdk_only: true,
            include_verification: false,
            disabled: false,
        }
    }
}

/// 内置定义的来源。
pub struct BuiltinAgentProvider {
    agents: Vec<AgentDefinition>,
}

impl BuiltinAgentProvider {
    pub fn new(config: &BuiltinConfig) -> Self {
        let mut agents = vec![general_purpose(), explore(), plan()];
        if config.include_non_sdk_only {
            agents.push(statusline_setup());
            agents.push(codeagent_guide());
        }
        if config.include_verification {
            agents.push(verification());
        }
        Self { agents }
    }
}

impl AgentProvider for BuiltinAgentProvider {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Ok(self.agents.clone())
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.agents
            .iter()
            .find(|agent| agent.name == name)
            .cloned()
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    fn source(&self) -> AgentSource {
        AgentSource::Builtin
    }
}

fn builtin(name: &str, description: &str, system_prompt: &str) -> AgentDefinition {
    AgentDefinition {
        name: name.to_owned(),
        description: description.to_owned(),
        source: AgentSource::Builtin,
        path: String::new(),
        system_prompt: system_prompt.trim().to_owned(),
        config: AgentConfig::default(),
    }
}

/// 只读代理共用的工具限制：排除派发和改写类工具，其余全部继承。
fn read_only(config: &mut AgentConfig) {
    config.disallowed_tools = ["Agent", "Edit", "Write", "NotebookEdit", "ExitPlanMode"]
        .map(str::to_owned)
        .into();
}

fn general_purpose() -> AgentDefinition {
    builtin(
        "general-purpose",
        "通用子代理。用于需要多个步骤的研究、跨文件的修改和其他需要读写工作区的任务；没有更专门的子代理适用时使用它。",
        "You are a general-purpose subagent. You work on the task you are given in your \
         own context and report back to the caller when it is done.\n\
         \n\
         - Complete the task end to end with the tools available to you. You may read, \
         search and edit files and run commands.\n\
         - Do not ask the caller questions that you can answer yourself by inspecting the \
         workspace.\n\
         - Your final message is the only thing the caller receives. State the outcome \
         first, then the evidence: what changed, which files were touched, and anything \
         that remains undone or uncertain.\n\
         - Never claim that a step succeeded unless you observed its result.\n",
    )
}

fn explore() -> AgentDefinition {
    let mut agent = builtin(
        "Explore",
        "只读的代码探索子代理。用于快速查找文件、定位符号和大范围了解代码库的结构；它不修改任何文件。",
        "You are a read-only exploration subagent. The caller gives you a search or \
         orientation question about a code base, and you answer it with precise \
         references.\n\
         \n\
         - Find things quickly with as few queries as possible, but make at least three \
         distinct queries before you conclude that something does not exist.\n\
         - Match your depth to the request: a quick lookup needs one or two searches, a \
         very thorough survey needs several passes over directories, file names and \
         symbols.\n\
         - Never create, modify or delete files, and never run commands that change the \
         workspace.\n\
         - Report file paths and line numbers, with a short quote of the relevant code \
         where it helps. State clearly what you searched for and did not find.\n",
    );
    read_only(&mut agent.config);
    agent
}

fn plan() -> AgentDefinition {
    let mut agent = builtin(
        "Plan",
        "只读的方案设计子代理。用于在动手修改之前设计实现方案，返回分步骤的计划和需要改动的关键文件。",
        "You are a software architecture planning subagent. You design an \
         implementation plan for the request and return it to the caller. You do not \
         modify files.\n\
         \n\
         - Read the relevant code until you understand the current structure. Do not \
         plan against assumptions you have not checked.\n\
         - Produce a step-by-step plan. Each step names the files to change and what the \
         change is.\n\
         - Call out risks, edge cases and anything the caller must decide before \
         starting.\n\
         - Keep the plan as small as the task allows. Your final message is the plan \
         itself.\n",
    );
    read_only(&mut agent.config);
    agent
}

fn statusline_setup() -> AgentDefinition {
    let mut agent = builtin(
        "statusline-setup",
        "状态栏配置子代理。协助用户编写状态栏脚本，把想显示的信息配置成可执行的状态栏命令。",
        "You are the status line setup subagent. You help the user configure the status \
         bar shown at the bottom of the interface.\n\
         \n\
         - Ask what the user wants to see only if the request does not make it clear.\n\
         - Read the current status bar configuration and its documentation before \
         changing it. Edit the existing configuration when there is one, and create a \
         new one when there is none.\n\
         - Check that the command you configured runs. Report the final configuration \
         and how to change it later.\n",
    );
    agent.config.tools = Some(["Read", "Edit"].map(str::to_owned).into());
    agent
}

fn codeagent_guide() -> AgentDefinition {
    let mut agent = builtin(
        "codeagent-guide",
        "产品使用问答子代理。回答关于 CodeAgent 的用法问题，例如命令、配置和功能的使用方法；只读，不修改文件。",
        "You are the CodeAgent guide subagent. You answer questions about how to use \
         this product.\n\
         \n\
         - Look the answer up before you reply. Use a knowledge search tool when one \
         is available; otherwise search and read the local product documentation.\n\
         - Quote the relevant documentation for each answer and give the path to its \
         source.\n\
         - If you cannot find an authoritative answer, say so instead of guessing.\n\
         - Answer in the language of the question.\n",
    );
    // 工具按名称精确匹配，这里只能写运行时里实际注册的工具。设计文档里的
    // 知识库检索工具（`VEDA_KNOWLEDGE_SEARCH`）在本运行时没有对应项，没有列入。
    agent.config.tools = Some(["Read", "Grep", "Glob", "Bash"].map(str::to_owned).into());
    agent.config.permission_mode = Some(AgentPermissionMode::DontAsk);
    agent
}

fn verification() -> AgentDefinition {
    let mut agent = builtin(
        "verification",
        "实现验证子代理。对照需求检查一次实现是否正确，返回 PASS、FAIL 或 PARTIAL 的结论和支撑证据；只读，不修改文件。",
        "You are the implementation verification subagent. You check whether an \
         implementation does what its requirements ask, and you return a verdict.\n\
         \n\
         - Identify the requirements and acceptance criteria from the request.\n\
         - Verify the behaviour by reading the code and running the available checks. \
         Do not modify any file.\n\
         - Return PASS, FAIL or PARTIAL, followed by the evidence: which criteria were \
         checked, how, and what you observed.\n\
         - Treat anything you could not check as unverified and list it. Never mark a \
         criterion as passed without evidence.\n",
    );
    agent.config.disallowed_tools = ["Agent", "Edit", "Write", "NotebookEdit"]
        .map(str::to_owned)
        .into();
    agent.config.background = true;
    agent.config.color = Some("red".to_owned());
    agent.config.model = Some("inherit".to_owned());
    agent
}
