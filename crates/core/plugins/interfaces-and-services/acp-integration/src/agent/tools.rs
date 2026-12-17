//! Project kernel tool parts into ACP tool-call and plan notifications.
use super::array;
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path};

pub(super) fn describe(name: &str, input: &Value, cwd: &str) -> (String, &'static str) {
    let file = input["file_path"]
        .as_str()
        .unwrap_or(if name == "Read" { "File" } else { "" });
    let display = Path::new(file)
        .strip_prefix(cwd)
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(file);
    match name {
        "Read" => {
            let offset = input["offset"].as_u64();
            let limit = input["limit"].as_u64().unwrap_or(0);
            let range = if limit > 0 {
                let start = offset.unwrap_or(1);
                format!(" ({start} - {})", start.saturating_add(limit - 1))
            } else {
                offset
                    .map(|n| format!(" (from line {n})"))
                    .unwrap_or_default()
            };
            (format!("Read {display}{range}"), "read")
        }
        "Edit" | "Write" => (
            if file.is_empty() {
                name.into()
            } else {
                format!("{name} {display}")
            },
            "edit",
        ),
        "Agent" | "Task" => (
            input["description"].as_str().unwrap_or("Task").into(),
            "think",
        ),
        "Bash" => (
            input["command"].as_str().unwrap_or("Terminal").into(),
            "execute",
        ),
        "ExitPlanMode" => ("Ready to code?".into(), "switch_mode"),
        "AskUserQuestion" => ("Question".into(), "other"),
        "WebFetch" => (
            input["url"]
                .as_str()
                .map(|u| format!("Fetch {u}"))
                .unwrap_or_else(|| "Fetch".into()),
            "fetch",
        ),
        "WebSearch" => {
            let mut label = format!("\"{}\"", input["query"].as_str().unwrap_or("Web search"));
            for (key, tag) in [
                ("allowed_domains", "allowed"),
                ("blocked_domains", "blocked"),
            ] {
                let domains = array(&input[key])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                if !domains.is_empty() {
                    label.push_str(&format!(" ({tag}: {domains})"))
                }
            }
            (label, "fetch")
        }
        "TodoWrite" => {
            let todos = array(&input["todos"]);
            let joined = todos
                .iter()
                .filter_map(|t| t["content"].as_str())
                .collect::<Vec<_>>()
                .join(", ");
            (
                if input["todos"].is_array() {
                    format!("Update TODOs: {joined}")
                } else {
                    "Update TODOs".into()
                },
                "think",
            )
        }
        "Glob" => {
            let mut title = String::from("Find");
            for k in ["path", "pattern"] {
                if let Some(s) = input[k].as_str().filter(|s| !s.is_empty()) {
                    title.push_str(&format!(" `{s}`"));
                }
            }
            (title, "search")
        }
        "Grep" => {
            let mut words = vec!["grep".to_owned()];
            for k in ["-i", "-n"] {
                if input[k] == true {
                    words.push(k.into());
                }
            }
            for k in ["-A", "-B", "-C"] {
                if let Some(v) = input.get(k) {
                    words.push(format!("{k} {v}"));
                }
            }
            match input["output_mode"].as_str() {
                Some("files_with_matches") => words.push("-l".into()),
                Some("count") => words.push("-c".into()),
                _ => {}
            }
            if let Some(v) = input.get("head_limit") {
                words.push(format!("| head -{v}"));
            }
            if let Some(v) = input["glob"].as_str().filter(|s| !s.is_empty()) {
                words.push(format!("--include=\"{v}\""));
            }
            if let Some(v) = input["type"].as_str().filter(|s| !s.is_empty()) {
                words.push(format!("--type={v}"));
            }
            if input["multiline"] == true {
                words.push("-P".into())
            }
            if let Some(v) = input["pattern"].as_str().filter(|s| !s.is_empty()) {
                words.push(format!("\"{v}\""));
            }
            if let Some(v) = input["path"].as_str().filter(|s| !s.is_empty()) {
                words.push(v.into());
            }
            (words.join(" "), "search")
        }
        _ => (name.into(), "other"),
    }
}
pub(super) fn project(
    cache: &mut HashMap<String, (String, Value)>,
    cwd: &str,
    terminal: bool,
    part: &Value,
) -> Option<Value> {
    let id = part["callID"].as_str()?;
    let state = &part["state"];
    match state["status"].as_str()? {
        "running" => {
            let input = state.get("input").cloned().unwrap_or_else(|| json!({}));
            let name = part["tool"].as_str().unwrap_or("unknown");
            if let Some((_, saved)) = cache.get_mut(id) {
                if input.as_object().is_some_and(|m| !m.is_empty()) {
                    *saved = input;
                }
                return None;
            }
            cache.insert(id.into(), (name.into(), input.clone()));
            if name == "TodoWrite" {
                return input["todos"].as_array().map(|todos|json!({"sessionUpdate":"plan","entries":todos.iter().map(|t|json!({"content":t["content"],"priority":"medium","status":match t["status"].as_str(){Some("in_progress")=>"in_progress",Some("completed")=>"completed",_=>"pending"}})).collect::<Vec<_>>()}));
            }
            let (title, kind) = describe(name, &input, cwd);
            Some(
                json!({"sessionUpdate":"tool_call","toolCallId":id,"title":title,"kind":kind,"status":"pending","rawInput":input,"_meta":{"codeAgentCLI":{"toolName":name}}}),
            )
        }
        status @ ("completed" | "error") => {
            let (name, input) = cache.remove(id)?;
            if name == "TodoWrite" {
                return None;
            }
            let (title, _) = describe(&name, &input, cwd);
            let failed = status == "error";
            let mut result = json!({"sessionUpdate":"tool_call_update","toolCallId":id,"title":title,"status":if failed{"failed"}else{"completed"},"_meta":{"codeAgentCLI":{"toolName":name}}});
            if name == "ExitPlanMode" && !failed {
                result["title"] = json!("Exited Plan Mode")
            }
            let value = if failed {
                state.get("error").unwrap_or(&state["output"])
            } else {
                &state["output"]
            };
            let content = super::content::result(&name, value, failed);
            if !content.is_empty() {
                result["content"] = json!(content);
            } else if !terminal && value.as_str().is_some_and(|s| !s.is_empty()) {
                // 对齐 TS shouldIncludeRawOutput：content 与 rawOutput 互斥，
                // 且仅当 IDE 未声明 terminal_output 能力时才附带原始输出。
                result["rawOutput"] = value.clone();
            }
            Some(result)
        }
        _ => None,
    }
}
