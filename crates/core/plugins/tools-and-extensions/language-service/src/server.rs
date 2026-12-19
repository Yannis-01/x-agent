//! 一台语言服务器：握手、九种操作、文件同步，以及 LSP 结果到工具类型的转换。
//!
//! 这里不决定何时启动或何时关闭，那是目录管理器的职责。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use language_service_contracts::{
    CallEdge, CallHierarchyItem, Hover, LspPosition, ServerProcess, Symbol, SymbolLocation,
};
use serde_json::{Value, json};
use url::Url;

use crate::client::{Channel, Connection};

/// 单次请求等待响应的时间。
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `ContentModified`：服务器在处理期间状态发生了变化，这次请求可以重试。
const CONTENT_MODIFIED: i64 = -32801;
/// 遇到 `ContentModified` 时最多重试的次数。
const CONTENT_MODIFIED_RETRIES: usize = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_millis(500);

/// 一台完成握手的服务器。连接由后台任务应答；进程句柄由这里持有，关闭时结束。
pub(crate) struct Server {
    pub(crate) channel: Channel,
    /// 服务器在插件里的名字，与目录表里的键一致。
    pub(crate) name: String,
    /// 服务器认领的扩展名（小写、带前导的点）到语言标识。
    languages: Arc<std::collections::BTreeMap<String, String>>,
    /// 服务器的进程；关闭后取走。
    process: Mutex<Option<Box<dyn ServerProcess>>>,
}

impl Server {
    /// 启动握手：发送 `initialize`，随后发 `initialized` 通知。握手成功后开始
    /// 应答服务器发来的消息。
    pub(crate) async fn initialize(
        connection: Connection,
        directory: &Path,
        initialization_options: Option<Value>,
        timeout: Duration,
        languages: Arc<std::collections::BTreeMap<String, String>>,
        mut process: Box<dyn ServerProcess>,
        server_name: String,
    ) -> Result<Self, String> {
        let workspace = Url::from_file_path(directory)
            .map_err(|_| "the workspace directory cannot be expressed as a file URI".to_owned())?;
        let channel = connection.channel.clone();
        let folder_name = directory
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("workspace");
        let params = json!({
            // 客户端进程号对服务器没有用处，不暴露。
            "processId": null,
            "clientInfo": { "name": "codeagent", "version": env!("CARGO_PKG_VERSION") },
            "rootPath": directory,
            "rootUri": workspace.as_str(),
            "workspaceFolders": [{ "uri": workspace.as_str(), "name": folder_name }],
            "initializationOptions": initialization_options.unwrap_or_else(|| json!({})),
            "capabilities": {
                "workspace": { "configuration": false, "workspaceFolders": false },
                "textDocument": {
                    "synchronization": { "didSave": true },
                    "publishDiagnostics": { "relatedInformation": true },
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "definition": { "linkSupport": true }
                },
                "general": { "positionEncodings": ["utf-16"] }
            }
        });
        if let Err(error) = channel.request("initialize", params, timeout).await {
            // 握手失败时结束进程，不让它成为孤儿。
            process.shutdown().await;
            return Err(format!("the language server did not initialize: {error}"));
        }
        // 握手之后的 `initialized` 是通知，没有响应。
        let _ = channel.notify("initialized", json!({})).await;
        tokio::spawn(async move {
            connection.serve().await;
        });
        Ok(Self {
            channel,
            name: server_name,
            languages,
            process: Mutex::new(Some(process)),
        })
    }

    /// 服务器在插件里的名字。
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// 关闭这台服务器：先发送 LSP 的退出请求，再结束进程。可以重复调用。
    pub(crate) async fn shutdown(&self) {
        // 退出请求没有响应，服务器收到后自行退出。
        let _ = self.channel.notify("exit", serde_json::Value::Null).await;
        let Some(mut process) = self.process.lock().ok().and_then(|mut guard| guard.take()) else {
            return;
        };
        process.shutdown().await;
    }

    /// 这台服务器为 `path` 给出的语言标识。
    pub(crate) fn language_for(&self, path: &Path) -> Option<&str> {
        self.languages.get(&extension_of(path)).map(String::as_str)
    }

