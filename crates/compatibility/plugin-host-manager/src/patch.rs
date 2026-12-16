//! Contract-limited JSON Pointer patch application.

use crate::protocol::{HookPatch, HookPhase, PatchOp};
use crate::standard::{RootKind, allowed_roots};
use serde_json::Value;

pub const PINNED_POINTERS: [&str; 3] = ["/ctx/sessionID", "/ctx/agentID", "/tool"];

fn decode_pointer(path: &str) -> Result<Vec<String>, String> {
    if !path.starts_with('/') || path.ends_with('/') {
        return Err("invalid pointer".to_owned());
    }
    Ok(path[1..]
        .split('/')
        .map(|token| token.replace("~1", "/").replace("~0", "~"))
        .collect())
}

fn pointer_matches_pinned(path: &str) -> bool {
    PINNED_POINTERS.iter().any(|pinned| {
        path == *pinned
            || (path.starts_with(pinned)
                && path
                    .as_bytes()
                    .get(pinned.len())
                    .is_some_and(|byte| *byte == b'/'))
    })
}

fn locate_mut<'a>(value: &'a mut Value, path: &str) -> Result<&'a mut Value, String> {
    let tokens = decode_pointer(path)?;
    let mut current = value;
    for (index, token) in tokens.iter().enumerate() {
        let is_last = index == tokens.len().saturating_sub(1);
        match current {
            Value::Object(map) => {
                if !map.contains_key(token) {
                    return Err("pointer target does not exist".to_owned());
                }
                let Some(next) = map.get_mut(token) else {
                    return Err("pointer target does not exist".to_owned());
                };
                current = next;
            }
            Value::Array(items) => {
                let index: usize = token.parse().map_err(|_| "invalid array index")?;
                if index >= items.len() {
                    return Err("array index is out of bounds".to_owned());
                }
                let Some(next) = items.get_mut(index) else {
                    return Err("array index is out of bounds".to_owned());
                };
                current = next;
            }
            _ => return Err("pointer parent is not addressable".to_owned()),
        }
        if is_last {
            return Ok(current);
        }
    }
    Err("empty pointer".to_owned())
}

