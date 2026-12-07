//! Merge one completed hook at a time. No source-order re-sort is permitted.
use hook_management_contracts::*;
pub(crate) fn collect(
    event: &str,
    original: &serde_json::Value,
    batch: &mut HookBatchResult,
    result: HookResult,
) {
    if result.hook_id.is_empty() {
        return;
    }
    if result.security_denied {
        batch.diagnostics.extend(result.diagnostics);
        return;
    }
    if event != "WorktreeCreate" && event != "PreCompact" {
        batch.decision = batch.decision.max(result.decision);
    }
    if let Some(patch) = &result.updated_input {
        if batch.updated_input.is_some() {
            batch.diagnostics.push("hook.input_race_condition".into());
        }
        compose_input(
            original,
            batch
                .updated_input
                .get_or_insert_with(|| serde_json::json!({})),
            patch,
            &mut batch.diagnostics,
        );
    }
    if let Some(context) = &result.additional_context {
        batch.additional_contexts.push(context.clone());
    }
    if let Some(patch) = &result.updated_tool_output {
        if batch.updated_tool_output.is_some() {
            batch.diagnostics.push("hook.output_race_condition".into());
        }
        batch
            .updated_tool_output
            .get_or_insert_with(|| patch.clone());
    }
    batch.stop_loop |= result.stop_loop;
    if result.decision == Some(HookDecision::Deny) {
        batch.blocking_errors.push(
            result
                .reason
                .clone()
                .unwrap_or_else(|| "Hook denied the operation.".into()),
        );
        if event != "WorktreeCreate" && event != "PreCompact" {
            batch.outcome = HookOutcome::Blocked;
        }
    } else if result.non_blocking_error.is_some() && batch.outcome == HookOutcome::Success {
        batch.outcome = HookOutcome::Failed;
    }
    if let Some(origin) = &result.provenance {
        batch.provenance.push(origin.clone());
    }
    batch.results.push(result);
}
pub(crate) fn finish(event: &str, batch: &mut HookBatchResult) {
    // An explicit deny is never bypassed; otherwise Codex's event-specific opinion wins
    // a cross-dialect conflict, without imposing a dialect priority on input/context.
    if event != "WorktreeCreate"
        && event != "PreCompact"
        && batch.decision != Some(HookDecision::Deny)
        && let Some(decision) = batch
            .results
            .iter()
            .filter(|result| {
                result
                    .provenance
                    .as_ref()
                    .is_some_and(|origin| origin.dialect == HookDialect::Codex)
            })
            .filter_map(|result| result.decision)
            .max()
    {
        batch.decision = Some(decision);
    }

    if matches!(
        batch.decision,
        Some(HookDecision::Deny | HookDecision::Defer)
    ) {
        batch.updated_input = None;
    }
    if event == "WorktreeCreate" {
        batch.decision = None;
        batch.outcome = if batch
            .results
            .iter()
            .any(|result| result.succeeded && result.worktree_path.is_some())
        {
            HookOutcome::Success
        } else {
            HookOutcome::Failed
        };
    }
}
pub(crate) fn merge_input(
    target: &mut serde_json::Value,
    patch: &serde_json::Value,
    diagnostics: &mut Vec<String>,
) {
    let (Some(target), Some(patch)) = (target.as_object_mut(), patch.as_object()) else {
        return;
    };
    for (key, value) in patch {
        if value.is_null() {
            if target.remove(key).is_some() {
                diagnostics.push("hook.input_conflict".into());
            }
            continue;
        }
        if value.is_object() {
            let child = target
                .entry(key.clone())
                .or_insert_with(|| serde_json::json!({}));
            if !child.is_object() {
                *child = serde_json::json!({});
                diagnostics.push("hook.input_conflict".into());
            }
            merge_input(child, value, diagnostics);
        } else {
            if target.get(key).is_some_and(|previous| previous != value) {
                diagnostics.push("hook.input_conflict".into());
            }
            target.insert(key.clone(), value.clone());
        }
    }
}

/// Evaluate patches in completion order against the original input, then encode their net effect.
/// This retains deletion of old object members even when a later patch recreates that object.
pub(crate) fn compose_input(
    original: &serde_json::Value,
    target: &mut serde_json::Value,
    patch: &serde_json::Value,
    diagnostics: &mut Vec<String>,
) {
    let base = if original.is_object() {
        original.clone()
    } else {
        serde_json::json!({})
    };
    // Conflicts describe competing hook patches, not ordinary changes to the original input.
    let mut competing = target.clone();
    merge_input(&mut competing, patch, diagnostics);
    let mut effective = base.clone();
    merge_input(&mut effective, target, &mut Vec::new());
    merge_input(&mut effective, patch, &mut Vec::new());
    *target = difference(&base, &effective);
}
fn difference(before: &serde_json::Value, after: &serde_json::Value) -> serde_json::Value {
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return after.clone();
    };
    let mut patch = serde_json::Map::new();
    for key in before.keys() {
        if !after.contains_key(key) {
            patch.insert(key.clone(), serde_json::Value::Null);
        }
    }
    for (key, value) in after {
        if before.get(key) != Some(value) {
            patch.insert(
                key.clone(),
                before
                    .get(key)
                    .map(|previous| difference(previous, value))
                    .unwrap_or_else(|| value.clone()),
            );
        }
    }
    patch.into()
}
