//! The `Skill` tool: one model-facing tool over skills and prompt commands.
//!
//! Design (Agent-extension Command §36): commands and skills share a single
//! tool (`Skill`, `SKILL_TOOL_NAME`). The model reads the available assets and
//! their descriptions from the context injection, which is re-evaluated for
//! every request, then calls the tool by name. The tool description itself
//! names no asset (see `describe`).
//!
//! A name shared by a skill and a command is settled the same way for the
//! listing and for this tool: by the slash registry, which keeps the handler
//! registered first. Without a registry the tool falls back to "command wins".
//!
//! This module keeps to the tool itself so it can be unit-tested directly; the
//! registration with the Tool Runtime lives in the `registration` submodule.

use cordis_plugin_sdk::sdk::PropertyContextExt;
use permission_contracts::ApplyRunPermissionRules;
use serde_json::{Value, json};
use skill_command_contracts::{
    Caller, CommandCatalogService, ExtensionError, SkillCatalogService, SlashCommandOrigin,
    SlashCommandRegistryService,
};
use std::sync::Arc;
use tool_execution_contracts::{ToolExecutionMode, ToolName, ToolRuntimeError};

use crate::search::{Document, SKILL_SEARCH_TOOL_NAME};

/// `SKILL_TOOL_NAME` from the design.
pub const SKILL_TOOL_NAME: &str = "Skill";

/// Argument schema the model sees: `{ "name": "<skill-or-command>" }`.
pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {
                "type": "string",
                "description": "Skill or command to load, exactly as named in the list of available extensions in the conversation context (e.g. `code-review` or `team:fix`)."
            }
        },
        "required": ["name"],
        "additionalProperties": false
    })
}

/// What the tool can serve: the catalogues and the slash registry, each optional.
///
/// A source given here is used as it is. The slash registry is published after
/// the skill plugin mounts, and so is a command catalog the host mounts
/// separately; for those the skill plugin hands the tool its context instead
/// ([`Sources::looking_up_later`]) and they are looked up among the published
/// services on every call. The command catalog the skill plugin publishes
/// itself is given to the tool directly ([`Sources::with_commands`]).
#[derive(Clone, Default)]
pub struct Sources {
    /// The skill catalog; `None` when the server has none.
    pub skills: Option<SkillCatalogService>,
    /// The command catalog; `None` when the server has none.
    pub commands: Option<CommandCatalogService>,
    /// Same-name arbitration shared with the context listing. When present it
    /// decides whether a shared name loads the skill or the command.
    pub registry: Option<SlashCommandRegistryService>,
    /// Where the sources that are published later are looked up.
    context: Option<cordis_plugin_sdk::Context>,
}

impl Sources {
    /// Sources that are all known at construction: a missing one is `None`.
    pub fn new(
        skills: Option<SkillCatalogService>,
        commands: Option<CommandCatalogService>,
        registry: Option<SlashCommandRegistryService>,
    ) -> Self {
        Self {
            skills,
            commands,
            registry,
            context: None,
        }
    }

    /// Whether neither catalog is present.
    pub fn is_empty(&self) -> bool {
        let current = self.at_call_time();
        current.skills.is_none() && current.commands.is_none()
    }

    /// Sources whose command catalog and slash registry are looked up on every
    /// call, in the published services of `context`. The skill catalog is the
    /// skill plugin's own and is added with [`Self::with_skills`].
    pub fn looking_up_later(context: cordis_plugin_sdk::Context) -> Self {
        Self {
            skills: None,
            commands: None,
            registry: None,
            context: Some(context),
        }
    }

    /// Sets the skill catalog, the one the skill plugin publishes.
    pub fn with_skills(mut self, skills: SkillCatalogService) -> Self {
        self.skills = Some(skills);
        self
    }

    /// Sets the command catalog.
    pub fn with_commands(mut self, commands: CommandCatalogService) -> Self {
        self.commands = Some(commands);
        self
    }

    /// Sets the slash registry that settles a name shared by a skill and a command.
    pub fn with_registry(mut self, registry: SlashCommandRegistryService) -> Self {
        self.registry = Some(registry);
        self
    }

