//! 内置技能的类型：一个内置技能，以及它的附加字段。
//!
//! 内置技能随程序发布，名称、描述和正文在编译时确定。它与磁盘上的技能相比多出
//! 几项附加字段，见 [`BuiltinField`]。

/// 一份参考文件：相对于提取目录的路径，以及文件的内容。
#[derive(Debug, Eq, PartialEq)]
pub struct ReferenceFile {
    /// 相对于提取目录的路径，使用正斜杠分隔，不能向上引用目录。
    pub path: &'static str,
    /// 文件的内容。
    pub content: &'static str,
}

/// 内置技能的附加字段。
///
/// 带有函数指针，所以不能比较是否相等。
#[derive(Debug, Default)]
pub struct BuiltinField {
    /// 别名：用户和模型也可以用这些名称调用这个技能。
    pub aliases: &'static [&'static str],
    /// 必需的 MCP 服务器：其中任何一个没有连接时，这个技能不可用。
    pub required_mcp: &'static [&'static str],
    /// 仅限显式调用：不出现在给模型的清单里，只在用户或调用方点名时执行。
    pub explicit_invocation_only: bool,
    /// 运行时可见性回调：返回假时，这个技能当前既不列出也不能调用。
    pub visible: Option<fn() -> bool>,
    /// 参考文件：首次调用时才提取到磁盘，见
    /// [`BuiltinSkills::extract_reference_files`](super::BuiltinSkills::extract_reference_files)。
    pub reference_files: &'static [ReferenceFile],
}

/// 一个随程序发布的内置技能。
#[derive(Debug)]
pub struct BuiltinSkill {
    /// 技能的名称，用户和模型都用它调用。
    pub name: &'static str,
    /// 用途说明，出现在技能清单和给模型的清单里。
    pub description: &'static str,
    /// 正文的 Markdown 原文。
    pub body: &'static str,
    /// 什么时候该用这个技能，是给模型的提示。
    pub when_to_use: Option<&'static str>,
    /// 调用时要提供的参数，显示在命令的提示里。
    pub argument_hint: Option<&'static str>,
    /// 这个技能使用时免确认的工具。
    pub allowed_tools: &'static [&'static str],
    /// 用户能否直接用 `/名称` 调用。为假时只有模型使用这个技能。
    pub user_invocable: bool,
    /// 附加字段。
    pub fields: BuiltinField,
}

impl BuiltinSkill {
    /// 这个技能能否用 `name` 调用：名称相同，或者 `name` 是它的一个别名。
    pub fn matches(&self, name: &str) -> bool {
        self.name == name || self.fields.aliases.contains(&name)
    }
}
