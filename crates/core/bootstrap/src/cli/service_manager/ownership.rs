//! 平台名称可能预先被占用，生命周期操作先核对实际注册定义。

use super::io;
#[cfg(any(unix, test))]
use super::{Path, fs};
#[cfg(any(unix, test))]
use std::io::Read;

const MAX_DEFINITION_BYTES: u64 = 128 * 1024;

pub(in super::super) fn marker(id: &str) -> String {
    codeagent_plugin_updates_and_operations::service_definition::ownership_marker(id)
}

pub(super) fn mismatch() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "service registration does not belong to this CodeAgent installation",
    )
}

#[cfg(any(unix, test))]
pub(super) fn require_definition(path: &Path, line: &str) -> io::Result<()> {
    let content = definition_contents(path)?;
    if !content.lines().any(|candidate| candidate == line) {
        return Err(mismatch());
    }
    Ok(())
}

#[cfg(any(unix, test))]
pub(super) fn definition_contents(path: &Path) -> io::Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_DEFINITION_BYTES {
        return Err(mismatch());
    }
    let mut content = String::new();
    fs::File::open(path)?
        .take(MAX_DEFINITION_BYTES + 1)
        .read_to_string(&mut content)?;
    if content.len() as u64 > MAX_DEFINITION_BYTES {
        return Err(mismatch());
    }
    Ok(content)
}

#[cfg(any(unix, test))]
pub(super) fn require_loaded_path(output: &[u8], file: &Path, macos: bool) -> io::Result<bool> {
    let output = std::str::from_utf8(output).map_err(|_| mismatch())?;
    let loaded = if macos {
        output
            .lines()
            .find_map(|line| line.trim_start().strip_prefix("path = "))
            .ok_or_else(mismatch)?
    } else {
        output.trim_end_matches(['\r', '\n'])
    };
    if loaded.is_empty() && !macos {
        return Ok(false);
    }
    let candidate = Path::new(loaded);
    if !candidate.is_absolute()
        || fs::canonicalize(candidate).ok().as_ref() != Some(&fs::canonicalize(file)?)
    {
        return Err(mismatch());
    }
    Ok(true)
}

#[cfg(any(windows, test))]
pub(super) fn require_task(output: &[u8], task: &str, id: &str, sid: &str) -> io::Result<()> {
    let document = task_document(output)?;
    let registration = element(&document, "RegistrationInfo").ok_or_else(mismatch)?;
    let principals = element(&document, "Principals").ok_or_else(mismatch)?;
    if element(registration, "Description") != Some(marker(id).as_str())
        || element(registration, "URI") != Some(format!(r"\{task}").as_str())
        || element(principals, "UserId") != Some(sid)
    {
        return Err(mismatch());
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(super) fn task_execution_digest(output: &[u8]) -> io::Result<String> {
    let document = task_document(output)?;
    let principals = element(&document, "Principals").ok_or_else(mismatch)?;
    let principal = principals
        .trim()
        .strip_prefix(r#"<Principal id="CodeAgentLocalUser">"#)
        .and_then(|body| body.strip_suffix("</Principal>"))
        .ok_or_else(mismatch)?;
    if element(principal, "LogonType") != Some("InteractiveToken")
        || element(principal, "RunLevel") != Some("LeastPrivilege")
        || principal.contains("<Principal")
        || principal.contains("<RequiredPrivileges")
        || principal.contains("<GroupId")
    {
        return Err(mismatch());
    }
    let actions = document
        .split_once(r#"<Actions Context="CodeAgentLocalUser">"#)
        .and_then(|(_, tail)| tail.split_once("</Actions>"))
        .map(|(body, _)| body)
        .ok_or_else(mismatch)?;
    let exec = element(actions, "Exec").ok_or_else(mismatch)?;
    if !actions.trim().starts_with("<Exec>")
        || !actions.trim().ends_with("</Exec>")
        || actions.matches("<Exec>").count() != 1
        || actions.matches("</Exec>").count() != 1
    {
        return Err(mismatch());
    }
    let command = element(exec, "Command").ok_or_else(mismatch)?;
    let arguments = element(exec, "Arguments").ok_or_else(mismatch)?;
    let working = element(exec, "WorkingDirectory").unwrap_or_default();
    let mut child_cursor = exec.trim();
    for tag in ["Command", "Arguments"] {
        let value = element(exec, tag).ok_or_else(mismatch)?;
        let child = format!("<{tag}>{value}</{tag}>");
        child_cursor = child_cursor
            .strip_prefix(&child)
            .ok_or_else(mismatch)?
            .trim();
    }
    if !matches!(
        child_cursor,
        "" | "<WorkingDirectory/>" | "<WorkingDirectory />"
    ) && child_cursor != format!("<WorkingDirectory>{working}</WorkingDirectory>")
    {
        return Err(mismatch());
    }
    let values = [
        xml_value(command)?,
        xml_value(arguments)?,
        xml_value(working)?,
    ];
    let encoded = serde_json::to_vec(&values).map_err(io::Error::other)?;
    Ok(super::receipt::digest(&encoded))
}

#[cfg(any(windows, test))]
fn xml_value(value: &str) -> io::Result<String> {
    if value.contains('<') {
        return Err(mismatch());
    }
    let mut text = String::new();
    let mut remaining = value;
    while let Some((prefix, entity)) = remaining.split_once('&') {
        let (entity, suffix) = entity.split_once(';').ok_or_else(mismatch)?;
        text.push_str(prefix);
        text.push(match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            value if value.starts_with("#x") => u32::from_str_radix(&value[2..], 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(mismatch)?,
            value if value.starts_with('#') => value[1..]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(mismatch)?,
            _ => return Err(mismatch()),
        });
        remaining = suffix;
    }
    text.push_str(remaining);
    Ok(text)
}

#[cfg(any(windows, test))]
fn task_document(output: &[u8]) -> io::Result<String> {
    if output.len() as u64 > MAX_DEFINITION_BYTES {
        return Err(mismatch());
    }
    let utf16_body = output
        .strip_prefix(&[0xff, 0xfe])
        .or_else(|| output.starts_with(&[b'<', 0]).then_some(output));
    let document = if let Some(body) = utf16_body {
        let (words, remainder) = body.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(mismatch());
        }
        let wide: Vec<_> = words.iter().copied().map(u16::from_le_bytes).collect();
        String::from_utf16(&wide).map_err(|_| mismatch())?
    } else {
        let body = output.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(output);
        // 原生命令重定向到管道时也可能使用控制台代码页。所有权字段均为 ASCII。
        String::from_utf8_lossy(body).into_owned()
    };
    // 只接受任务计划程序导出的普通任务结构。拒绝把注释、CDATA 或 DTD
    // 中的同名字段误认为有效注册信息，也不访问任何外部 XML 资源。
    if document.contains("<!") {
        return Err(mismatch());
    }
    Ok(document)
}

#[cfg(any(windows, test))]
fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let (prefix, tail) = xml.split_once(&open)?;
    let (body, suffix) = tail.split_once(&close)?;
    if prefix.contains(&close) || body.contains(&open) || suffix.contains(&open) {
        return None;
    }
    Some(body)
}