    /// The sources as they are at call time: the ones given at construction,
    /// plus the ones published since.
    ///
    /// One call settles a shared name, loads and searches against this one
    /// snapshot, so the command catalog cannot appear or disappear in the
    /// middle of it.
    pub fn at_call_time(&self) -> Self {
        Self {
            skills: self.skills.clone(),
            commands: self.commands.clone().or_else(|| published(&self.context)),
            registry: self.registry.clone().or_else(|| published(&self.context)),
            context: None,
        }
    }
}

/// A service of type `S` among the ones published in `context`, if there is one.
fn published<S>(context: &Option<cordis_plugin_sdk::Context>) -> Option<S>
where
    S: cordis_plugin_sdk::Service + Clone,
{
    context
        .as_ref()?
        .reflect()
        .get::<S>(cordis_plugin_sdk::ServiceVisibility::Published)
        .ok()
        .flatten()
        .map(|service| (*service).clone())
}

/// Tool description: a fixed instruction. It deliberately does NOT list the
/// available skills and commands.
///
/// The description is produced once, at registration, while a call resolves
/// the name against the catalogues as they are at call time. Listing the
/// assets here would let the two drift apart: after a same-named asset is
/// replaced, the model would pick a name from the stale description and
/// receive a different body. The listing lives in the context injection
/// (`extension-context`), which is re-evaluated for every request, so the
/// model always sees the current assets and their descriptions there.
pub fn describe() -> String {
    String::from(
        "Load a skill or prompt command by name and follow its instructions. \
         Pass the exact name as it appears in the list of available extensions \
         in the conversation context, or as returned by the skill_search tool. \
         That list only holds the frequently used extensions; call skill_search \
         to find any other skill or command by task keywords first.",
    )
}

/// Which side owns a name shared by a skill and a command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Skill,
    Command,
    /// The registry holds no record for the name, so neither side is known
    /// to own it and the catalogues decide with a fallback between them.
    Unassigned,
}

/// Decide the owner of a name the way the context listing does.
///
/// The listing comes from the slash registry, which keeps whichever handler
/// registered first, so the tool must load the same side. The registry records
/// the origin each registration was filed under, and that record is the single
/// source of truth here. It is not inferred from the description text: a skill
/// and a command may share a description, and a description can change on its
/// own, both of which would make a description comparison pick the wrong side.
///
/// A record is kept even after the asset behind it is deleted, until the next
/// synchroniser pass. While it stands it is honoured: a name recorded as a
/// command is loaded from the command catalogue only, so a deleted command
/// reports "not found" instead of silently returning a same-named skill's
/// body, which is not what the listing showed.
///
/// A name the registry does not hold (for example a disabled skill, which is
/// not registered) is left to the catalogues, which report the precise reason.
///
/// Without a registry the tool keeps its own rule: a command wins.
fn owner_of(sources: &Sources, name: &str) -> Owner {
    if sources.skills.is_none() {
        return Owner::Command;
    }
    if sources.commands.is_none() {
        return Owner::Skill;
    }
    // Without a registry nothing records which side owns a name, so no side
    // is known to own it. The catalogues then decide, command catalogue first
    // with a fallback to the skill catalogue: that is the tool's own rule
    // ("a command wins") when no listing says otherwise.
    let Some(registry) = &sources.registry else {
        return Owner::Unassigned;
    };
    match registry.origin_of(name) {
        Some(skill_command_contracts::SlashCommandOrigin::Skill) => Owner::Skill,
        Some(skill_command_contracts::SlashCommandOrigin::Command) => Owner::Command,
        // Not registered, or registered by another plugin whose assets the
        // tool does not serve: no side is known to own the name.
        _ => Owner::Unassigned,
    }
}

