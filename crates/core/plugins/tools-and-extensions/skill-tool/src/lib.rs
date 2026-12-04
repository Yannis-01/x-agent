//! Skill 工具插件。
//!
//! Registers the single `Skill` tool with the Tool Runtime so the model can
//! load skills and prompt commands by name. The Tool Runtime itself is owned
//! by another plugin; this crate only depends on its contract and registers
//! into it. Skills and commands come from their respective catalogue services
//! when those are mounted.

mod plugin;
mod skill_tool;

pub use skill_tool::{SKILL_TOOL_NAME, SkillTool, Sources, describe};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, SkillToolConfig, SkillToolPlugin, build_definition, output_descriptor,
    register,
};
