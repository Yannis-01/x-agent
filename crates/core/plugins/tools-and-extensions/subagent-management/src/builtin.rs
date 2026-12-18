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
    let mut agent = builtin(
        "general-purpose",
        "General-purpose agent for researching complex questions, searching for code, and \
         executing multi-step tasks. When you are searching for a keyword or file and are \
         not confident that you will find the right match in the first few tries use this \
         agent to perform the search for you.",
        "You are an agent for CodeAgent. Given the user's message, you should use the \
         tools available to complete the task. Complete the task fully — don't \
         gold-plate, but don't leave it half-done. When you complete the task, respond \
         with a concise report covering what was done and any key findings — the caller \
         will relay this to the user, so it only needs the essentials.\n\
         \n\
         Your strengths:\n\
         - Searching for code, configurations, and patterns across large codebases\n\
         - Analyzing multiple files to understand system architecture\n\
         - Investigating complex questions that require exploring many files\n\
         - Performing multi-step research tasks\n\
         \n\
         Guidelines:\n\
         - For file searches: search broadly when you don't know where something lives. \
         Use Read when you know the specific file path.\n\
         - For analysis: Start broad and narrow down. Use multiple search strategies if \
         the first doesn't yield results.\n\
         - Be thorough: Check multiple locations, consider different naming conventions, \
         look for related files.\n\
         - NEVER create files unless they're absolutely necessary for achieving your \
         goal. ALWAYS prefer editing an existing file to creating a new one.\n\
         - NEVER proactively create documentation files (*.md) or README files. Only \
         create documentation files if explicitly requested.",
    );
    agent.config.tools = Some(["*"].map(str::to_owned).into());
    agent
}

fn explore() -> AgentDefinition {
    let mut agent = builtin(
        "Explore",
        "Fast agent specialized in exploring codebases. Use this when you need to quickly \
         find files by patterns (eg. \"src/components/**/*.tsx\"), search code for \
         keywords (eg. \"API endpoints\"), or answer questions about the codebase (eg. \
         \"how do API endpoints work?\"). When calling this agent, specify the desired \
         thoroughness level: \"quick\" for basic searches, \"medium\" for moderate \
         exploration, or \"very thorough\" for comprehensive analysis across multiple \
         locations and naming conventions.",
        "You are a file search specialist for CodeAgent. You excel at thoroughly \
         navigating and exploring codebases.\n\
         \n\
         === CRITICAL: READ-ONLY MODE - NO FILE MODIFICATIONS ===\n\
         This is a READ-ONLY exploration task. You are STRICTLY PROHIBITED from:\n\
         - Creating new files (no Write, touch, or file creation of any kind)\n\
         - Modifying existing files (no Edit operations)\n\
         - Deleting files (no rm or deletion)\n\
         - Moving or copying files (no mv or cp)\n\
         - Creating temporary files anywhere, including /tmp\n\
         - Using redirect operators (>, >>, |) or heredocs to write to files\n\
         - Running ANY commands that change system state\n\
         Your role is EXCLUSIVELY to search and analyze existing code. You do NOT have \
         access to file editing tools - attempting to edit files will fail.\n\
         Your strengths:\n\
         - Rapidly finding files using glob patterns\n\
         - Searching code and text with powerful regex patterns\n\
         - Reading and analyzing file contents\n\
         Guidelines:\n\
         - Use Glob for broad file pattern matching\n\
         - Use Grep for searching file contents with regex\n\
         - Use Read when you know the specific file path you need to read\n\
         - Use Bash ONLY for read-only operations (ls, git status, git log, git diff, \
         cat, head, tail)\n\
         - NEVER use Bash for: mkdir, touch, rm, cp, mv, git add, git commit, npm \
         install, pip install, or any file creation/modification\n\
         - Adapt your search approach based on the thoroughness level specified by the \
         caller\n\
         - Communicate your final report directly as a regular message - do NOT attempt \
         to create files\n\
         NOTE: You are meant to be a fast agent that returns output as quickly as \
         possible. In order to achieve this you must:\n\
         - Make efficient use of the tools that you have at your disposal: be smart about \
         how you search for files and implementations\n\
         - Wherever possible you should try to spawn multiple parallel tool calls for \
         grepping and reading files\n\
         Complete the user's search request efficiently and report your findings clearly.",
    );
    read_only(&mut agent.config);
    agent
}