/// Resolve `name` to a definition from the skill and command catalogues, for the
/// model. The catalogues refuse what the model may not call: a skill in the
/// `user-only` state, for example.
///
/// The Skill tool is called from the model's turn and has no working directory of
/// its own, so the catalogues look in the process working directory. The hooks in
/// the frontmatter are registered on `session_id` when it is known.
fn resolve(
    sources: &Sources,
    name: &str,
    session_id: Option<&str>,
) -> Result<Loaded, ExtensionError> {
    // 命令目录和斜杠注册表可能晚于技能插件挂载，按调用时刻的来源解析。
    let sources = sources.at_call_time();
    let sources = &sources;
    let not_found = || Err(ExtensionError::NotFound(name.to_owned()));
    match owner_of(sources, name) {
        // The name is a command's: only the command catalogue may answer, and
        // whatever it says is returned as is. Falling through to the skill
        // catalogue here would hand back a same-named skill's body once the
        // command is deleted, while the listing still shows the command.
        Owner::Command => match &sources.commands {
            Some(commands) => commands
                .load_for_session(name, Caller::Model, None, session_id)
                .map(IntoLoaded::into_loaded),
            None => not_found(),
        },
        // The name is a skill's, for the same reason.
        Owner::Skill => match &sources.skills {
            Some(skills) => skills
                .load_for_session(name, Caller::Model, None, session_id)
                .map(IntoLoaded::into_loaded),
            None => not_found(),
        },
        // No side is known to own the name: the catalogues decide, with the
        // command catalogue first and a fallback to the skill catalogue only
        // on an explicit "not found". Any other failure is returned as is.
        Owner::Unassigned => match &sources.commands {
            Some(commands) => {
                match commands.load_for_session(name, Caller::Model, None, session_id) {
                    Ok(definition) => Ok(IntoLoaded::into_loaded(definition)),
                    Err(ExtensionError::NotFound(_)) => match &sources.skills {
                        Some(skills) => skills
                            .load_for_session(name, Caller::Model, None, session_id)
                            .map(IntoLoaded::into_loaded),
                        None => not_found(),
                    },
                    Err(error) => Err(error),
                }
            }
            None => match &sources.skills {
                Some(skills) => skills
                    .load_for_session(name, Caller::Model, None, session_id)
                    .map(IntoLoaded::into_loaded),
                None => not_found(),
            },
        },
    }
}

/// Map a catalogue error onto the tool-runtime error surface the kernel
/// branches on. An unknown name is a model mistake (InvalidInput); a
/// disabled asset or one the model may not call is a policy refusal
/// (Execution). `InvalidInput.name` is always the tool, never the asset, so
/// the kernel can route on it.
fn to_runtime_error(error: ExtensionError) -> ToolRuntimeError {
    let tool = ToolName::new(SKILL_TOOL_NAME).expect("SKILL_TOOL_NAME is a valid tool name");
    match error {
        ExtensionError::Invalid(_, detail) => ToolRuntimeError::InvalidInput { name: tool, detail },
        ExtensionError::NotFound(asset) => ToolRuntimeError::InvalidInput {
            name: tool,
            detail: format!("{asset} is not an available skill or command"),
        },
        ExtensionError::Disabled(asset) => ToolRuntimeError::Execution {
            detail: format!("{asset} is disabled"),
        },
        ExtensionError::NotInvocable(asset, _) => ToolRuntimeError::Execution {
            detail: format!("{asset} is not available to the model"),
        },
        other => ToolRuntimeError::Execution {
            detail: other.to_string(),
        },
    }
}

/// A loaded asset as the tool hands it back: the body, the shell its inline
/// commands run in, and the directory they run from.
pub struct Loaded {
    /// The body of the skill or command.
    pub content: String,
    /// The shell the frontmatter asks for; bash when it does not say.
    pub shell: codeagent_extension_assets::Shell,
    /// The directory of the asset. Relative paths in it are resolved from here.
    pub directory: std::path::PathBuf,
    /// The tools the asset withholds from the model while it is followed.
    pub disallowed_tools: Vec<String>,
    /// The tools the asset lets run without asking while it is followed.
    pub allowed_tools: Vec<String>,
}

/// Both catalogues hand back a definition; this is the part the tool uses.
trait IntoLoaded {
    fn into_loaded(self) -> Loaded;
}