    /// 发送一条请求并解析结果，遇到 `ContentModified` 时重试。
    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut attempt = 0;
        loop {
            match self
                .channel
                .request(method, params.clone(), REQUEST_TIMEOUT)
                .await
            {
                // 重试次数用尽后按失败处理。
                Err(error) if error.starts_with(&format!("{CONTENT_MODIFIED}:")) => {
                    if attempt >= CONTENT_MODIFIED_RETRIES {
                        return Err(error);
                    }
                    tokio::time::sleep(RETRY_BASE_DELAY.saturating_mul(1 << attempt)).await;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    pub(crate) async fn document_symbols(&self, path: &Path) -> Result<Vec<Symbol>, String> {
        let uri = uri_of(path)?;
        let params = json!({ "textDocument": { "uri": uri } });
        let value = self.call("textDocument/documentSymbol", params).await?;
        // 服务器可以返回扁平的 `SymbolInformation` 列表，也可以返回嵌套的
        // `DocumentSymbol` 树。
        let Some(items) = value.as_array() else {
            return Ok(Vec::new());
        };
        if items
            .first()
            .is_some_and(|item| item.get("range").is_some() && item.get("location").is_none())
        {
            // `DocumentSymbol` 自身不带文件，路径由请求给出。
            Ok(items
                .iter()
                .filter_map(|item| document_symbol(item, path))
                .collect())
        } else {
            Ok(items.iter().filter_map(symbol_information).collect())
        }
    }

    pub(crate) async fn workspace_symbols(&self, query: &str) -> Result<Vec<Symbol>, String> {
        let value = self
            .call("workspace/symbol", json!({ "query": query }))
            .await?;
        Ok(value
            .as_array()
            .map(|items| items.iter().filter_map(symbol_information).collect())
            .unwrap_or_default())
    }

    pub(crate) async fn hover(&self, path: &Path, position: LspPosition) -> Result<Hover, String> {
        let value = self.call("textDocument/hover", at(path, position)?).await?;
        // 位置上没有内容时服务器返回空。
        let Some(contents) = value.get("contents") else {
            return Ok(Hover {
                contents: String::new(),
            });
        };
        Ok(Hover {
            contents: hover_text(contents),
        })
    }

    pub(crate) async fn locations(
        &self,
        method: &str,
        path: &Path,
        position: LspPosition,
    ) -> Result<Vec<SymbolLocation>, String> {
        let mut params = at(path, position)?;
        // 引用查询必须声明是否包含声明本身；其余定位请求不接受这个字段。
        if method == "textDocument/references" {
            params["context"] = json!({ "includeDeclaration": true });
        }
        let value = self.call(method, params).await?;
        Ok(location_list(&value))
    }

    pub(crate) async fn prepare(
        &self,
        path: &Path,
        position: LspPosition,
    ) -> Result<Vec<CallHierarchyItem>, String> {
        let value = self
            .call("textDocument/prepareCallHierarchy", at(path, position)?)
            .await?;
        Ok(value
            .as_array()
            .map(|items| items.iter().filter_map(call_item).collect())
            .unwrap_or_default())
    }

    pub(crate) async fn calls(
        &self,
        method: &str,
        item: &CallHierarchyItem,
    ) -> Result<Vec<CallEdge>, String> {
        let value = self
            .call(method, json!({ "item": item_json(item)? }))
            .await?;
        let Some(items) = value.as_array() else {
            return Ok(Vec::new());
        };
        Ok(items
            .iter()
            .filter_map(|call| {
                let from = call.get("from").and_then(call_item);
                let to = call.get("to").and_then(call_item);
                // 调用边指向与 `item` 相对的另一端。
                match (from, to) {
                    (Some(from), Some(to)) => Some(CallEdge {
                        item: if from.location == item.location {
                            to
                        } else {
                            from
                        },
                    }),
                    (Some(only), None) | (None, Some(only)) => Some(CallEdge { item: only }),
                    (None, None) => None,
                }
            })
            .collect())
    }

    /// 把文件内容同步给服务器。尚未打开时先发打开通知。
    pub(crate) async fn open_or_change(
        &self,
        path: &Path,
        text: &str,
        already_open: bool,
    ) -> Result<(), String> {
        let uri = uri_of(path)?;
        if already_open {
            self.channel
                .notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": uri, "version": 1 },
                        "contentChanges": [{ "text": text }]
                    }),
                )
                .await
        } else {
            let language = self.language_for(path).unwrap_or("plaintext").to_owned();
            self.channel
                .notify(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri, "languageId": language, "version": 1, "text": text
                        }
                    }),
                )
                .await
        }
    }

    /// 文件保存后通知服务器重新分析。
    pub(crate) async fn saved(&self, path: &Path) -> Result<(), String> {
        self.channel
            .notify(
                "textDocument/didSave",
                json!({ "textDocument": { "uri": uri_of(path)? } }),
            )
            .await
    }
}

/// 文件的 URI。路径不能表示成文件 URI 时返回原因。
pub(crate) fn uri_of(path: &Path) -> Result<String, String> {
    Url::from_file_path(path)
        .map(|url| url.to_string())
        .map_err(|_| "the file path cannot be expressed as a file URI".to_owned())
}

/// 文件的扩展名，小写、带前导的点；没有扩展名时为空串。
pub(crate) fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .map(|extension| format!(".{}", extension.to_ascii_lowercase()))
        .unwrap_or_default()
}

/// 带位置的请求的参数。
fn at(path: &Path, position: LspPosition) -> Result<Value, String> {
    Ok(json!({
        "textDocument": { "uri": uri_of(path)? },
        "position": { "line": position.line, "character": position.character }
    }))
}

