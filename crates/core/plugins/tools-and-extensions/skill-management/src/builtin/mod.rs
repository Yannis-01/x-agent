//! 随程序发布的内置技能。
//!
//! 内置技能的名称由设计确定，一共 9 个。每个内置技能是本目录下的一个模块：名称、
//! 描述和各项属性写在模块里，正文放在源码旁的 `bundled` 目录，编译时嵌入程序。
//!
//! 技能插件启动时用 [`BuiltinRegistry`] 登记它们：常规的内置技能用
//! [`BuiltinSkills::register_startup`] 登记；有条件的内置技能用
//! [`BuiltinSkills::register_conditional`] 登记，条件满足之前对调用方不可见。
//! `loop` 要求定时运行没有被关闭，`schedule` 要求策略 `allow_remote_sessions`
//! 允许使用远程会话。
//!
//! 登记之后，内置技能以“内置”来源进入技能目录：
//!
//! - 技能清单接口默认不列出内置技能，带 `includeBundled=true` 时才列出；
//! - 文件允许用户调用的内置技能可以用 `/名称` 或它的别名调用；
//! - 模型可以通过 Skill 工具加载它们；仅限显式调用的技能不出现在给模型的清单里。
//!
//! 内置技能的登记表是进程级的，只在启动时写入，之后只读。

mod batch;
mod debug_log;
mod doctor;
mod keybindings_help;
mod r#loop;
// `remember` 与 `stuck` 和重构前一样保持关闭，只保存定义，不登记。
mod registry;
#[allow(dead_code)]
mod remember;
mod schedule;
mod skillify;
mod slim_permission;
#[allow(dead_code)]
mod stuck;
mod types;
mod update_config;

pub(crate) use registry::cron_disabled_by_environment;
pub use registry::{
    BuiltinRegistry, BuiltinSkillProvider, Condition, CronReader, ExtractError, McpReader,
    POLICY_REMOTE_SESSIONS, PolicyReader, Probes, policies_allow_everything,
};
pub use types::{BuiltinField, BuiltinSkill, ReferenceFile};

use batch::BATCH;
use debug_log::DEBUG;
use doctor::DOCTOR;
use keybindings_help::KEYBINDINGS_HELP;
use r#loop::LOOP;
use schedule::SCHEDULE;
use skillify::SKILLIFY;
use slim_permission::SLIM_PERMISSION_PROMPTS;
use std::path::PathBuf;
use update_config::UPDATE_CONFIG;

/// 内置技能服务在上下文里的名称。它不单独发布，由技能目录持有。
pub const BUILTIN_SKILLS_SERVICE: &str = "codeagent.skill.builtin";

/// 设计时确定的内置技能的名称。
pub const BUNDLED_SKILL_NAMES: [&str; 9] = [
    "batch",
    "debug",
    "doctor",
    "keybindings-help",
    "loop",
    "schedule",
    "skillify",
    "slim-permission-prompts",
    "update-config",
];

/// 启动时登记的常规内置技能。
const STARTUP: [&BuiltinSkill; 7] = [
    &BATCH,
    &DEBUG,
    &DOCTOR,
    &KEYBINDINGS_HELP,
    &SKILLIFY,
    &SLIM_PERMISSION_PROMPTS,
    &UPDATE_CONFIG,
];

/// 有条件的内置技能，以及各自的条件。
const CONDITIONAL: [(&BuiltinSkill, Condition); 2] = [
    (&LOOP, Condition::CronEnabled),
    (&SCHEDULE, Condition::RemoteSessionsAllowed),
];

/// 内置技能：登记、查询和提取参考文件。
pub trait BuiltinSkills: Send + Sync {
    /// 登记一个常规内置技能。
    fn register_startup(&self, skill: &'static BuiltinSkill);

    /// 登记一个有条件的内置技能；条件满足之前它不可见。
    fn register_conditional(&self, condition: Condition, skill: &'static BuiltinSkill);

    /// 按名称或别名取一个当前可用的内置技能；没有这样的技能时为 `None`。
    fn get_builtin_skill(&self, name: &str) -> Option<&'static BuiltinSkill>;

    /// 当前可用的内置技能，按登记的顺序排列。
    fn list_builtins(&self) -> Vec<&'static BuiltinSkill>;

    /// 把一个内置技能的参考文件提取到 `directory` 下，返回每个文件的位置。
    ///
    /// 已经存在的文件保持原样。目录里已经有同名文件时也返回它的位置。路径不能
    /// 向上引用目录，途中不能经过符号链接。
    fn extract_reference_files(
        &self,
        name: &str,
        directory: &std::path::Path,
    ) -> Result<Vec<PathBuf>, ExtractError>;
}

/// 按设计登记全部内置技能：常规的 7 个，加上有条件的 `loop` 和 `schedule`。
pub fn register_all(builtin: &dyn BuiltinSkills) {
    for skill in STARTUP {
        builtin.register_startup(skill);
    }
    for (skill, condition) in CONDITIONAL {
        builtin.register_conditional(condition, skill);
    }
}