impl IntoLoaded for skill_command_contracts::SkillDefinition {
    fn into_loaded(self) -> Loaded {
        Loaded {
            shell: self
                .summary
                .fields
                .policy
                .shell
                .unwrap_or(codeagent_extension_assets::Shell::Bash),
            content: self.content,
            directory: self.directory,
            disallowed_tools: self.summary.fields.policy.disallowed_tools,
            allowed_tools: self.summary.fields.policy.allowed_tools,
        }
    }
}

impl IntoLoaded for skill_command_contracts::CommandDefinition {
    fn into_loaded(self) -> Loaded {
        Loaded {
            shell: self
                .summary
                .fields
                .policy
                .shell
                .unwrap_or(codeagent_extension_assets::Shell::Bash),
            content: self.content,
            directory: self.directory,
            disallowed_tools: self.summary.fields.policy.disallowed_tools,
            allowed_tools: self.summary.fields.policy.allowed_tools,
        }
    }
}

/// Everything the executor needs, captured by the registration.
#[derive(Clone)]
pub struct SkillTool {
    sources: Sources,
    /// Runs the inline commands of a loaded asset. Without it the body is
    /// returned as it is written.
    inline: Option<Arc<skill_command_contracts::InlineShell>>,
    /// 查找运行级规则服务的上下文；权限插件未挂载时技能声明的规则不生效。
    context: Option<cordis_plugin_sdk::Context>,
}

impl SkillTool {
    /// Creates the tool over the given skill and command sources.
    pub fn new(sources: Sources) -> Self {
        Self {
            sources,
            inline: None,
            context: None,
        }
    }

    /// 查找运行级规则服务；不调用时技能的 `allowed-tools` 不生效。
    pub fn with_run_rules(mut self, context: Option<cordis_plugin_sdk::Context>) -> Self {
        self.context = context;
        self
    }

    /// Run the inline commands of a loaded asset before its body reaches the model.
    pub fn with_inline(mut self, inline: skill_command_contracts::InlineShell) -> Self {
        self.inline = Some(Arc::new(inline));
        self
    }

    /// `(name, description, input_schema)` for `ToolDefinition::new`.
    ///
    /// The description does not depend on the catalogues, so the result is
    /// the same for every `SkillTool` whatever sources it was built with.
    pub fn schema(&self) -> (String, String, Value) {
        (SKILL_TOOL_NAME.to_owned(), describe(), input_schema())
    }

    /// Loading a prompt is a read; it does not touch shared state, so calls
    /// may run in parallel with other tools.
    pub fn execution_mode(&self, _arguments: &Value) -> ToolExecutionMode {
        ToolExecutionMode::Parallel
    }

    /// Run one call. The body is returned as text so the model reads it as
    /// instructions to follow. The hooks in the frontmatter of the loaded asset
    /// are registered on `session_id`; they are skipped when it is `None`.
    pub fn execute(
        &self,
        arguments: &Value,
        session_id: Option<&str>,
    ) -> Result<String, ToolRuntimeError> {
        self.load(arguments, session_id)
            .map(|loaded| loaded.content)
    }