fn call_item(value: &Value) -> Option<CallHierarchyItem> {
    Some(CallHierarchyItem {
        name: value.get("name")?.as_str()?.to_owned(),
        kind: value
            .get("kind")
            .and_then(Value::as_i64)
            .map(|kind| kind.to_string())
            .unwrap_or_default(),
        location: location_of(value.get("uri").and_then(Value::as_str), value.get("range"))?,
        range: range_of(value.get("range")),
        selection_range: range_of(value.get("selectionRange")),
    })
}

/// 把调用条目还原成服务器要求的形状。调用层级的三种请求都接受它。
fn item_json(item: &CallHierarchyItem) -> Result<Value, String> {
    let uri = Url::from_file_path(&item.location.path)
        .map(|url| url.to_string())
        .map_err(|_| "the call hierarchy item cannot be expressed as a file URI".to_owned())?;
    // 服务器要求条目与它给出的一致，range 和 selectionRange 都要原样带回。
    Ok(json!({
        "name": item.name,
        "kind": kind_of(&item.kind),
        "uri": uri,
        "range": range_json(item.range),
        "selectionRange": range_json(item.selection_range)
    }))
}

/// 把 LSP 的范围转成起止的行和列；缺失或格式不对时按文件开头处理。
fn range_of(value: Option<&Value>) -> [u32; 4] {
    let corner = |key: &str| -> Option<[u32; 2]> {
        let corner = value?.get(key)?;
        Some([
            corner.get("line")?.as_u64()?.try_into().ok()?,
            corner.get("character")?.as_u64()?.try_into().ok()?,
        ])
    };
    match (corner("start"), corner("end")) {
        (Some(start), Some(end)) => [start[0], start[1], end[0], end[1]],
        _ => [0; 4],
    }
}

fn range_json(range: [u32; 4]) -> Value {
    json!({
        "start": { "line": range[0], "character": range[1] },
        "end": { "line": range[2], "character": range[3] }
    })
}

/// 工具的类型名回到 LSP 的数字编码。
fn kind_of(kind: &str) -> i64 {
    kind.parse().unwrap_or(12)
}

fn location_of(uri: Option<&str>, range: Option<&Value>) -> Option<SymbolLocation> {
    let path = Url::parse(uri?)
        .ok()
        .and_then(|url| url.to_file_path().ok())
        .or_else(|| Some(Path::new(uri?).to_path_buf()))?;
    Some(SymbolLocation {
        path,
        position: range
            .and_then(|range| range.get("start"))
            .and_then(position_of),
    })
}

fn position_of(value: &Value) -> Option<LspPosition> {
    Some(LspPosition {
        line: value.get("line")?.as_u64()?.try_into().ok()?,
        character: value.get("character")?.as_u64()?.try_into().ok()?,
    })
}

/// 定义、引用、实现三种请求的结果。可以是单个位置、位置数组、位置链接数组，
/// 或者它们的混合。
fn location_list(value: &Value) -> Vec<SymbolLocation> {
    let items = match value {
        Value::Array(items) => items.clone(),
        other => vec![other.clone()],
    };
    items
        .iter()
        .filter_map(|item| {
            let link = item.get("target").and_then(Value::as_str);
            if link.is_some() {
                return location_of(
                    link,
                    item.get("targetRange")
                        .or_else(|| item.get("targetSelectionRange")),
                );
            }
            location_of(item.get("uri").and_then(Value::as_str), item.get("range")).or_else(|| {
                location_of(
                    item.get("uri").and_then(Value::as_str),
                    item.get("targetSelectionRange"),
                )
            })
        })
        .collect()
}

/// `SymbolInformation`：带名字和位置的符号。
fn symbol_information(value: &Value) -> Option<Symbol> {
    let location = value.get("location")?;
    Some(Symbol {
        name: value.get("name")?.as_str()?.to_owned(),
        kind: value
            .get("kind")
            .and_then(Value::as_i64)
            .map(|kind| kind.to_string())
            .unwrap_or_default(),
        location: location_of(
            location.get("uri").and_then(Value::as_str),
            location.get("range"),
        ),
        children: Vec::new(),
    })
}

/// `DocumentSymbol`：嵌套的符号树，位置在 `range` 与 `selectionRange` 里。
fn document_symbol(value: &Value, path: &Path) -> Option<Symbol> {
    Some(Symbol {
        name: value.get("name")?.as_str()?.to_owned(),
        kind: value
            .get("kind")
            .and_then(Value::as_i64)
            .map(|kind| kind.to_string())
            .unwrap_or_default(),
        location: Some(SymbolLocation {
            path: path.to_path_buf(),
            position: value
                .get("selectionRange")
                .and_then(|range| range.get("start"))
                .and_then(position_of),
        }),
        children: value
            .get("children")
            .and_then(Value::as_array)
            .map(|children| {
                children
                    .iter()
                    .filter_map(|child| document_symbol(child, path))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// 悬停内容可以是纯文本、Markdown 或者它们的数组。
fn hover_text(contents: &Value) -> String {
    match contents {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(hover_text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        object => object
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default(),
    }
}
