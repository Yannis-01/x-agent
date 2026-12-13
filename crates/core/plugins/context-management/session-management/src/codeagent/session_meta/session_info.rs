//! 会话对象里的「元数据支撑字段」：由 session-meta 在 `post/session/get` waterfall 上补齐。
//!
//! 会话对象（`core-wire` 的 `Session`）有三个可选字段的事实只有 session-meta 知道：
//! `firstPrompt`、`customTitle` 与 `gitBranch`。它们以元数据键的形式存在，字段 schema 归各自的
//! 写入方插件（标题插件、分支插件），读取口径只有这一份。
//!
//! 会话插件不再解析这些键：它在返回前派发 `post/session/get`，由本插件把值写进响应体。这样
//! 会话端点不依赖任何元数据字段名，新增或改名只影响本表。
//!
//! 取值形态按契约区分两种：
//! - 普通可选字符串（`firstPrompt`）：空白或非字符串按"没有"处理，键保持缺席；
//! - 可空字符串（`customTitle` / `gitBranch`）：`String` 与 `null` 都是合法取值，`null` 表示
//!   "确定没有"（用户清空了命名、目录不是 git 仓库），键照常输出。

use context_management_contracts::session::session_meta_gitbranch::GIT_BRANCH;
use serde_json::Value;

use crate::codeagent::session::queries::{META_CUSTOM_TITLE, META_FIRST_PROMPT};

/// 一个元数据键到会话对象字段的投影。
struct Projection {
    /// 元数据里的字段名。
    metadata: &'static str,
    /// 会话对象上的字段名。
    wire: &'static str,
    /// 字段的取值形态。
    shape: Shape,
}

/// 字段取值形态。
#[derive(Clone, Copy)]
enum Shape {
    /// 普通可选字符串：空白与非字符串按"没有"处理。
    Text,
    /// 可空字符串：`String` 与 `null` 都是合法取值。
    NullableText,
}

/// 需要补齐的字段表。新增元数据支撑字段时只改这里。
const PROJECTIONS: &[Projection] = &[
    Projection {
        metadata: META_FIRST_PROMPT,
        wire: "firstPrompt",
        shape: Shape::Text,
    },
    Projection {
        metadata: META_CUSTOM_TITLE,
        wire: "customTitle",
        shape: Shape::NullableText,
    },
    Projection {
        metadata: GIT_BRANCH,
        wire: "gitBranch",
        shape: Shape::NullableText,
    },
];

/// 把元数据支撑字段写进会话响应体。
///
/// 响应体里没有 `metadata` 对象（例如调用方只投影了一部分字段）时不做任何事；元数据里没有某个
/// 键时该字段保持缺席，避免把"从未写入"写成"确定没有"。
pub fn fill_session_info(body: &mut Value) {
    let fields = {
        let Some(metadata) = body.get("metadata").and_then(Value::as_object) else {
            return;
        };
        PROJECTIONS
            .iter()
            .filter_map(|projection| {
                let value = metadata.get(projection.metadata)?;
                projected(projection.shape, value).map(|value| (projection.wire, value))
            })
            .collect::<Vec<_>>()
    };
    for (wire, value) in fields {
        body[wire] = value;
    }
}

/// 按取值形态得到一个可写入响应体的值；不合法时返回 `None`（字段保持缺席）。
fn projected(shape: Shape, value: &Value) -> Option<Value> {
    match shape {
        Shape::Text => value
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(|text| Value::String(text.to_owned())),
        Shape::NullableText if value.is_string() || value.is_null() => Some(value.clone()),
        Shape::NullableText => None,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_meta/session_info/tests.rs"]
mod tests;