    /// Run one call and hand back the loaded asset, before its inline commands
    /// run. [`Self::execute`] is this method followed by keeping only the body.
    ///
    /// Loading registers the tools the asset withholds (`disallowed-tools`) for
    /// the rest of the run that is following it, when `session_id` is given.
    pub fn load(
        &self,
        arguments: &Value,
        session_id: Option<&str>,
    ) -> Result<Loaded, ToolRuntimeError> {
        let name = arguments
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| ToolRuntimeError::InvalidInput {
                name: ToolName::new(SKILL_TOOL_NAME).expect("SKILL_TOOL_NAME is a valid tool name"),
                detail: "argument `name` must be a non-empty string".to_owned(),
            })?;
        match resolve(&self.sources, name, session_id) {
            Ok(loaded) => {
                // The tools the asset withholds from the model are removed from the
                // remaining model requests of the run that is following it.
                if let Some(session_id) = session_id {
                    skill_command_contracts::tool_policy::restrict(
                        session_id,
                        skill_command_contracts::tool_policy::Scope::CurrentRun,
                        &loaded.disallowed_tools,
                    );
                }
                // 记下这次使用：模型加载了这个技能或命令。一分钟内重复加载只记一次。
                codeagent_extension_assets::usage::record_usage(name);
                // TODO(其他模块)：技能的 `model`、`effort`、`context`、`agent` 等字段在模型
                // 加载技能后应当生效，等对话运行时和子代理模块提供对应的能力后在这里应用。
                // `allowed-tools` 和 `disallowed-tools` 已经生效，见 [`Self::load`] 和
                // [`Self::register_run_rules`]。
                // 文件头里的 `hooks` 已经生效：它随加载登记到了会话上。正文里的
                // 内联命令由插件的执行入口在 `expand` 里执行。
                Ok(loaded)
            }
            Err(error) => Err(to_runtime_error(error)),
        }
    }
}

impl SkillTool {
    /// 把加载的资产声明的工具规则登记到这次运行上。
    ///
    /// `allowed-tools` 登记为允许规则：列出的工具在这次运行里免确认。`disallowed-tools`
    /// 里带有参数条件的写法登记为拒绝规则；只有工具名的写法已经由工具清单剔除处理，
    /// 不重复登记。权限插件没有挂载时什么都不做。
    pub async fn register_run_rules(
        &self,
        loaded: &Loaded,
        session_id: Option<&str>,
        run_id: Option<&str>,
    ) {
        let (Some(context), Some(session_id), Some(run_id)) = (&self.context, session_id, run_id)
        else {
            return;
        };
        let (allow, deny) = skill_command_contracts::tool_policy::permission_rules(
            &loaded.allowed_tools,
            &loaded.disallowed_tools,
        );
        let rules = permission_contracts::RunPermissionRules {
            session: session_id.to_owned(),
            run: run_id.to_owned(),
            allow,
            deny,
        };
        if rules.allow.is_empty() && rules.deny.is_empty() {
            return;
        }
        let count = rules.allow.len() + rules.deny.len();
        // The permission plugin publishes its service in its own scope. A plain
        // `get` does not find it there, so look the service up among the
        // published ones, the way the hook and shell services are looked up.
        let Some(service) = context
            .reflect()
            .get::<permission_contracts::RunPermissionRulesService>(
                cordis_plugin_sdk::ServiceVisibility::Published,
            )
            .ok()
            .flatten()
        else {
            agent_telemetry::event!(
                Warn,
                "the permission plugin is not mounted; the tool rules of the asset were not registered",
            );
            tracing::warn!(
                rules = count,
                "the permission plugin is not mounted; the tool rules of the asset were not registered"
            );
            return;
        };
        match service.apply_run_permission_rules(rules).await {
            Ok(receipt) if receipt.skipped == 0 => {}
            Ok(receipt) => {
                agent_telemetry::event!(
                    Warn,
                    "some tool rules of the asset are written incorrectly and were skipped",
                );
                tracing::warn!(
                    rules = count,
                    applied = receipt.applied,
                    skipped = receipt.skipped,
                    "some tool rules of the asset are written incorrectly and were skipped"
                )
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "the tool rules of the asset could not be registered",
                );
                tracing::warn!(
                    rules = count,
                    "error.type" = "rule_registration",
                    "the tool rules of the asset could not be registered"
                )
            }
        }
    }

    /// Run the inline commands of a loaded asset and return its body with
    /// their output in place of the commands. Without an executor, or when
    /// the body has no inline command, the body is returned unchanged.
    pub async fn expand(
        &self,
        loaded: Loaded,
        session_id: Option<&str>,
    ) -> Result<String, ToolRuntimeError> {
        let Some(inline) = &self.inline else {
            return Ok(loaded.content);
        };
        inline
            .expand(&loaded.content, loaded.shell, &loaded.directory, session_id)
            .await
            .map_err(|error| ToolRuntimeError::Execution {
                detail: error.to_string(),
            })
    }
}