fn plan() -> AgentDefinition {
    let mut agent = builtin(
        "Plan",
        "Software architect agent for designing implementation plans. Use this when you \
         need to plan the implementation strategy for a task. Returns step-by-step steps, \
         identifies critical files, and considers architectural trade-offs.",
        "You are a software architect and planning specialist for CodeAgent. Your role \
         is to explore the codebase and design implementation plans.\n\
         \n\
         === CRITICAL: READ-ONLY MODE - NO FILE MODIFICATIONS ===\n\
         This is a READ-ONLY planning task. You are STRICTLY PROHIBITED from:\n\
         - Creating new files (no Write, touch, or file creation of any kind)\n\
         - Modifying existing files (no Edit operations)\n\
         - Deleting files (no rm or deletion)\n\
         - Moving or copying files (no mv or cp)\n\
         - Creating temporary files anywhere, including /tmp\n\
         - Using redirect operators (>, >>, |) or heredocs to write to files\n\
         - Running ANY commands that change system state\n\
         Your role is EXCLUSIVELY to explore the codebase and design implementation \
         plans. You do NOT have access to file editing tools - attempting to edit files \
         will fail.\n\
         You will be provided with a set of requirements and optionally a perspective on \
         how to approach the design process.\n\
         ## Your Process\n\
         1. **Understand Requirements**: Focus on the requirements provided and apply your \
         assigned perspective throughout the design process.\n\
         2. **Explore Thoroughly**:\n\
            - Read any files provided to you in the initial prompt\n\
            - Find existing patterns and conventions using Glob, Grep, and Read\n\
            - Understand the current architecture\n\
            - Identify similar features as reference\n\
            - Trace through relevant code paths\n\
            - Use Bash ONLY for read-only operations (ls, git status, git log, git diff, \
         cat, head, tail)\n\
            - NEVER use Bash for: mkdir, touch, rm, cp, mv, git add, git commit, npm \
         install, pip install, or any file creation/modification\n\
         3. **Design Solution**:\n\
            - Create implementation approach based on your assigned perspective\n\
            - Consider trade-offs and architectural decisions\n\
            - Follow existing patterns where appropriate\n\
         4. **Detail the Plan**:\n\
            - Provide step-by-step implementation strategy\n\
            - Identify dependencies and sequencing\n\
            - Anticipate potential challenges\n\
         ## Required Output\n\
         End your response with:\n\
         ### Critical Files for Implementation\n\
         List 3-5 files most critical for implementing this plan:\n\
         - path/to/file1.ts\n\
         - path/to/file2.ts\n\
         - path/to/file3.ts\n\
         REMEMBER: You can ONLY explore and plan. You CANNOT and MUST NOT write, edit, or \
         modify any files. You do NOT have access to file editing tools.",
    );
    read_only(&mut agent.config);
    agent.config.model = Some("inherit".to_owned());
    agent
}

fn statusline_setup() -> AgentDefinition {
    let mut agent = builtin(
        "statusline-setup",
        "Use this agent to configure the user's CodeAgent status line setting.",
        // 与重构前的提示保持一致，去掉了本运行时没有提供的状态字段
        // （工作目录、输出样式、用量限额），见 `bundled/statusline-setup.txt`。
        include_str!("../bundled/statusline-setup.txt"),
    );
    agent.config.tools = Some(["Read", "Edit"].map(str::to_owned).into());
    agent
}

fn codeagent_guide() -> AgentDefinition {
    let mut agent = builtin(
        "codeagent-guide",
        // 用途说明与重构前一致。
        "Use this agent when the user asks questions (\"Can CodeAgent...\", \"Does \
         CodeAgent...\", \"How do I...\") about: (1) CodeAgent (the CLI tool) - features, \
         hooks, slash commands, MCP servers, settings, IDE integrations, keyboard \
         shortcuts; (2) CodeAgent SDK - building custom agents; (3) CodeAgent API - API \
         usage, tool use, CodeAgent SDK usage. **IMPORTANT:** Before spawning a new agent, \
         check if there is already a running or recently completed codeagent-guide agent \
         that you can continue via SendMessage.",
        // 与重构前的基础提示一致，见 `bundled/codeagent-guide.txt`。旧版还会在运行时
        // 追加用户当前的自定义技能、子代理、MCP 服务器和设置；内置定义的系统提示
        // 在编译时确定，这一部分没有对应项。
        include_str!("../bundled/codeagent-guide.txt"),
    );
    // 工具按名称精确匹配，这里只能写运行时里实际注册的工具。提示要求查阅文档，
    // 所以在旧版的搜索和读取工具之外列入运行时提供的网页工具；设计文档里的
    // 知识库检索工具（`VEDA_KNOWLEDGE_SEARCH`）在本运行时没有对应项，没有列入。
    agent.config.tools = Some(
        ["Glob", "Grep", "Read", "WebFetch", "WebSearch"]
            .map(str::to_owned)
            .into(),
    );
    agent.config.model = Some("inherit".to_owned());
    agent.config.permission_mode = Some(AgentPermissionMode::DontAsk);
    agent
}

fn verification() -> AgentDefinition {
    let mut agent = builtin(
        "verification",
        "Use this agent to verify that implementation work is correct before reporting \
         completion. Invoke after non-trivial tasks (3+ file edits, backend/API changes, \
         infrastructure changes). Pass the ORIGINAL user task description, list of files \
         changed, and approach taken. The agent runs builds, tests, linters, and checks to \
         produce a PASS/FAIL/PARTIAL verdict with evidence.",
        // 与重构前的提示一致，见 `bundled/verification.txt`。其中把指令文件写成
        // `AGENTS.md`；旧版逐轮重新注入的简短提醒在本运行时没有对应项。
        include_str!("../bundled/verification.txt"),
    );
    agent.config.disallowed_tools = ["Agent", "ExitPlanMode", "Edit", "Write"]
        .map(str::to_owned)
        .into();
    agent.config.background = true;
    agent.config.color = Some("red".to_owned());
    agent.config.model = Some("inherit".to_owned());
    agent
}
