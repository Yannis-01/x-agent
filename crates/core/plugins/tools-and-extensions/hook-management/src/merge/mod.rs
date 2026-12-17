//! Merge one completed hook at a time. No source-order re-sort is permitted.
use hook_management_contracts::*;
pub(crate) fn collect(event: &str, batch: &mut HookBatchResult, result: HookResult) {
    if result.hook_id.is_empty() {
        return;
    }
    if result.security_denied {
        batch.diagnostics.extend(result.diagnostics);
        return;
    }
    if event != "WorktreeCreate" {
        batch.decision = batch.decision.max(result.decision);
    }
    if let Some(patch) = &result.updated_input {
        if batch.updated_input.is_some() {
            batch.diagnostics.push("hook.input_race_condition".into());
        }
        // Claude/3.x semantics: updatedInput replaces the whole object. Multiple
        // hooks are a race; the last completed hook wins and the conflict is audited.
        batch.updated_input = Some(patch.clone());
    }
    if let Some(context) = &result.additional_context {
        batch.additional_contexts.push(context.clone());
    }
    if let Some(patch) = &result.updated_tool_output {
        if batch.updated_tool_output.is_some() {
            batch.diagnostics.push("hook.output_race_condition".into());
        }
        // 整体替换工具产物：多个 Hook 是竞争关系，后完成的 Hook 覆盖前一个。
        batch.updated_tool_output = Some(patch.clone());
    }
    if let Some(patch) = &result.updated_mcp_tool_output {
        if batch.updated_mcp_tool_output.is_some() {
            batch.diagnostics.push("hook.output_race_condition".into());
        }
        batch.updated_mcp_tool_output = Some(patch.clone());
    }
    batch.stop_loop |= result.stop_loop;
    if result.decision == Some(HookDecision::Deny) {
        batch.blocking_errors.push(
            result
                .reason
                .clone()
                .unwrap_or_else(|| "Hook denied the operation.".into()),
        );
        if event != "WorktreeCreate" {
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
