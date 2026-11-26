//! 固定文本工具的统一描述。目录只读，实际调用仍由工具门禁和已选路由负责。

use agent_contracts::TextOperation;
use cordis_kernel::Service;
use serde_json::{Value, json};

/// 固定顺序也是模型工具装配摘要的一部分。
pub const TEXT_OPERATIONS: [TextOperation; 3] = [
    TextOperation::Uppercase,
    TextOperation::CountCharacters,
    TextOperation::SaveArtifact,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextToolDefinition {
    pub operation: TextOperation,
    pub name: &'static str,
    pub description: &'static str,
}

const fn definition(operation: TextOperation) -> TextToolDefinition {
    let (name, description) = match operation {
        TextOperation::Uppercase => ("uppercase", "Convert text to uppercase."),
        TextOperation::CountCharacters => {
            ("count_characters", "Count Unicode characters in the text.")
        }
        TextOperation::SaveArtifact => (
            "save_artifact",
            "Save a text artifact for this turn. Requires user approval.",
        ),
    };
    TextToolDefinition {
        operation,
        name,
        description,
    }
}

/// 调用解码和装配摘要使用目录相同的规范化名称。
pub const fn text_tool_name(operation: TextOperation) -> &'static str {
    definition(operation).name
}

/// 模型供应商读取描述与输入约束，并仅声明当前路由已启用的工具。
pub struct TextToolCatalog {
    definitions: [TextToolDefinition; TEXT_OPERATIONS.len()],
    input_schema: Value,
}

impl Default for TextToolCatalog {
    fn default() -> Self {
        Self {
            definitions: TEXT_OPERATIONS.map(definition),
            input_schema: json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"],
                "additionalProperties": false,
            }),
        }
    }
}

impl TextToolCatalog {
    pub fn definition(&self, operation: TextOperation) -> &TextToolDefinition {
        self.definitions
            .iter()
            .find(|entry| entry.operation == operation)
            .expect("all fixed text operations have a catalog entry")
    }

    pub fn input_schema(&self) -> &Value {
        &self.input_schema
    }
}

impl Service for TextToolCatalog {
    const NAME: &'static str = "codeagent.tool.text-catalog";
}