/// The `skill_search` tool: discovers skills and commands by task keywords.
///
/// It reads the catalogues on every call, so newly added skills are found
/// without a reload. Only what the model may call is searchable, and a name
/// shared by a skill and a command is settled the way [`Sources`] settles it
/// for the `Skill` tool: by the registry when there is one, command first
/// otherwise.
#[derive(Clone)]
pub struct SkillSearchTool {
    sources: Sources,
}

impl SkillSearchTool {
    /// 用给定的技能和命令来源创建搜索工具。搜索时从这些来源读取当前
    /// 可供模型调用的项目。
    pub fn new(sources: Sources) -> Self {
        Self { sources }
    }

    /// `(name, description, input_schema)` for `ToolDefinition::new`.
    pub fn schema(&self) -> (String, String, Value) {
        (
            SKILL_SEARCH_TOOL_NAME.to_owned(),
            crate::search::describe_for_model(),
            crate::search::input_schema(),
        )
    }

    /// Searching is a read; it may run in parallel with other tools.
    pub fn execution_mode(&self, _arguments: &Value) -> ToolExecutionMode {
        ToolExecutionMode::Parallel
    }

    /// The documents the model can search right now.
    ///
    /// Every extension the model may call is searchable, whether or not it is
    /// part of the context listing: the listing only holds the frequently used
    /// ones, and the others are found through this search.
    fn documents(&self) -> Vec<Document> {
        // 命令目录和斜杠注册表可能晚于技能插件挂载，按调用时刻的来源搜索。
        let sources = self.sources.at_call_time();
        let sources = &sources;
        let mut documents = Vec::new();
        if let Some(commands) = &sources.commands {
            for command in commands.list().unwrap_or_default() {
                if !command.invocable_by_model() {
                    continue;
                }
                let skill_wins = sources.registry.as_ref().is_some_and(|registry| {
                    registry.origin_of(&command.name) == Some(SlashCommandOrigin::Skill)
                });
                if !skill_wins {
                    documents.push(Document {
                        name: command.name,
                        description: command.description,
                        when_to_use: None,
                    });
                }
            }
        }
        if let Some(skills) = &sources.skills {
            // A conditional skill that is not activated yet is not searchable.
            for skill in skills.list_available().unwrap_or_default() {
                if !skill.invocable_by_model() {
                    continue;
                }
                // Without a registry a command wins a shared name, so a skill that
                // shares its name with a listed command is not searchable.
                let command_wins = sources.registry.as_ref().is_some_and(|registry| {
                    registry.origin_of(&skill.name) == Some(SlashCommandOrigin::Command)
                }) || (sources.registry.as_ref().is_none()
                    && documents.iter().any(|document| document.name == skill.name));
                if !command_wins {
                    documents.push(Document {
                        name: skill.name,
                        description: skill.description,
                        when_to_use: skill.when_to_use,
                    });
                }
            }
        }
        documents
    }

    /// Run one call and return the text the model reads.
    pub fn execute(&self, arguments: &Value) -> Result<String, ToolRuntimeError> {
        let tool = ToolName::new(SKILL_SEARCH_TOOL_NAME)?;
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .ok_or_else(|| ToolRuntimeError::InvalidInput {
                name: tool.clone(),
                detail: "argument `query` must be a non-empty string".to_owned(),
            })?;
        let top_k = match arguments.get("top_k") {
            None => crate::search::DEFAULT_TOP_K,
            Some(value) => value
                .as_u64()
                .filter(|top_k| *top_k > 0)
                .map(|top_k| top_k as usize)
                .ok_or_else(|| ToolRuntimeError::InvalidInput {
                    name: tool,
                    detail: "argument `top_k` must be a positive number".to_owned(),
                })?,
        };
        Ok(crate::search::search(&self.documents(), query, top_k).render())
    }
}

mod registration;
pub use registration::{
    SkillToolConfig, build_definition, build_search_definition, output_descriptor, register,
    register_with_inline,
};

#[cfg(test)]
#[path = "../tests/unit/skill_tool.rs"]
mod tests;