fn validate(path: &str, patch: &HookPatch, root: RootKind) -> Result<(), String> {
    if pointer_matches_pinned(path) {
        return Err("hook.pinned_violation".to_owned());
    }
    if path == "/" {
        return Err("root pointer required".to_owned());
    }
    match patch.op {
        PatchOp::Add | PatchOp::Replace if patch.value.is_none() => {
            Err("add/replace requires a value".to_owned())
        }
        PatchOp::Remove if patch.value.is_some() => Err("remove must not carry a value".to_owned()),
        _ => {
            if let Some(value) = &patch.value
                && path.split('/').count() == 2
                && !root.accepts(value)
            {
                return Err(format!("root value is not {}", root.kind_name()));
            }
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchApplyError {
    pub detail: String,
    pub pinned_violation: bool,
}

pub fn apply_patches(
    data: &mut Value,
    event: &str,
    phase: HookPhase,
    patches: &[HookPatch],
) -> Result<(), PatchApplyError> {
    let roots = allowed_roots(event, phase);
    if roots.is_empty() {
        return Err(PatchApplyError {
            detail: "patch target is not allowed".to_owned(),
            pinned_violation: false,
        });
    }
    let mut candidate = data.clone();
    for patch in patches {
        apply_one(&mut candidate, roots, patch).map_err(|detail| PatchApplyError {
            pinned_violation: detail == "hook.pinned_violation",
            detail,
        })?;
    }
    *data = candidate;
    Ok(())
}

fn apply_one(
    data: &mut Value,
    roots: &[(&str, RootKind)],
    patch: &HookPatch,
) -> Result<(), String> {
    if patch.path.is_empty() {
        return Err("patch path must start with /".to_owned());
    }
    let tokens = decode_pointer(&patch.path)?;
    let raw_tokens = raw_pointer_tokens(&patch.path);
    let root_token = tokens.first().ok_or("invalid pointer")?;
    if pointer_matches_pinned(&patch.path) {
        return Err("hook.pinned_violation".to_owned());
    }
    let root = roots
        .iter()
        .find(|(allowed, _)| allowed.trim_start_matches('/') == root_token.as_str())
        .map(|(_, kind)| *kind)
        .ok_or("patch root is not allowed")?;
    validate(&patch.path, patch, root)?;
    match patch.op {
        PatchOp::Add => add(
            data,
            root,
            tokens,
            raw_tokens,
            patch.value.clone().unwrap_or(Value::Null),
        ),
        PatchOp::Replace => replace(
            data,
            tokens,
            raw_tokens,
            patch.value.clone().unwrap_or(Value::Null),
        ),
        PatchOp::Remove => remove(data, raw_tokens),
    }
}

fn add(
    data: &mut Value,
    root: RootKind,
    tokens: Vec<String>,
    raw_tokens: Vec<String>,
    value: Value,
) -> Result<(), String> {
    if tokens.len() == 1 {
        if !root.accepts(&value) {
            return Err(format!("root value is not {}", root.kind_name()));
        }
        if !data.is_object() {
            return Err("patch target must be an object".to_owned());
        }
        if let Value::Object(map) = data {
            let key = tokens[0].clone();
            if map.contains_key(&key) {
                return Err("add target already exists".to_owned());
            }
            map.insert(key, value);
            return Ok(());
        }
    }
    let (parent_path, last_token) = split_parent(&raw_tokens)?;
    if let Value::Array(items) = locate_mut(data, &parent_path)? {
        let index: usize = last_token.parse().map_err(|_| "invalid array index")?;
        if index != items.len() {
            return Err("array add must append".to_owned());
        }
        items.push(value);
        return Ok(());
    }
    let parent = locate_mut(data, &parent_path)?;
    if let Value::Object(map) = parent {
        if map.contains_key(&last_token) {
            return Err("add target already exists".to_owned());
        }
        map.insert(last_token, value);
        return Ok(());
    }
    Err("add parent is not object".to_owned())
}

fn replace(
    data: &mut Value,
    tokens: Vec<String>,
    raw_tokens: Vec<String>,
    value: Value,
) -> Result<(), String> {
    if tokens.len() == 1 {
        let key = tokens[0].clone();
        let map = data.as_object_mut().ok_or("patch target must be object")?;
        if !map.contains_key(&key) {
            return Err("replace target does not exist".to_owned());
        }
        map.insert(key, value);
        return Ok(());
    }
    let (parent_path, last_token) = split_parent(&raw_tokens)?;
    let parent = locate_mut(data, &parent_path)?;
    if let Value::Object(map) = parent {
        if !map.contains_key(&last_token) {
            return Err("replace target does not exist".to_owned());
        }
        map.insert(last_token, value);
        return Ok(());
    }
    if let Value::Array(items) = parent {
        let index: usize = last_token.parse().map_err(|_| "invalid array index")?;
        if index >= items.len() {
            return Err("array index is out of bounds".to_owned());
        }
        items[index] = value;
        return Ok(());
    }
    Err("replace parent is not addressable".to_owned())
}

fn remove(data: &mut Value, raw_tokens: Vec<String>) -> Result<(), String> {
    let (parent_path, last_token) = split_parent(&raw_tokens)?;
    let parent = locate_mut(data, &parent_path)?;
    if let Value::Object(map) = parent {
        if map.remove(&last_token).is_none() {
            return Err("remove target does not exist".to_owned());
        }
        return Ok(());
    }
    if let Value::Array(items) = parent {
        let index: usize = last_token.parse().map_err(|_| "invalid array index")?;
        if index >= items.len() {
            return Err("array index is out of bounds".to_owned());
        }
        items.remove(index);
        return Ok(());
    }
    Err("remove parent is not addressable".to_owned())
}

fn raw_pointer_tokens(path: &str) -> Vec<String> {
    path.trim_start_matches('/')
        .split('/')
        .map(str::to_owned)
        .collect()
}

fn split_parent(tokens: &[String]) -> Result<(String, String), String> {
    if tokens.len() < 2 {
        return Err("pointer has no child target".to_owned());
    }
    let last = tokens[tokens.len() - 1].clone();
    let parent = format!("/{}", tokens[..tokens.len() - 1].join("/"));
    Ok((parent, last))
}

#[cfg(test)]
#[path = "../tests/unit/patch.rs"]
mod tests;
