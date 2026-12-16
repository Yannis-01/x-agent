//! Convert tool results to ACP ContentBlock values, including non-text tool outputs.
use super::array;
use serde_json::{Value, json};
fn text(s: impl Into<String>) -> Value {
    json!({"type":"text","text":s.into()})
}
fn fenced(s: &str, failed: bool) -> Value {
    if failed {
        text(format!("```\n{s}\n```"))
    } else {
        text(s)
    }
}
fn wrap(block: Value) -> Value {
    json!({"type":"content","content":block})
}
fn block(c: &Value, failed: bool) -> Value {
    let get = |k: &str| c[k].as_str().unwrap_or("");
    match get("type") {
        "text" => fenced(get("text"), failed),
        "image" => match c["source"]["type"].as_str() {
            Some("base64") => {
                json!({"type":"image","data":c["source"]["data"],"mimeType":c["source"]["media_type"]})
            }
            Some("url") => text(format!(
                "[image: {}]",
                c["source"]["url"].as_str().unwrap_or("")
            )),
            _ => text("[image: file reference]"),
        },
        "tool_reference" => text(format!("Tool: {}", get("tool_name"))),
        "tool_search_tool_search_result" => {
            let names = array(&c["tool_references"])
                .iter()
                .filter_map(|r| r["tool_name"].as_str())
                .collect::<Vec<_>>()
                .join(", ");
            text(format!(
                "Tools found: {}",
                if names.is_empty() { "none" } else { &names }
            ))
        }
        "web_search_result" => text(format!("{} ({})", get("title"), get("url"))),
        "web_fetch_result" => text(format!("Fetched: {}", get("url"))),
        "code_execution_result" | "bash_code_execution_result" => text(format!(
            "Output: {}",
            if get("stdout").is_empty() {
                get("stderr")
            } else {
                get("stdout")
            }
        )),
        "text_editor_code_execution_view_result" => text(get("content")),
        "text_editor_code_execution_create_result" => text(if c["is_file_update"] == true {
            "File updated"
        } else {
            "File created"
        }),
        "text_editor_code_execution_str_replace_result" => text(
            array(&c["lines"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        ty if ty.ends_with("_tool_result_error") => {
            let mut msg = format!("Error: {}", get("error_code"));
            if matches!(
                ty,
                "tool_search_tool_result_error" | "text_editor_code_execution_tool_result_error"
            ) && !get("error_message").is_empty()
            {
                msg.push_str(" - ");
                msg.push_str(get("error_message"));
            }
            text(msg)
        }
        _ => fenced(&c.to_string(), failed),
    }
}
fn read_fence(s: &str) -> Value {
    let n = s
        .lines()
        .map(|line| line.bytes().take_while(|&b| b == 96).count())
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(3.max(n + 1));
    text(format!(
        "{fence}\n{s}{}{fence}",
        if s.ends_with('\n') { "" } else { "\n" }
    ))
}
pub(super) fn result(name: &str, value: &Value, failed: bool) -> Vec<Value> {
    if !failed {
        match name {
            "Bash" => {
                let out = if let Some(s) = value.as_str() {
                    s.to_owned()
                } else if value["type"] == "bash_code_execution_result" {
                    ["stdout", "stderr"]
                        .iter()
                        .filter_map(|k| value[k].as_str().filter(|s| !s.is_empty()))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    array(value)
                        .iter()
                        .map(|b| {
                            if b["type"] == "text" {
                                b["text"].as_str().unwrap_or("")
                            } else {
                                ""
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                return if out.trim().is_empty() {
                    vec![]
                } else {
                    vec![wrap(text(format!("```console\n{}\n```", out.trim_end())))]
                };
            }
            "Read" => {
                return if let Some(s) = value.as_str().filter(|s| !s.is_empty()) {
                    vec![wrap(read_fence(s))]
                } else {
                    array(value)
                        .iter()
                        .map(|b| {
                            wrap(if b["type"] == "text" {
                                read_fence(b["text"].as_str().unwrap_or(""))
                            } else {
                                block(b, false)
                            })
                        })
                        .collect()
                };
            }
            "Edit" | "Write" | "ExitPlanMode" => return vec![],
            _ => {}
        }
    }
    if let Some(s) = value.as_str().filter(|s| !s.is_empty()) {
        vec![wrap(fenced(s, failed))]
    } else {
        array(value)
            .iter()
            .map(|b| wrap(block(b, failed)))
            .collect()
    }
}
