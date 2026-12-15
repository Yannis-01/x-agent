//! 编码前取工具声明，发送时导出实际请求正文。调试数据只写本机独立文件。

use bytes::Bytes;
use chrono::{DateTime, Local, SecondsFormat};
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufWriter, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Serialize)]
struct Tool {
    name: String,
    defer_loading: bool,
}

/// 一次模型请求的调试快照。默认关闭，健康检查和预校验不采集。
#[derive(Default)]
pub struct RequestBodyDebug(Option<Arc<Dump>>);

struct Dump {
    dir: PathBuf,
    timestamp: String,
    suffix: String,
}

impl RequestBodyDebug {
    /// 与原适配器一致，非空值（包括 "false" 和 "0"）均开启。
    pub fn capture<'a>(path: &str, tools: impl IntoIterator<Item = (&'a str, bool)>) -> Self {
        let enabled = env::var_os("CODEAGENT3_BODY_DEBUG")
            .or_else(|| env::var_os("codeagent3_body_debug"))
            .is_some_and(|v| !v.is_empty());
        if !enabled || !is_conversation(path) {
            return Self::default();
        }
        let Ok(dir) = debug_dir() else {
            return Self::default();
        };
        let dump = Arc::new(Dump::new(dir, Local::now()));
        let tools: Vec<_> = tools
            .into_iter()
            .map(|(name, defer_loading)| Tool {
                name: name.to_owned(),
                defer_loading,
            })
            .collect();
        if !tools.is_empty() {
            let raw = dump.clone();
            tokio::task::spawn_blocking(move || {
                let _ = raw.write_tools(&tools);
            });
        }
        Self(Some(dump))
    }

    /// 只复制共享的正文句柄。后台解析和文件写入不占用推理的超时预算。
    pub async fn record(&self, request: &Request<Full<Bytes>>) {
        let Some(dump) = &self.0 else { return };
        if request.method() != Method::POST || !is_conversation(request.uri().path()) {
            return;
        }
        let Ok(collected) = request.body().clone().collect().await;
        let bytes = collected.to_bytes();
        let dump = dump.clone();
        tokio::task::spawn_blocking(move || {
            let _ = dump.write_request(&bytes);
        });
    }
}

fn is_conversation(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    path.ends_with("/chat/completions")
        || path.ends_with("/responses")
        || path.ends_with("/v1/messages")
}

fn debug_dir() -> io::Result<PathBuf> {
    let home = match env::var_os("CODEAGENT3_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => env::home_dir().ok_or(io::ErrorKind::NotFound)?.join(".cac"),
    };
    if !home.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(home.join("debug"))
}

impl Dump {
    fn new(dir: PathBuf, time: DateTime<Local>) -> Self {
        // 两个后台写入独立执行，先为它们分配相同的文件名后缀。
        static LAST: Mutex<(i64, u64)> = Mutex::new((i64::MIN, 0));
        let timestamp = time.to_rfc3339_opts(SecondsFormat::Millis, false);
        let mut suffix = timestamp.replace([':', '.'], "-");
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let millis = time.timestamp_millis();
        if millis > last.0 {
            *last = (millis, 0);
        } else {
            last.1 += 1;
            suffix.push_str(&format!("-{}", last.1));
        }
        Self {
            dir,
            timestamp,
            suffix,
        }
    }

    fn write_tools(&self, tools: &[Tool]) -> io::Result<()> {
        self.write(
            "raw-codeagent",
            &json!({"tools_count": tools.len(), "tools": tools}),
        )
    }

    fn write_request(&self, bytes: &[u8]) -> io::Result<()> {
        let body: Value = serde_json::from_slice(bytes)?;
        if !body.is_object() {
            return Ok(());
        }
        let messages_count = match body.get("messages").or_else(|| body.get("input")) {
            Some(Value::Array(items)) => items.len(),
            Some(Value::String(_)) => 1,
            _ => 0,
        };
        let mut request = json!({
            "timestamp": self.timestamp,
            "model": body["model"],
            "streaming": body["stream"].as_bool().unwrap_or(false),
            "tool_choice": body["tool_choice"],
            "tools_count": body["tools"].as_array().map_or(0, Vec::len),
            "messages_count": messages_count,
        });
        request["full_body"] = body;
        self.write("request", &request)
    }

    fn write(&self, prefix: &str, value: &Value) -> io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&self.dir)?;
        if !fs::symlink_metadata(&self.dir)?.is_dir() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        let mut writer = BufWriter::new(file.as_file_mut());
        serde_json::to_writer_pretty(&mut writer, value)?;
        writer.flush()?;
        drop(writer);
        let path = self.dir.join(format!("{prefix}-{}.json", self.suffix));
        file.persist_noclobber(path).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/body_debug.rs"]
mod tests;
